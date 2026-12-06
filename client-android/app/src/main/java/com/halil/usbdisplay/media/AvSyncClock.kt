package com.halil.usbdisplay.media

import android.os.SystemClock
import kotlin.math.roundToLong

/**
 * Thread-safe A/V synchronization clock driven by `ping`/`pong` link stats (`docs/PROTOCOL.md` §5.3)
 * and rendered video frame timestamps.
 *
 * Clock relationship:
 * - `offsetUs = hostTimeUs - (clientTimeUs + rttUs / 2)`
 * - `localUs = hostUs - offsetUs`
 *
 * A positive [audioSkewUs] indicates that the audio packet would be played *later* than its
 * matching video frame (audio lagging behind video).
 */
class AvSyncClock(
    private val nowUs: () -> Long = { SystemClock.elapsedRealtimeNanos() / 1_000L }
) {
    private val lock = Any()

    private var minRttUs: Long = Long.MAX_VALUE
    private var offsetBaseUs: Long = 0L
    private var offsetDeltaEwma: Double = 0.0
    private var videoLatencyEwma: Double = 0.0
    private var hasVideoSample: Boolean = false

    @Volatile
    private var _hasOffset: Boolean = false

    @Volatile
    private var _rttUs: Long = 0L

    @Volatile
    private var _offsetUs: Long = 0L

    @Volatile
    private var _videoLatencyUs: Long = 0L

    @Volatile
    private var _lastSkewUs: Long = 0L

    val hasOffset: Boolean
        get() = _hasOffset

    val rttUs: Long
        get() = _rttUs

    val offsetUs: Long
        get() = _offsetUs

    val videoLatencyUs: Long
        get() = _videoLatencyUs

    val lastSkewUs: Long
        get() = _lastSkewUs

    /**
     * Incorporates a `pong` RTT and clock offset measurement.
     *
     * Maintains the minimum observed RTT and ignores offset outliers whose RTT exceeds
     * `3 * minRtt + 2000` us. The first accepted sample initializes the offset directly;
     * subsequent accepted samples are smoothed with an EWMA (alpha = 1/8).
     */
    fun updateLinkStats(rttUs: Long, offsetUs: Long) {
        val safeRtt = rttUs.coerceAtLeast(0L)
        synchronized(lock) {
            _rttUs = safeRtt
            if (!_hasOffset) {
                minRttUs = safeRtt
                offsetBaseUs = offsetUs
                offsetDeltaEwma = 0.0
                _offsetUs = offsetUs
                _hasOffset = true
                return
            }

            if (safeRtt < minRttUs) {
                minRttUs = safeRtt
            }

            val threshold = if (minRttUs > (Long.MAX_VALUE - OUTLIER_MARGIN_US) / OUTLIER_RTT_MULTIPLIER) {
                Long.MAX_VALUE
            } else {
                OUTLIER_RTT_MULTIPLIER * minRttUs + OUTLIER_MARGIN_US
            }
            if (safeRtt > threshold) {
                return
            }

            val delta = (offsetUs - offsetBaseUs).toDouble()
            offsetDeltaEwma += (delta - offsetDeltaEwma) * EWMA_ALPHA
            _offsetUs = offsetBaseUs + offsetDeltaEwma.roundToLong()
        }
    }

    /**
     * Converts a host monotonic timestamp (`timestamp_us`) into the client's local monotonic clock.
     */
    fun hostToLocalUs(hostUs: Long): Long = hostUs - _offsetUs

    /**
     * Reports that a video frame captured at [hostTsUs] has just been rendered to the Surface.
     * Updates the smoothed end-to-end video latency estimate once a clock offset is available.
     */
    fun onVideoFrameRendered(hostTsUs: Long) {
        val nowLocal = nowUs()
        synchronized(lock) {
            if (!_hasOffset) return
            val sampleLatencyUs = nowLocal - (hostTsUs - _offsetUs)
            if (!hasVideoSample) {
                videoLatencyEwma = sampleLatencyUs.toDouble()
                _videoLatencyUs = sampleLatencyUs
                hasVideoSample = true
            } else {
                videoLatencyEwma += (sampleLatencyUs.toDouble() - videoLatencyEwma) * EWMA_ALPHA
                _videoLatencyUs = videoLatencyEwma.roundToLong()
            }
        }
    }

    /**
     * Computes A/V skew in microseconds for an audio packet captured at [hostTsUs] that will
     * play after [bufferedAudioUs] of already-buffered audio drains.
     *
     * Positive values mean audio would play later than the corresponding video frame.
     * Returns `0` until both a clock offset and at least one rendered video frame have been observed.
     */
    fun audioSkewUs(hostTsUs: Long, bufferedAudioUs: Long): Long {
        val nowLocal = nowUs()
        synchronized(lock) {
            if (!_hasOffset || !hasVideoSample) {
                _lastSkewUs = 0L
                return 0L
            }
            val audioLatencyUs = (nowLocal + bufferedAudioUs) - (hostTsUs - _offsetUs)
            val skewUs = audioLatencyUs - _videoLatencyUs
            _lastSkewUs = skewUs
            return skewUs
        }
    }

    /**
     * Clears all accumulated link, offset, video latency, and skew state for a new session.
     */
    fun reset() {
        synchronized(lock) {
            minRttUs = Long.MAX_VALUE
            offsetBaseUs = 0L
            offsetDeltaEwma = 0.0
            videoLatencyEwma = 0.0
            hasVideoSample = false
            _hasOffset = false
            _rttUs = 0L
            _offsetUs = 0L
            _videoLatencyUs = 0L
            _lastSkewUs = 0L
        }
    }

    companion object {
        private const val EWMA_ALPHA = 0.125 // 1/8
        private const val OUTLIER_RTT_MULTIPLIER = 3L
        private const val OUTLIER_MARGIN_US = 2_000L
    }
}

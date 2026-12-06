package com.halil.usbdisplay.media

import kotlin.math.roundToLong

/**
 * Hysteresis + EWMA gate deciding whether an audio packet should be dropped to drain A/V sync lag.
 *
 * Smooths single-packet jitter (`alpha = 1/8`) so transient spikes never mute audio, and only
 * enters drop mode on sustained skew above [dropThresholdUs] when sufficient AudioTrack backlog
 * exists to drain ([minBacklogUs]). Exits drop mode as soon as the raw skew falls below
 * [resumeThresholdUs] or backlog drops to [minBacklogUs] or below.
 */
class AudioSyncGate(
    private val dropThresholdUs: Long = SKEW_DROP_THRESHOLD_US,
    private val resumeThresholdUs: Long = SKEW_RESUME_THRESHOLD_US,
    private val minBacklogUs: Long = MIN_BACKLOG_FOR_SYNC_DROP_US,
    private val ewmaAlpha: Double = EWMA_ALPHA
) {
    private var skewEwmaUs: Double = 0.0
    private var dropping: Boolean = false

    val smoothedSkewUs: Long
        get() = skewEwmaUs.roundToLong()

    val isDropping: Boolean
        get() = dropping

    /**
     * Incorporates the latest [rawSkewUs] sample and [bufferedAudioUs] backlog, returning `true`
     * if the current audio packet should be dropped for A/V sync.
     */
    fun shouldDrop(rawSkewUs: Long, bufferedAudioUs: Long): Boolean {
        skewEwmaUs += (rawSkewUs.toDouble() - skewEwmaUs) * ewmaAlpha
        val smoothedUs = skewEwmaUs.roundToLong()
        val canDrainBacklog = bufferedAudioUs > minBacklogUs

        if (dropping) {
            // Exit on the raw sample: every dropped packet removes real lag right away, while the
            // EWMA lags ~8 packets behind and would over-drop (audible gap).
            if (rawSkewUs < resumeThresholdUs || !canDrainBacklog) {
                dropping = false
                // Re-seed at most at the resume level: the stale, still-high average (or a backlog-limited
                // exit with high raw skew) must not re-enter drop mode on the very next packet.
                skewEwmaUs = minOf(rawSkewUs, resumeThresholdUs).toDouble()
                return false
            }
            return true
        }

        if (smoothedUs > dropThresholdUs && canDrainBacklog) {
            dropping = true
            return true
        }
        return false
    }

    fun reset() {
        skewEwmaUs = 0.0
        dropping = false
    }

    companion object {
        const val SKEW_DROP_THRESHOLD_US = 80_000L
        const val SKEW_RESUME_THRESHOLD_US = 40_000L
        const val MIN_BACKLOG_FOR_SYNC_DROP_US = 40_000L
        const val EWMA_ALPHA = 0.125 // 1/8
    }
}

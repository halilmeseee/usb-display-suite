package com.halil.usbdisplay.media

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.Process
import android.util.Log
import android.view.Surface
import com.halil.usbdisplay.protocol.AnnexB
import com.halil.usbdisplay.protocol.VideoConfig
import java.util.ArrayDeque

/**
 * Low-latency hardware video decoder (HEVC or H.264) rendering directly to a [Surface].
 *
 * Protocol guarantees honored (`docs/PROTOCOL.md` §3.1):
 * - Drops all non-keyframe packets until the first [isKeyframe] packet arrives.
 * - Splits in-band parameter sets (VPS+SPS+PPS for HEVC; SPS+PPS for H.264) from keyframes and
 *   submits them as `BUFFER_FLAG_CODEC_CONFIG` on initial start and whenever parameter sets change
 *   mid-session (e.g. QSV <-> NVENC switch).
 * - Variable Frame Rate (VFR): uses asynchronous [MediaCodec.Callback] so static screens with
 *   seconds or minutes of zero incoming video packets cause zero timeouts, zero errors, zero CPU
 *   polling, and keep the last decoded frame displayed on the [Surface].
 * - Requests a fresh IDR keyframe via [onRequestKeyframe] upon codec error or queue overrun.
 */
class VideoDecoder(
    private val config: VideoConfig,
    private val surface: Surface,
    private val avSyncClock: AvSyncClock? = null,
    private val onFirstFrameRendered: () -> Unit,
    private val onRequestKeyframe: () -> Unit,
    private val onFatalError: (Throwable) -> Unit = {}
) {
    private data class QueuedFrame(
        val data: ByteArray,
        val ptsUs: Long,
        val flags: Int
    )

    private val isH264: Boolean = config.codec.equals("h264", ignoreCase = true)
    private val mimeType: String = if (isH264) {
        MediaFormat.MIMETYPE_VIDEO_AVC
    } else {
        MediaFormat.MIMETYPE_VIDEO_HEVC
    }
    private val codecLabel: String = if (isH264) "H.264" else "HEVC"

    private val lock = Any()
    private val availableInputs = ArrayDeque<Int>()
    private val pendingFrames = ArrayDeque<QueuedFrame>()
    private val retryHandler = Handler(Looper.getMainLooper())

    private var codec: MediaCodec? = null
    private var callbackThread: HandlerThread? = null
    private var pendingRetryRunnable: Runnable? = null

    private var waitingForKeyframe: Boolean = true
    private var firstFrameNotified: Boolean = false
    private var baseTimestampUs: Long? = null
    private var lastCsd: ByteArray? = null
    private var droppedBeforeKeyframe: Long = 0
    private var recoveryPending: Boolean = false
    private var stopped: Boolean = false

    fun start() {
        synchronized(lock) {
            if (stopped) return
            startCodecLocked()
        }
    }

    private fun startCodecLocked() {
        val thread = HandlerThread("VideoDecoder", Process.THREAD_PRIORITY_URGENT_DISPLAY).apply {
            start()
        }
        callbackThread = thread
        val handler = Handler(thread.looper)

        var mediaCodec: MediaCodec? = null
        try {
            val selected = selectHardwareDecoder(mimeType)
            val created = if (selected != null) {
                Log.i(TAG, "Using $codecLabel decoder: $selected (${config.width}x${config.height}@${config.fps})")
                MediaCodec.createByCodecName(selected)
            } else {
                Log.w(TAG, "No explicit hardware $codecLabel decoder matched; falling back to default type")
                MediaCodec.createDecoderByType(mimeType)
            }
            mediaCodec = created

            created.setCallback(object : MediaCodec.Callback() {
                override fun onInputBufferAvailable(mc: MediaCodec, index: Int) {
                    synchronized(lock) {
                        if (stopped || mc !== codec) return
                        availableInputs.addLast(index)
                        drainInputsLocked()
                    }
                }

                override fun onOutputBufferAvailable(
                    mc: MediaCodec,
                    index: Int,
                    info: MediaCodec.BufferInfo
                ) {
                    val notifyFirst: Boolean
                    val renderedHostTsUs: Long?
                    synchronized(lock) {
                        if (stopped || mc !== codec) return
                        val render = info.size > 0
                        try {
                            // Render immediately to Surface for minimum end-to-end latency.
                            // Surface retains this frame indefinitely during VFR static periods.
                            mc.releaseOutputBuffer(index, render)
                        } catch (e: IllegalStateException) {
                            Log.w(TAG, "releaseOutputBuffer ignored during teardown: ${e.message}")
                            return
                        }
                        renderedHostTsUs = if (render) {
                            baseTimestampUs?.let { base -> info.presentationTimeUs + base }
                        } else {
                            null
                        }
                        if (!firstFrameNotified && render) {
                            firstFrameNotified = true
                            notifyFirst = true
                        } else {
                            notifyFirst = false
                        }
                    }
                    if (renderedHostTsUs != null) {
                        avSyncClock?.onVideoFrameRendered(renderedHostTsUs)
                    }
                    if (notifyFirst) {
                        onFirstFrameRendered()
                    }
                }

                override fun onError(mc: MediaCodec, e: MediaCodec.CodecException) {
                    Log.e(TAG, "MediaCodec error (recoverable=${e.isRecoverable}, transient=${e.isTransient}): ${e.diagnosticInfo}", e)
                    val shouldRequest = synchronized(lock) {
                        if (stopped || mc !== codec) {
                            false
                        } else if (e.isTransient) {
                            waitingForKeyframe = true
                            pendingFrames.clear()
                            true
                        } else if (e.isRecoverable) {
                            waitingForKeyframe = true
                            lastCsd = null
                            availableInputs.clear()
                            pendingFrames.clear()
                            try {
                                mc.flush()
                                mc.start()
                                true
                            } catch (ex: Exception) {
                                Log.e(TAG, "Failed to recover codec via flush; recreating", ex)
                                recreateCodecLocked()
                            }
                        } else {
                            waitingForKeyframe = true
                            lastCsd = null
                            availableInputs.clear()
                            pendingFrames.clear()
                            recreateCodecLocked()
                        }
                    }
                    if (shouldRequest) {
                        onRequestKeyframe()
                    }
                }

                override fun onOutputFormatChanged(mc: MediaCodec, format: MediaFormat) {
                    Log.i(TAG, "Video output format changed: $format")
                }
            }, handler)

            configureCodecWithFallback(created)
            created.start()
            codec = created
        } catch (t: Throwable) {
            try {
                mediaCodec?.release()
            } catch (_: Exception) {
            }
            if (callbackThread === thread) {
                callbackThread = null
            }
            thread.quitSafely()
            throw t
        }
    }

    private fun isLowLatencySupported(mediaCodec: MediaCodec): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return false
        return try {
            val caps = mediaCodec.codecInfo.getCapabilitiesForType(mimeType)
            caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
        } catch (e: Exception) {
            Log.w(TAG, "Unable to query FEATURE_LowLatency for ${mediaCodec.name}: ${e.message}")
            false
        }
    }

    private fun configureCodecWithFallback(mediaCodec: MediaCodec) {
        val supportsLowLatency = isLowLatencySupported(mediaCodec)
        if (!supportsLowLatency) {
            Log.i(TAG, "FEATURE_LowLatency not supported by ${mediaCodec.name}; skipping KEY_LOW_LATENCY")
        }

        val maxInputSize = maxOf(config.width * config.height, 2 * 1024 * 1024)
        val primaryFormat = MediaFormat.createVideoFormat(
            mimeType,
            config.width,
            config.height
        ).apply {
            if (supportsLowLatency) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            setInteger(MediaFormat.KEY_PRIORITY, 0) // realtime
            setInteger(MediaFormat.KEY_FRAME_RATE, config.fps.coerceAtLeast(1))
            setInteger(MediaFormat.KEY_OPERATING_RATE, maxOf(config.fps, 120))
            setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxInputSize)
        }

        try {
            mediaCodec.configure(primaryFormat, surface, null, 0)
            return
        } catch (e: Exception) {
            Log.w(TAG, "Primary low-latency format rejected (${e.message}); trying reduced low-latency format")
        }

        val secondaryFormat = MediaFormat.createVideoFormat(
            mimeType,
            config.width,
            config.height
        ).apply {
            if (supportsLowLatency) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            setInteger(MediaFormat.KEY_PRIORITY, 0)
        }

        try {
            mediaCodec.configure(secondaryFormat, surface, null, 0)
            return
        } catch (e: Exception) {
            Log.w(TAG, "Secondary format rejected (${e.message}); falling back to minimal $codecLabel format")
        }

        if (supportsLowLatency) {
            val noLowLatencyFormat = MediaFormat.createVideoFormat(
                mimeType,
                config.width,
                config.height
            ).apply {
                setInteger(MediaFormat.KEY_PRIORITY, 0)
            }
            try {
                mediaCodec.configure(noLowLatencyFormat, surface, null, 0)
                return
            } catch (e: Exception) {
                Log.w(TAG, "Priority-only fallback format rejected (${e.message}); trying bare $codecLabel format")
            }
        }

        val minimalFormat = MediaFormat.createVideoFormat(
            mimeType,
            config.width,
            config.height
        )
        mediaCodec.configure(minimalFormat, surface, null, 0)
    }

    private fun recreateCodecLocked(): Boolean {
        cancelPendingRetryLocked()

        val oldCodec = codec
        codec = null
        try {
            oldCodec?.stop()
        } catch (_: Exception) {
        }
        try {
            oldCodec?.release()
        } catch (_: Exception) {
        }
        val oldThread = callbackThread
        callbackThread = null
        oldThread?.quitSafely()

        availableInputs.clear()
        pendingFrames.clear()
        lastCsd = null
        waitingForKeyframe = true

        if (stopped || !surface.isValid) {
            recoveryPending = false
            return false
        }

        return try {
            startCodecLocked()
            recoveryPending = false
            true
        } catch (e: Throwable) {
            Log.e(TAG, "Failed to recreate $codecLabel decoder; scheduling retry", e)
            recoveryPending = true
            scheduleRecoveryRetryLocked(0)
            false
        }
    }

    private fun scheduleRecoveryRetryLocked(attemptIndex: Int) {
        cancelPendingRetryLocked()
        if (stopped || !surface.isValid) {
            recoveryPending = false
            return
        }
        val delayMs = RETRY_BACKOFF_MS[attemptIndex]
        val runnable = Runnable { attemptCodecRecovery(attemptIndex) }
        pendingRetryRunnable = runnable
        Log.w(
            TAG,
            "Scheduling $codecLabel decoder recovery retry ${attemptIndex + 1}/${RETRY_BACKOFF_MS.size} in ${delayMs}ms"
        )
        retryHandler.postDelayed(runnable, delayMs)
    }

    private fun attemptCodecRecovery(attemptIndex: Int) {
        var recovered = false
        var fatalError: Throwable? = null
        synchronized(lock) {
            pendingRetryRunnable = null
            if (stopped || codec != null) {
                recoveryPending = false
                return
            }
            if (!surface.isValid) {
                Log.w(TAG, "Aborting $codecLabel decoder recovery retry ${attemptIndex + 1}: surface no longer valid")
                recoveryPending = false
                return
            }

            availableInputs.clear()
            pendingFrames.clear()
            lastCsd = null
            waitingForKeyframe = true

            try {
                startCodecLocked()
                recoveryPending = false
                recovered = true
                Log.i(TAG, "$codecLabel decoder recovered on retry ${attemptIndex + 1}/${RETRY_BACKOFF_MS.size}")
            } catch (e: Throwable) {
                Log.e(
                    TAG,
                    "$codecLabel decoder recovery retry ${attemptIndex + 1}/${RETRY_BACKOFF_MS.size} failed",
                    e
                )
                val nextAttempt = attemptIndex + 1
                if (nextAttempt < RETRY_BACKOFF_MS.size) {
                    scheduleRecoveryRetryLocked(nextAttempt)
                } else {
                    recoveryPending = false
                    fatalError = e
                }
            }
        }

        val err = fatalError
        if (recovered) {
            onRequestKeyframe()
        } else if (err != null) {
            Log.e(
                TAG,
                "$codecLabel decoder failed after ${RETRY_BACKOFF_MS.size} recovery retries; notifying fatal error",
                err
            )
            onFatalError(err)
        }
    }

    private fun cancelPendingRetryLocked() {
        val pending = pendingRetryRunnable
        if (pending != null) {
            pendingRetryRunnable = null
            retryHandler.removeCallbacks(pending)
        }
    }

    /**
     * Submits a single Annex-B access unit from a VIDEO (`0x01`) packet.
     * Never blocks the caller (TCP reader thread).
     */
    fun submitPacket(payload: ByteArray, timestampUs: Long, isKeyframe: Boolean) {
        if (payload.isEmpty()) return

        var requestKeyframe = false
        synchronized(lock) {
            if (stopped) return
            if (codec == null) {
                if (recoveryPending) {
                    waitingForKeyframe = true
                }
                return
            }

            if (waitingForKeyframe) {
                if (!isKeyframe) {
                    droppedBeforeKeyframe++
                    if (droppedBeforeKeyframe == 1L || droppedBeforeKeyframe % 60L == 0L) {
                        Log.d(TAG, "Skipping non-keyframe packet while awaiting KEYFRAME (count=$droppedBeforeKeyframe)")
                    }
                    return
                }
                Log.i(TAG, "Received KEYFRAME (${payload.size} bytes, skipped=$droppedBeforeKeyframe); decoding started")
                waitingForKeyframe = false
                droppedBeforeKeyframe = 0
            }

            if (baseTimestampUs == null) {
                baseTimestampUs = timestampUs
            }
            val ptsUs = (timestampUs - baseTimestampUs!!).coerceAtLeast(0L)

            if (pendingFrames.size >= MAX_PENDING_FRAMES) {
                if (isKeyframe) {
                    Log.w(TAG, "Pending video queue full (${pendingFrames.size}); dropping stale frames for new KEYFRAME")
                    pendingFrames.clear()
                } else {
                    Log.w(TAG, "Pending video queue overrun (${pendingFrames.size}); dropping frames and requesting KEYFRAME")
                    pendingFrames.clear()
                    waitingForKeyframe = true
                    requestKeyframe = true
                }
            }

            if (!requestKeyframe) {
                if (isKeyframe) {
                    val split = if (isH264) {
                        AnnexB.splitH264Keyframe(payload)
                    } else {
                        AnnexB.splitKeyframe(payload)
                    }
                    if (split != null) {
                        if (lastCsd == null || !lastCsd!!.contentEquals(split.parameterSets)) {
                            lastCsd = split.parameterSets
                            pendingFrames.addLast(
                                QueuedFrame(
                                    data = split.parameterSets,
                                    ptsUs = 0L,
                                    flags = MediaCodec.BUFFER_FLAG_CODEC_CONFIG
                                )
                            )
                        }
                        pendingFrames.addLast(
                            QueuedFrame(
                                data = split.frameData,
                                ptsUs = ptsUs,
                                flags = MediaCodec.BUFFER_FLAG_KEY_FRAME
                            )
                        )
                    } else {
                        pendingFrames.addLast(
                            QueuedFrame(
                                data = payload,
                                ptsUs = ptsUs,
                                flags = MediaCodec.BUFFER_FLAG_KEY_FRAME
                            )
                        )
                    }
                } else {
                    pendingFrames.addLast(
                        QueuedFrame(
                            data = payload,
                            ptsUs = ptsUs,
                            flags = 0
                        )
                    )
                }
                drainInputsLocked()
            }
        }

        if (requestKeyframe) {
            onRequestKeyframe()
        }
    }

    private fun drainInputsLocked() {
        val mc = codec ?: return
        while (!stopped && availableInputs.isNotEmpty() && pendingFrames.isNotEmpty()) {
            val index = availableInputs.removeFirst()
            val frame = pendingFrames.removeFirst()
            try {
                val inputBuffer = mc.getInputBuffer(index)
                if (inputBuffer == null) {
                    mc.queueInputBuffer(index, 0, 0, 0L, 0)
                    continue
                }
                if (inputBuffer.capacity() < frame.data.size) {
                    Log.e(
                        TAG,
                        "Video frame (${frame.data.size} B) exceeds MediaCodec input buffer capacity (${inputBuffer.capacity()} B); requesting keyframe"
                    )
                    mc.queueInputBuffer(index, 0, 0, 0L, 0)
                    pendingFrames.clear()
                    waitingForKeyframe = true
                    onRequestKeyframe()
                    return
                }
                inputBuffer.clear()
                inputBuffer.put(frame.data)
                mc.queueInputBuffer(index, 0, frame.data.size, frame.ptsUs, frame.flags)
            } catch (e: IllegalStateException) {
                Log.w(TAG, "queueInputBuffer failed: ${e.message}")
                return
            }
        }
    }

    fun release() {
        val mc: MediaCodec?
        val thread: HandlerThread?
        synchronized(lock) {
            if (stopped) return
            stopped = true
            recoveryPending = false
            cancelPendingRetryLocked()
            availableInputs.clear()
            pendingFrames.clear()
            mc = codec
            codec = null
            thread = callbackThread
            callbackThread = null
        }
        try {
            mc?.stop()
        } catch (_: Exception) {
        }
        try {
            mc?.release()
        } catch (_: Exception) {
        }
        thread?.quitSafely()
        Log.i(TAG, "VideoDecoder released")
    }

    companion object {
        private const val TAG = "VideoDecoder"
        private const val MAX_PENDING_FRAMES = 12
        private val RETRY_BACKOFF_MS = longArrayOf(100L, 300L, 1_000L)

        private fun selectHardwareDecoder(mimeType: String): String? {
            val codecList = MediaCodecList(MediaCodecList.REGULAR_CODECS)
            var fallbackHardware: String? = null
            for (info in codecList.codecInfos) {
                if (info.isEncoder) continue
                val matchesMime = info.supportedTypes.any {
                    it.equals(mimeType, ignoreCase = true)
                }
                if (!matchesMime) continue
                if (!info.isHardwareAccelerated || info.isSoftwareOnly) continue

                val caps = try {
                    info.getCapabilitiesForType(mimeType)
                } catch (_: Exception) {
                    null
                }
                if (caps?.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency) == true) {
                    return info.name
                }
                if (fallbackHardware == null) {
                    fallbackHardware = info.name
                }
            }
            return fallbackHardware
        }
    }
}

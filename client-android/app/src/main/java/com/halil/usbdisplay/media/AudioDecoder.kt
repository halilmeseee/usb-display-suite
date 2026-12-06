package com.halil.usbdisplay.media

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Process
import android.os.SystemClock
import android.util.Log
import com.halil.usbdisplay.protocol.AudioConfig
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.charset.StandardCharsets
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Low-latency raw Opus decoder using [MediaCodec] (`audio/opus`) + [AudioTrack] (`MODE_STREAM`).
 *
 * Protocol guarantees honored (`docs/PROTOCOL.md` §3.2):
 * - Input: raw RFC 6716 Opus packets (no Ogg/WebM container), 48 kHz stereo, default 10 ms frame.
 * - Provides mandatory Android `csd-0` (RFC 7845 OpusHead), `csd-1` (codec delay ns), and
 *   `csd-2` (seek pre-roll ns) in [MediaFormat].
 * - Bounded queue drops oldest packets on overrun so audio never accumulates multi-second lag.
 */
class AudioDecoder(
    private val config: AudioConfig,
    private val avSyncClock: AvSyncClock? = null
) {
    private data class AudioPacket(
        val data: ByteArray,
        val timestampUs: Long
    )

    private val sampleRate: Int = config.sampleRate.takeIf { it > 0 } ?: 48_000
    private val channels: Int = config.channels.takeIf { it in 1..2 } ?: 2
    private val frameMs: Int = config.frameMs.takeIf { it > 0 } ?: 10
    private val bytesPerFrame: Int = channels * 2 // 16-bit PCM
    private val maxQueuedPackets: Int = (MAX_QUEUE_DURATION_MS / frameMs).coerceAtLeast(2)

    private val queue = ArrayBlockingQueue<AudioPacket>(maxQueuedPackets)
    private val running = AtomicBoolean(false)
    private val queueDropCount = AtomicLong(0L)
    private val lastQueueDropLogMs = AtomicLong(0L)

    @Volatile
    private var workerThread: Thread? = null

    @Volatile
    private var codec: MediaCodec? = null

    @Volatile
    private var audioTrack: AudioTrack? = null

    fun start() {
        if (!running.compareAndSet(false, true)) return

        val mediaCodec = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_AUDIO_OPUS)
        val format = MediaFormat.createAudioFormat(
            MediaFormat.MIMETYPE_AUDIO_OPUS,
            sampleRate,
            channels
        ).apply {
            setByteBuffer("csd-0", buildOpusHead(sampleRate, channels))
            setByteBuffer("csd-1", longLeBuffer(0L)) // codec delay ns
            setByteBuffer("csd-2", longLeBuffer(80_000_000L)) // 80 ms RFC 7845 seek pre-roll
            setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 8192)
        }
        mediaCodec.configure(format, null, null, 0)
        mediaCodec.start()
        codec = mediaCodec

        val channelMask = if (channels == 1) {
            AudioFormat.CHANNEL_OUT_MONO
        } else {
            AudioFormat.CHANNEL_OUT_STEREO
        }
        val minBufBytes = AudioTrack.getMinBufferSize(
            sampleRate,
            channelMask,
            AudioFormat.ENCODING_PCM_16BIT
        ).coerceAtLeast(1920)
        val frameBytes = (sampleRate * frameMs / 1000) * channels * 2 // 16-bit PCM
        val trackBufferBytes = maxOf(minBufBytes, frameBytes * 2)

        val track = AudioTrack.Builder()
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                    .build()
            )
            .setAudioFormat(
                AudioFormat.Builder()
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setSampleRate(sampleRate)
                    .setChannelMask(channelMask)
                    .build()
            )
            .setTransferMode(AudioTrack.MODE_STREAM)
            .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            .setBufferSizeInBytes(trackBufferBytes)
            .build()

        track.play()
        audioTrack = track
        Log.i(
            TAG,
            "AudioDecoder started: opus ${sampleRate}Hz ${channels}ch ${frameMs}ms (AudioTrack buf=${trackBufferBytes}B)"
        )

        workerThread = Thread({ runDecodeLoop() }, "AudioDecoder").apply {
            start()
        }
    }

    /**
     * Enqueues a raw Opus packet without blocking the network reader thread.
     */
    fun submitPacket(payload: ByteArray, timestampUs: Long) {
        if (!running.get() || payload.isEmpty()) return
        val pkt = AudioPacket(payload, timestampUs)

        // Drop oldest packets whenever queued audio spans more than 250 ms.
        while (true) {
            val oldest = queue.peek() ?: break
            if (timestampUs - oldest.timestampUs > MAX_QUEUE_DURATION_US) {
                if (queue.poll() != null) {
                    recordQueueDrop()
                } else {
                    break
                }
            } else {
                break
            }
        }

        if (!queue.offer(pkt)) {
            // Drop oldest packet to keep latency bounded.
            if (queue.poll() != null) {
                recordQueueDrop()
            }
            queue.offer(pkt)
        }
    }

    private fun recordQueueDrop() {
        val total = queueDropCount.incrementAndGet()
        val nowMs = SystemClock.elapsedRealtime()
        val prevMs = lastQueueDropLogMs.get()
        if ((prevMs == 0L || nowMs - prevMs >= DROP_LOG_INTERVAL_MS) &&
            lastQueueDropLogMs.compareAndSet(prevMs, nowMs)
        ) {
            Log.w(TAG, "Dropped oldest audio packet(s) due to >${MAX_QUEUE_DURATION_MS}ms queue bound (totalQueueDrops=$total)")
        }
    }

    private fun runDecodeLoop() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO)
        val bufferInfo = MediaCodec.BufferInfo()
        var baseTimestampUs: Long? = null
        var framesWritten = 0L
        var lastPlaybackHeadPos = 0L
        var playbackHeadWraps = 0L
        val syncGate = AudioSyncGate()
        var syncDropCount = 0L
        var lastSyncDropLogMs = 0L

        while (running.get()) {
            val pkt = try {
                queue.take()
            } catch (_: InterruptedException) {
                break
            }

            val mc = codec ?: break
            val track = audioTrack ?: break

            val rawHead = track.playbackHeadPosition.toLong() and 0xFFFF_FFFFL
            if (lastPlaybackHeadPos - rawHead > PLAYBACK_HEAD_WRAP_THRESHOLD) {
                playbackHeadWraps++
            }
            lastPlaybackHeadPos = rawHead
            val playedFrames = (playbackHeadWraps shl 32) + rawHead
            val bufferedFrames = (framesWritten - playedFrames).coerceAtLeast(0L)
            val bufferedAudioUs = (bufferedFrames * 1_000_000L) / sampleRate

            val rawSkewUs = avSyncClock?.audioSkewUs(pkt.timestampUs, bufferedAudioUs) ?: 0L
            // Dropping can only shrink the AudioTrack backlog. With an (almost) empty buffer the
            // remaining skew is a constant offset; dropping then would just mute the audio.
            if (syncGate.shouldDrop(rawSkewUs, bufferedAudioUs)) {
                syncDropCount++
                lastSyncDropLogMs = logSyncDropRateLimited(
                    lastSyncDropLogMs,
                    syncDropCount,
                    syncGate.smoothedSkewUs,
                    bufferedAudioUs
                )
                continue
            }

            if (baseTimestampUs == null) {
                baseTimestampUs = pkt.timestampUs
            }
            val ptsUs = (pkt.timestampUs - baseTimestampUs).coerceAtLeast(0L)

            try {
                val inputIndex = mc.dequeueInputBuffer(10_000L)
                if (inputIndex >= 0) {
                    val inputBuffer = mc.getInputBuffer(inputIndex)
                    if (inputBuffer != null && inputBuffer.capacity() >= pkt.data.size) {
                        inputBuffer.clear()
                        inputBuffer.put(pkt.data)
                        mc.queueInputBuffer(inputIndex, 0, pkt.data.size, ptsUs, 0)
                    } else {
                        mc.queueInputBuffer(inputIndex, 0, 0, 0L, 0)
                    }
                }

                // Drain all decoded PCM output buffers immediately.
                var outputTimeoutUs = 2_000L
                while (running.get()) {
                    val outIndex = mc.dequeueOutputBuffer(bufferInfo, outputTimeoutUs)
                    when {
                        outIndex >= 0 -> {
                            val outBuffer = mc.getOutputBuffer(outIndex)
                            if (outBuffer != null && bufferInfo.size > 0) {
                                outBuffer.position(bufferInfo.offset)
                                outBuffer.limit(bufferInfo.offset + bufferInfo.size)
                                val writtenBytes = track.write(
                                    outBuffer,
                                    bufferInfo.size,
                                    AudioTrack.WRITE_BLOCKING
                                )
                                if (writtenBytes > 0) {
                                    framesWritten += writtenBytes / bytesPerFrame
                                }
                            }
                            mc.releaseOutputBuffer(outIndex, false)
                            outputTimeoutUs = 0L
                        }

                        outIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                            Log.i(TAG, "Audio output format changed: ${mc.outputFormat}")
                            outputTimeoutUs = 0L
                        }

                        else -> break
                    }
                }
            } catch (e: MediaCodec.CodecException) {
                Log.w(TAG, "Opus CodecException: ${e.diagnosticInfo}", e)
                if (e.isRecoverable) {
                    try {
                        mc.flush()
                    } catch (_: Exception) {
                    }
                }
            } catch (e: IllegalStateException) {
                if (running.get()) {
                    Log.w(TAG, "AudioDecoder state error: ${e.message}")
                }
                break
            }
        }
    }

    private fun logSyncDropRateLimited(
        lastLogMs: Long,
        syncDrops: Long,
        skewUs: Long,
        bufferedAudioUs: Long
    ): Long {
        val nowMs = SystemClock.elapsedRealtime()
        if (lastLogMs == 0L || nowMs - lastLogMs >= DROP_LOG_INTERVAL_MS) {
            Log.w(
                TAG,
                "Dropped late audio packet(s) for A/V sync (syncDrops=$syncDrops, " +
                    "queueDrops=${queueDropCount.get()}, skewMs=${skewUs / 1_000L}, " +
                    "bufferedMs=${bufferedAudioUs / 1_000L})"
            )
            return nowMs
        }
        return lastLogMs
    }

    fun release() {
        if (!running.compareAndSet(true, false)) return
        queue.clear()
        workerThread?.interrupt()
        try {
            workerThread?.join(500)
        } catch (_: InterruptedException) {
        }
        workerThread = null

        val track = audioTrack
        audioTrack = null
        try {
            track?.pause()
            track?.flush()
            track?.stop()
        } catch (_: Exception) {
        }
        try {
            track?.release()
        } catch (_: Exception) {
        }

        val mc = codec
        codec = null
        try {
            mc?.stop()
        } catch (_: Exception) {
        }
        try {
            mc?.release()
        } catch (_: Exception) {
        }
        Log.i(TAG, "AudioDecoder released")
    }

    companion object {
        private const val TAG = "AudioDecoder"
        private const val MAX_QUEUE_DURATION_MS = 250
        private const val MAX_QUEUE_DURATION_US = MAX_QUEUE_DURATION_MS * 1_000L
        private const val DROP_LOG_INTERVAL_MS = 2_000L
        private const val PLAYBACK_HEAD_WRAP_THRESHOLD = 0x8000_0000L

        /**
         * Builds a 19-byte RFC 7845 OpusHead identification header (little-endian).
         */
        internal fun buildOpusHead(sampleRate: Int, channels: Int): ByteBuffer {
            return ByteBuffer.allocate(19).order(ByteOrder.LITTLE_ENDIAN).apply {
                put("OpusHead".toByteArray(StandardCharsets.US_ASCII)) // 0..7
                put(1.toByte()) // 8: version
                put(channels.toByte()) // 9: channel count
                putShort(0) // 10..11: pre-skip
                putInt(sampleRate) // 12..15: input sample rate
                putShort(0) // 16..17: output gain
                put(0.toByte()) // 18: channel mapping family 0 (mono/stereo)
                flip()
            }
        }

        private fun longLeBuffer(value: Long): ByteBuffer {
            return ByteBuffer.allocate(8).order(ByteOrder.LITTLE_ENDIAN).apply {
                putLong(value)
                flip()
            }
        }
    }
}

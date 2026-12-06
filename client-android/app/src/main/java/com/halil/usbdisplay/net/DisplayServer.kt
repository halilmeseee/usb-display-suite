package com.halil.usbdisplay.net

import android.os.SystemClock
import android.util.Log
import android.view.Surface
import com.halil.usbdisplay.media.AudioDecoder
import com.halil.usbdisplay.media.AvSyncClock
import com.halil.usbdisplay.media.VideoDecoder
import com.halil.usbdisplay.protocol.AudioConfig
import com.halil.usbdisplay.protocol.ControlErrorCode
import com.halil.usbdisplay.protocol.ControlMessage
import com.halil.usbdisplay.protocol.PacketIo
import com.halil.usbdisplay.protocol.Protocol
import com.halil.usbdisplay.protocol.ProtocolException
import com.halil.usbdisplay.protocol.VideoConfig
import org.json.JSONException
import java.io.BufferedInputStream
import java.io.EOFException
import java.io.IOException
import java.io.OutputStream
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketTimeoutException
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Background TCP server listening on `127.0.0.1:27183` for the Windows host via `adb forward`.
 *
 * Implements the complete v1 session lifecycle from `docs/PROTOCOL.md`:
 * - `TCP_NODELAY = true` on every accepted socket.
 * - Immediately transmits `CONTROL` `hello` on connect (§4.2.1).
 * - Waits up to 10 seconds for `CONTROL` `config` (§4.2.6).
 * - Validates magic `0x55 0x44` and payload limits (16 MiB general / 64 KiB CONTROL) (§2.5, §2.6).
 * - Skips unknown `packet_type` payloads without closing the connection (§2.2).
 * - Sends 1 Hz `ping` and processes `pong` for RTT and clock offset (§5.3).
 * - Handles VFR idle screens cleanly (infinite read wait during streaming; zero video packets for
 *   seconds or minutes is normal and never triggers a timeout or error) (§3.1).
 * - Supports mid-session `config` updates (§5.2) and `request_keyframe` recovery (§5.4).
 * - On any disconnect or protocol error, cleans up sockets and decoders and returns to `accept()`.
 */
class DisplayServer(
    private val helloProvider: () -> ControlMessage.Hello,
    private val listener: Listener
) {
    sealed class State {
        object Waiting : State()
        object Handshaking : State()
        data class WaitingForKeyframe(val config: VideoConfig) : State()
        data class Streaming(val config: VideoConfig) : State()
        data class Error(val message: String) : State()
    }

    interface Listener {
        fun onStateChanged(state: State)
        fun onVideoConfigured(config: VideoConfig)
        fun onLinkStats(rttUs: Long, clockOffsetUs: Long) {}
    }

    val avSyncClock: AvSyncClock = AvSyncClock()

    private val running = AtomicBoolean(false)
    private val writeLock = Any()
    private val decoderLock = Any()

    private val controlTxExecutor = Executors.newSingleThreadExecutor { r ->
        Thread(r, "DisplayServer-Tx").apply { isDaemon = true }
    }

    @Volatile
    private var serverSocket: ServerSocket? = null

    @Volatile
    private var acceptThread: Thread? = null

    @Volatile
    private var activeSocket: Socket? = null

    @Volatile
    private var activeOutput: OutputStream? = null

    private var currentSurface: Surface? = null
    private var activeVideoConfig: VideoConfig? = null
    private var activeAudioConfig: AudioConfig? = null
    private var videoDecoder: VideoDecoder? = null
    private var audioDecoder: AudioDecoder? = null
    private var missedKeyframeWithoutSurface: Boolean = false
    private val lastKeyframeRequestMs = AtomicLong(0L)

    fun start() {
        if (!running.compareAndSet(false, true)) return
        acceptThread = Thread({ runAcceptLoop() }, "DisplayServer-Accept").apply {
            start()
        }
    }

    fun stop() {
        if (!running.compareAndSet(true, false)) return
        closeQuietly(activeSocket)
        closeQuietly(serverSocket)
        acceptThread?.interrupt()
        try {
            acceptThread?.join(1_500)
        } catch (_: InterruptedException) {
        }
        acceptThread = null
        releaseDecoders()
    }

    fun attachSurface(surface: Surface) {
        var shouldRequestKeyframe = false
        synchronized(decoderLock) {
            currentSurface = surface
            val vCfg = activeVideoConfig
            if (vCfg != null && videoDecoder == null && surface.isValid) {
                startVideoDecoderLocked(vCfg, surface)
                if (missedKeyframeWithoutSurface) {
                    missedKeyframeWithoutSurface = false
                    shouldRequestKeyframe = true
                }
            }
        }
        if (shouldRequestKeyframe) {
            requestKeyframeAsync()
        }
    }

    fun detachSurface() {
        synchronized(decoderLock) {
            currentSurface = null
            videoDecoder?.release()
            videoDecoder = null
            if (activeVideoConfig != null) {
                missedKeyframeWithoutSurface = true
            }
        }
    }

    /**
     * Queues an `INPUT` (`0x04`) packet (S-Pen / touch, PROTOCOL.md §6). Safe to call from the UI
     * thread: the socket write runs on the single sender thread, which also keeps the order.
     */
    fun sendInputPacket(payload: ByteArray, timestampUs: Long) {
        if (activeOutput == null) return
        controlTxExecutor.execute {
            val out = activeOutput ?: return@execute
            try {
                synchronized(writeLock) {
                    PacketIo.writePacket(
                        output = out,
                        packetType = Protocol.PacketType.INPUT,
                        flags = Protocol.Flags.NONE,
                        timestampUs = timestampUs,
                        payload = payload
                    )
                }
            } catch (e: IOException) {
                Log.w(TAG, "Failed to send INPUT packet: ${e.message}")
            }
        }
    }

    private fun runAcceptLoop() {
        while (running.get()) {
            var ss: ServerSocket? = null
            try {
                ss = ServerSocket().apply {
                    reuseAddress = true
                    bind(
                        InetSocketAddress(
                            InetAddress.getByAddress(byteArrayOf(127, 0, 0, 1)),
                            Protocol.PORT
                        ),
                        4
                    )
                }
                serverSocket = ss
                Log.i(TAG, "Listening on 127.0.0.1:${Protocol.PORT}")
                listener.onStateChanged(State.Waiting)

                while (running.get() && !ss.isClosed) {
                    val client = ss.accept()
                    handleClientSession(client)
                    if (running.get()) {
                        listener.onStateChanged(State.Waiting)
                    }
                }
            } catch (e: IOException) {
                if (running.get()) {
                    Log.w(TAG, "ServerSocket error: ${e.message}; retrying in 500 ms")
                    listener.onStateChanged(State.Error("Soket hatası: ${e.message}"))
                    try {
                        Thread.sleep(500)
                    } catch (_: InterruptedException) {
                        break
                    }
                }
            } finally {
                closeQuietly(ss)
                if (serverSocket === ss) {
                    serverSocket = null
                }
            }
        }
    }

    private fun handleClientSession(socket: Socket) {
        val sessionAlive = AtomicBoolean(true)
        var pingThread: Thread? = null
        avSyncClock.reset()

        try {
            socket.tcpNoDelay = true
            try {
                socket.receiveBufferSize = SOCKET_RECV_BUF_BYTES
            } catch (_: Exception) {
            }

            activeSocket = socket
            val output = socket.getOutputStream()
            activeOutput = output
            val input = BufferedInputStream(socket.getInputStream(), INPUT_STREAM_BUF_BYTES)

            listener.onStateChanged(State.Handshaking)
            Log.i(TAG, "Host connected from ${socket.remoteSocketAddress}")

            // Step 1 (§4.2.1): Client speaks first — send CONTROL hello immediately.
            val hello = helloProvider()
            sendControlLocked(output, hello)
            Log.i(
                TAG,
                "Sent hello: ${hello.display.width}x${hello.display.height} rates=${hello.display.refreshRates}"
            )

            // Step 2 (§4.2.6): Wait up to 10 seconds for CONTROL config.
            val initialConfig = waitForInitialConfig(socket, input) ?: return

            if (!validateAndApplyConfig(output, initialConfig)) {
                return
            }

            // Step 3: Remove read timeout for streaming so VFR static screens never timeout (§3.1).
            socket.soTimeout = 0

            val lastRxElapsedMs = AtomicLong(SystemClock.elapsedRealtime())

            // Step 4 (§5.3): Start 1 Hz ping loop (also guards against silently dead links).
            pingThread = Thread({
                runPingLoop(socket, output, sessionAlive, lastRxElapsedMs)
            }, "DisplayServer-Ping").apply {
                isDaemon = true
                start()
            }

            // Step 5: Main packet receive loop.
            val headerBuf = ByteArray(Protocol.HEADER_LEN)
            val skipScratch = ByteArray(8192)

            while (running.get() && sessionAlive.get()) {
                val header = PacketIo.readHeader(input, headerBuf)
                lastRxElapsedMs.set(SystemClock.elapsedRealtime())

                when (header.packetType) {
                    Protocol.PacketType.VIDEO -> {
                        val payload = readPayload(input, header.payloadLen)
                        val decoder = synchronized(decoderLock) {
                            if (videoDecoder == null && header.isKeyframe) {
                                missedKeyframeWithoutSurface = true
                            }
                            videoDecoder
                        }
                        decoder?.submitPacket(payload, header.timestampUs, header.isKeyframe)
                    }

                    Protocol.PacketType.AUDIO -> {
                        val payload = readPayload(input, header.payloadLen)
                        val decoder = synchronized(decoderLock) { audioDecoder }
                        decoder?.submitPacket(payload, header.timestampUs)
                    }

                    Protocol.PacketType.CONTROL -> {
                        val payload = readPayload(input, header.payloadLen)
                        val keepGoing = handleControlMessage(output, payload)
                        if (!keepGoing) {
                            break
                        }
                    }

                    else -> {
                        // §2.2: Skip unknown packet types cleanly without closing the connection.
                        if (header.payloadLen > 0) {
                            PacketIo.skipExact(input, header.payloadLen, skipScratch)
                        }
                    }
                }
            }
        } catch (e: ProtocolException) {
            Log.e(TAG, "Protocol violation; closing connection: ${e.message}")
            listener.onStateChanged(State.Error("Protokol hatası: ${e.message}"))
        } catch (_: EOFException) {
            Log.i(TAG, "Host closed connection (EOF)")
        } catch (e: IOException) {
            if (running.get() && sessionAlive.get()) {
                Log.i(TAG, "Connection closed: ${e.message}")
            }
        } finally {
            sessionAlive.set(false)
            pingThread?.interrupt()
            activeOutput = null
            activeSocket = null
            closeQuietly(socket)
            releaseDecoders()
            try {
                pingThread?.join(500)
            } catch (_: InterruptedException) {
            }
            Log.i(TAG, "Session cleaned up; ready for next host connection")
        }
    }

    private fun waitForInitialConfig(
        socket: Socket,
        input: BufferedInputStream
    ): ControlMessage.Config? {
        val deadlineMs = SystemClock.elapsedRealtime() + CONFIG_TIMEOUT_MS
        val headerBuf = ByteArray(Protocol.HEADER_LEN)
        val skipScratch = ByteArray(8192)

        while (running.get()) {
            val remainingMs = (deadlineMs - SystemClock.elapsedRealtime()).toInt()
            if (remainingMs <= 0) {
                Log.w(TAG, "Timed out waiting ${CONFIG_TIMEOUT_MS}ms for host config")
                return null
            }
            socket.soTimeout = remainingMs

            val header = try {
                PacketIo.readHeader(input, headerBuf)
            } catch (_: SocketTimeoutException) {
                Log.w(TAG, "Socket timeout waiting for host config")
                return null
            }

            if (header.packetType != Protocol.PacketType.CONTROL) {
                if (header.payloadLen > 0) {
                    PacketIo.skipExact(input, header.payloadLen, skipScratch)
                }
                continue
            }

            val payload = readPayload(input, header.payloadLen)
            val msg = try {
                ControlMessage.fromUtf8Bytes(payload)
            } catch (e: JSONException) {
                Log.w(TAG, "Ignoring malformed CONTROL JSON during handshake: ${e.message}")
                continue
            }

            when (msg) {
                is ControlMessage.Config -> return msg
                is ControlMessage.Error -> {
                    Log.e(TAG, "Host returned error during handshake: ${msg.code} - ${msg.message}")
                    listener.onStateChanged(State.Error("Host hatası (${msg.code}): ${msg.message}"))
                    return null
                }

                is ControlMessage.Unknown -> {
                    Log.d(TAG, "Ignoring unknown control message '${msg.type}' during handshake")
                }

                else -> {
                    Log.d(TAG, "Ignoring unexpected control message $msg while waiting for config")
                }
            }
        }
        return null
    }

    private fun validateAndApplyConfig(
        output: OutputStream,
        config: ControlMessage.Config
    ): Boolean {
        if (config.version != Protocol.VERSION) {
            sendErrorBestEffort(
                output,
                ControlErrorCode.UNSUPPORTED_VERSION,
                "client supports version ${Protocol.VERSION} only"
            )
            return false
        }
        if (!config.video.codec.equals("hevc", ignoreCase = true) &&
            !config.video.codec.equals("h264", ignoreCase = true)
        ) {
            sendErrorBestEffort(
                output,
                ControlErrorCode.UNSUPPORTED_CODEC,
                "client supports hevc or h264 video only"
            )
            return false
        }

        Log.i(
            TAG,
            "Applying config: video=${config.video.codec} ${config.video.width}x${config.video.height}@${config.video.fps} " +
                "(${config.video.bitrateKbps} kbps), audio=${config.audio?.let { "${it.codec} ${it.sampleRate}Hz ${it.channels}ch ${it.frameMs}ms" } ?: "none"}"
        )

        listener.onVideoConfigured(config.video)
        listener.onStateChanged(State.WaitingForKeyframe(config.video))

        synchronized(decoderLock) {
            // Reconfigure video decoder (resets keyframe gate per §5.2).
            videoDecoder?.release()
            videoDecoder = null
            activeVideoConfig = config.video
            missedKeyframeWithoutSurface = false

            val surface = currentSurface
            if (surface != null && surface.isValid) {
                startVideoDecoderLocked(config.video, surface)
            }

            // Reconfigure audio decoder if audio parameters changed.
            val newAudio = config.audio
            if (newAudio != activeAudioConfig) {
                audioDecoder?.release()
                audioDecoder = null
                activeAudioConfig = newAudio
                if (newAudio != null && newAudio.codec.equals("opus", ignoreCase = true)) {
                    try {
                        audioDecoder = AudioDecoder(newAudio, avSyncClock).apply { start() }
                    } catch (e: Exception) {
                        Log.e(TAG, "Failed to initialize Opus AudioDecoder", e)
                    }
                }
            }
        }
        return true
    }

    private fun startVideoDecoderLocked(config: VideoConfig, surface: Surface) {
        val sessionSocket = activeSocket
        try {
            videoDecoder = VideoDecoder(
                config = config,
                surface = surface,
                avSyncClock = avSyncClock,
                onFirstFrameRendered = {
                    listener.onStateChanged(State.Streaming(config))
                },
                onRequestKeyframe = {
                    requestKeyframeAsync()
                },
                onFatalError = { error ->
                    Log.e(TAG, "VideoDecoder fatal error; closing client session for reconnect", error)
                    val current = activeSocket
                    if (sessionSocket != null && current === sessionSocket) {
                        closeQuietly(sessionSocket)
                    } else if (sessionSocket == null) {
                        closeQuietly(current)
                    }
                }
            ).apply {
                start()
            }
        } catch (e: Exception) {
            Log.e(TAG, "Failed to start VideoDecoder", e)
            listener.onStateChanged(State.Error("Video decoder başlatılamadı (${config.codec}): ${e.message}"))
        }
    }

    private fun handleControlMessage(output: OutputStream, payload: ByteArray): Boolean {
        val msg = try {
            ControlMessage.fromUtf8Bytes(payload)
        } catch (e: JSONException) {
            Log.w(TAG, "Ignoring malformed CONTROL JSON: ${e.message}")
            return true
        }

        return when (msg) {
            is ControlMessage.Pong -> {
                val nowUs = nowMonotonicUs()
                val rttUs = (nowUs - msg.clientTimeUs).coerceAtLeast(0L)
                val offsetUs = msg.hostTimeUs - (msg.clientTimeUs + rttUs / 2L)
                avSyncClock.updateLinkStats(rttUs, offsetUs)
                listener.onLinkStats(rttUs, offsetUs)
                true
            }

            is ControlMessage.Config -> {
                Log.i(TAG, "Received mid-session config update")
                validateAndApplyConfig(output, msg)
            }

            is ControlMessage.Error -> {
                Log.e(TAG, "Host sent error: ${msg.code} - ${msg.message}")
                listener.onStateChanged(State.Error("Host hatası (${msg.code}): ${msg.message}"))
                false
            }

            is ControlMessage.Unknown -> {
                // §5: ignore unknown types for forward compatibility
                true
            }

            else -> true
        }
    }

    private fun runPingLoop(
        socket: Socket,
        output: OutputStream,
        sessionAlive: AtomicBoolean,
        lastRxElapsedMs: AtomicLong
    ) {
        var seq = 0L
        while (running.get() && sessionAlive.get()) {
            val nowUs = nowMonotonicUs()
            try {
                sendControlLocked(output, ControlMessage.Ping(seq = ++seq, clientTimeUs = nowUs))
            } catch (e: IOException) {
                if (sessionAlive.get()) {
                    Log.i(TAG, "Ping send failed; closing session: ${e.message}")
                    closeQuietly(socket)
                }
                break
            }

            try {
                Thread.sleep(PING_INTERVAL_MS)
            } catch (_: InterruptedException) {
                break
            }

            // Detect half-open dead TCP links (host replies pong to every 1 Hz ping,
            // even during completely static VFR screens).
            val silenceMs = SystemClock.elapsedRealtime() - lastRxElapsedMs.get()
            if (silenceMs > PEER_SILENCE_TIMEOUT_MS) {
                Log.w(TAG, "No packets (not even pong) received for ${silenceMs}ms; closing dead link")
                closeQuietly(socket)
                break
            }
        }
    }

    private fun requestKeyframeAsync() {
        val nowMs = SystemClock.elapsedRealtime()
        val prev = lastKeyframeRequestMs.get()
        if (nowMs - prev < KEYFRAME_REQUEST_MIN_INTERVAL_MS) return
        if (!lastKeyframeRequestMs.compareAndSet(prev, nowMs)) return

        controlTxExecutor.execute {
            val out = activeOutput ?: return@execute
            try {
                sendControlLocked(out, ControlMessage.RequestKeyframe)
                Log.i(TAG, "Sent request_keyframe to host")
            } catch (e: IOException) {
                Log.w(TAG, "Failed to send request_keyframe: ${e.message}")
            }
        }
    }

    private fun sendControlLocked(output: OutputStream, msg: ControlMessage) {
        val payload = msg.toUtf8Bytes()
        synchronized(writeLock) {
            PacketIo.writePacket(
                output = output,
                packetType = Protocol.PacketType.CONTROL,
                flags = Protocol.Flags.NONE,
                timestampUs = nowMonotonicUs(),
                payload = payload
            )
        }
    }

    private fun sendErrorBestEffort(output: OutputStream, code: String, message: String) {
        try {
            sendControlLocked(output, ControlMessage.Error(code, message))
        } catch (_: IOException) {
        }
    }

    private fun releaseDecoders() {
        synchronized(decoderLock) {
            videoDecoder?.release()
            videoDecoder = null
            audioDecoder?.release()
            audioDecoder = null
            activeVideoConfig = null
            activeAudioConfig = null
            missedKeyframeWithoutSurface = false
        }
    }

    private fun readPayload(input: BufferedInputStream, length: Int): ByteArray {
        if (length == 0) return ByteArray(0)
        val buf = ByteArray(length)
        PacketIo.readExact(input, buf, 0, length)
        return buf
    }

    private fun nowMonotonicUs(): Long = SystemClock.elapsedRealtimeNanos() / 1_000L

    private fun closeQuietly(socket: Socket?) {
        try {
            socket?.close()
        } catch (_: IOException) {
        }
    }

    private fun closeQuietly(serverSocket: ServerSocket?) {
        try {
            serverSocket?.close()
        } catch (_: IOException) {
        }
    }

    companion object {
        private const val TAG = "DisplayServer"
        private const val CONFIG_TIMEOUT_MS = 10_000L
        private const val PING_INTERVAL_MS = 1_000L
        private const val PEER_SILENCE_TIMEOUT_MS = 12_000L
        private const val KEYFRAME_REQUEST_MIN_INTERVAL_MS = 200L
        private const val SOCKET_RECV_BUF_BYTES = 2 * 1024 * 1024
        private const val INPUT_STREAM_BUF_BYTES = 256 * 1024
    }
}

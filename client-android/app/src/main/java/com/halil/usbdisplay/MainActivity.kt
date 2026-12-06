package com.halil.usbdisplay

import android.annotation.SuppressLint
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.util.Log
import android.view.Gravity
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import com.halil.usbdisplay.input.InputManager
import com.halil.usbdisplay.input.MotionInputManager
import com.halil.usbdisplay.net.DisplayServer
import com.halil.usbdisplay.protocol.AudioCaps
import com.halil.usbdisplay.protocol.ControlMessage
import com.halil.usbdisplay.protocol.DeviceInfo
import com.halil.usbdisplay.protocol.DisplayInfo
import com.halil.usbdisplay.protocol.Protocol
import com.halil.usbdisplay.protocol.VideoCaps
import com.halil.usbdisplay.protocol.VideoConfig
import java.util.Locale
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.abs
import kotlin.math.roundToInt

class MainActivity : AppCompatActivity(), SurfaceHolder.Callback, DisplayServer.Listener {

    private lateinit var rootContainer: FrameLayout
    private lateinit var surfaceView: SurfaceView
    private lateinit var statusOverlay: LinearLayout
    private lateinit var statusSubtitle: TextView
    private lateinit var statusDetail: TextView

    private lateinit var displayServer: DisplayServer
    private lateinit var inputManager: InputManager

    private var activeVideoConfig: VideoConfig? = null
    private var currentServerState: DisplayServer.State = DisplayServer.State.Waiting
    private var lastLinkStatsText: String? = null
    private val lastLinkStatsUiUpdateMs = AtomicLong(0L)

    @SuppressLint("ClickableViewAccessibility")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // Keep screen on and allow edge-to-edge rendering around display cutouts.
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.attributes = window.attributes.apply {
            layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
        }

        setContentView(R.layout.activity_main)

        rootContainer = findViewById(R.id.rootContainer)
        surfaceView = findViewById(R.id.displaySurface)
        statusOverlay = findViewById(R.id.statusOverlay)
        statusSubtitle = findViewById(R.id.statusSubtitle)
        statusDetail = findViewById(R.id.statusDetail)

        enterImmersiveMode()
        lockDisplayRefreshRate(TARGET_REFRESH_RATE_HZ)

        displayServer = DisplayServer(
            helloProvider = { buildHelloMessage() },
            listener = this
        )

        // S-Pen and multi-touch → INPUT (0x04) packets, PROTOCOL.md §6.
        inputManager = MotionInputManager { payload, timestampUs ->
            displayServer.sendInputPacket(payload, timestampUs)
        }

        surfaceView.holder.addCallback(this)
        surfaceView.setOnTouchListener { view, event ->
            inputManager.onTouchEvent(view, event)
        }
        surfaceView.setOnHoverListener { view, event ->
            inputManager.onHoverEvent(view, event)
        }

        rootContainer.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ ->
            activeVideoConfig?.let { updateSurfaceAspectRatio(it) }
        }
    }

    override fun onStart() {
        super.onStart()
        displayServer.start()
    }

    override fun onResume() {
        super.onResume()
        enterImmersiveMode()
        lockDisplayRefreshRate(TARGET_REFRESH_RATE_HZ)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            enterImmersiveMode()
            lockDisplayRefreshRate(TARGET_REFRESH_RATE_HZ)
        }
    }

    override fun onStop() {
        super.onStop()
        displayServer.stop()
    }

    // -------------------------------------------------------------------------
    // SurfaceHolder.Callback
    // -------------------------------------------------------------------------

    override fun surfaceCreated(holder: SurfaceHolder) {
        lockSurfaceFrameRate(holder.surface, TARGET_REFRESH_RATE_HZ)
        displayServer.attachSurface(holder.surface)
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        lockSurfaceFrameRate(holder.surface, TARGET_REFRESH_RATE_HZ)
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        displayServer.detachSurface()
    }

    // -------------------------------------------------------------------------
    // DisplayServer.Listener
    // -------------------------------------------------------------------------

    override fun onVideoConfigured(config: VideoConfig) {
        runOnUiThread {
            activeVideoConfig = config
            updateSurfaceAspectRatio(config)
            val targetHz = TARGET_REFRESH_RATE_HZ
            lockDisplayRefreshRate(targetHz)
            if (surfaceView.holder.surface.isValid) {
                lockSurfaceFrameRate(surfaceView.holder.surface, targetHz)
            }
        }
    }

    override fun onLinkStats(rttUs: Long, clockOffsetUs: Long) {
        val nowMs = SystemClock.elapsedRealtime()
        val prevMs = lastLinkStatsUiUpdateMs.get()
        if (prevMs != 0L && nowMs - prevMs < LINK_STATS_UPDATE_INTERVAL_MS) return
        if (!lastLinkStatsUiUpdateMs.compareAndSet(prevMs, nowMs)) return

        val skewUs = displayServer.avSyncClock.lastSkewUs
        val statsText = String.format(
            Locale.US,
            "RTT %.1f ms | A/V %+.1f ms",
            rttUs / 1_000.0,
            skewUs / 1_000.0
        )

        runOnUiThread {
            lastLinkStatsText = statsText
            when (currentServerState) {
                is DisplayServer.State.WaitingForKeyframe,
                is DisplayServer.State.Streaming -> {
                    val cfg = activeVideoConfig
                    statusDetail.text = if (cfg != null) {
                        "${cfg.width}×${cfg.height} @ ${cfg.fps} Hz (${formatCodecLabel(cfg.codec)}) · $statsText"
                    } else {
                        statsText
                    }
                    statusDetail.visibility = View.VISIBLE
                }

                else -> Unit
            }
        }
    }

    override fun onStateChanged(state: DisplayServer.State) {
        runOnUiThread {
            currentServerState = state
            when (state) {
                is DisplayServer.State.Waiting -> {
                    activeVideoConfig = null
                    lastLinkStatsText = null
                    lastLinkStatsUiUpdateMs.set(0L)
                    resetSurfaceToMatchParent()
                    statusOverlay.visibility = View.VISIBLE
                    statusSubtitle.text = getString(R.string.status_waiting)
                    val info = readPhysicalDisplayInfo()
                    statusDetail.text = "${info.width}×${info.height} @ ${info.refreshRates.firstOrNull() ?: 60} Hz"
                    statusDetail.visibility = View.VISIBLE
                }

                is DisplayServer.State.Handshaking -> {
                    lastLinkStatsText = null
                    lastLinkStatsUiUpdateMs.set(0L)
                    statusOverlay.visibility = View.VISIBLE
                    statusSubtitle.text = getString(R.string.status_handshaking)
                    statusDetail.visibility = View.GONE
                }

                is DisplayServer.State.WaitingForKeyframe -> {
                    statusOverlay.visibility = View.VISIBLE
                    statusSubtitle.text = getString(R.string.status_waiting_keyframe)
                    val baseDetail = "${state.config.width}×${state.config.height} @ ${state.config.fps} Hz (${formatCodecLabel(state.config.codec)})"
                    val stats = lastLinkStatsText
                    statusDetail.text = if (stats != null) "$baseDetail · $stats" else baseDetail
                    statusDetail.visibility = View.VISIBLE
                }

                is DisplayServer.State.Streaming -> {
                    statusOverlay.visibility = View.GONE
                }

                is DisplayServer.State.Error -> {
                    lastLinkStatsText = null
                    lastLinkStatsUiUpdateMs.set(0L)
                    statusOverlay.visibility = View.VISIBLE
                    statusSubtitle.text = state.message
                    statusDetail.visibility = View.GONE
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Display, Refresh Rate & Immersive Mode
    // -------------------------------------------------------------------------

    private fun enterImmersiveMode() {
        window.setDecorFitsSystemWindows(false)
        window.insetsController?.let { controller ->
            controller.hide(WindowInsets.Type.statusBars() or WindowInsets.Type.navigationBars())
            controller.systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        }
    }

    private fun lockDisplayRefreshRate(targetHz: Float) {
        val currentDisplay = display ?: return
        val supportedModes = currentDisplay.supportedModes
        if (supportedModes.isNullOrEmpty()) return

        // Select native (highest pixel count) display mode whose refresh rate is closest to 120 Hz.
        val maxArea = supportedModes.maxOf { it.physicalWidth.toLong() * it.physicalHeight.toLong() }
        val nativeModes = supportedModes.filter {
            it.physicalWidth.toLong() * it.physicalHeight.toLong() == maxArea
        }
        val bestMode = nativeModes.minByOrNull { abs(it.refreshRate - targetHz) } ?: return

        val attrs = window.attributes
        if (attrs.preferredDisplayModeId != bestMode.modeId) {
            attrs.preferredDisplayModeId = bestMode.modeId
            attrs.preferredRefreshRate = bestMode.refreshRate
            window.attributes = attrs
            Log.i(
                TAG,
                "Locked preferredDisplayModeId=${bestMode.modeId} " +
                    "(${bestMode.physicalWidth}x${bestMode.physicalHeight}@${bestMode.refreshRate} Hz)"
            )
        }
    }

    private fun lockSurfaceFrameRate(surface: Surface, fps: Float) {
        if (!surface.isValid) return
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                surface.setFrameRate(
                    fps,
                    Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE,
                    Surface.CHANGE_FRAME_RATE_ALWAYS
                )
            } else {
                surface.setFrameRate(
                    fps,
                    Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE
                )
            }
            Log.i(TAG, "Surface.setFrameRate($fps, FRAME_RATE_COMPATIBILITY_FIXED_SOURCE) applied")
        } catch (e: Exception) {
            Log.w(TAG, "Surface.setFrameRate failed: ${e.message}")
        }
    }

    private fun buildHelloMessage(): ControlMessage.Hello {
        return ControlMessage.Hello(
            version = Protocol.VERSION,
            device = DeviceInfo(
                manufacturer = Build.MANUFACTURER ?: "unknown",
                model = Build.MODEL ?: "unknown",
                androidSdk = Build.VERSION.SDK_INT
            ),
            display = readPhysicalDisplayInfo(),
            video = VideoCaps(
                codecs = supportedVideoCodecs(),
                maxBitrateKbps = 80_000
            ),
            audio = AudioCaps(
                codecs = listOf("opus")
            )
        )
    }

    private fun supportedVideoCodecs(): List<String> {
        val codecs = mutableListOf<String>()
        if (hasDecoderForMime(MediaFormat.MIMETYPE_VIDEO_HEVC)) codecs.add("hevc")
        if (hasDecoderForMime(MediaFormat.MIMETYPE_VIDEO_AVC)) codecs.add("h264")
        // Query failure: keep the previous behaviour (HEVC).
        return codecs.ifEmpty { mutableListOf("hevc") }
    }

    private fun hasDecoderForMime(mimeType: String): Boolean {
        return try {
            val codecList = MediaCodecList(MediaCodecList.REGULAR_CODECS)
            codecList.codecInfos.any { info ->
                !info.isEncoder && info.supportedTypes.any { it.equals(mimeType, ignoreCase = true) }
            }
        } catch (e: Exception) {
            Log.w(TAG, "Failed to query MediaCodecList for $mimeType: ${e.message}")
            false
        }
    }

    private fun formatCodecLabel(codec: String): String {
        return if (codec.equals("h264", ignoreCase = true)) "H.264" else codec.uppercase(Locale.US)
    }

    /**
     * Reads the tablet's real physical native resolution in landscape orientation (width >= height),
     * rounded down to even dimensions per `docs/PROTOCOL.md` §3.1 & §5.1, and the refresh rates
     * actually supported at that native resolution sorted descending.
     */
    private fun readPhysicalDisplayInfo(): DisplayInfo {
        val currentDisplay = display
        val supportedModes = currentDisplay?.supportedModes
            ?.filter { it.physicalWidth > 0 && it.physicalHeight > 0 }
            .orEmpty()

        val maxArea = supportedModes.maxOfOrNull {
            it.physicalWidth.toLong() * it.physicalHeight.toLong()
        }
        val nativeModes = if (maxArea != null) {
            supportedModes.filter {
                it.physicalWidth.toLong() * it.physicalHeight.toLong() == maxArea
            }
        } else {
            emptyList()
        }

        val nativeMode = nativeModes.firstOrNull()
        val (rawW, rawH) = if (nativeMode != null) {
            nativeMode.physicalWidth to nativeMode.physicalHeight
        } else {
            val activeMode = currentDisplay?.mode
            if (activeMode != null && activeMode.physicalWidth > 0 && activeMode.physicalHeight > 0) {
                activeMode.physicalWidth to activeMode.physicalHeight
            } else {
                val bounds = windowManager.maximumWindowMetrics.bounds
                bounds.width() to bounds.height()
            }
        }

        // Landscape orientation (width >= height), rounded down to even pixels.
        val landscapeW = maxOf(rawW, rawH) and 1.inv()
        val landscapeH = minOf(rawW, rawH) and 1.inv()

        val refreshRates = nativeModes
            .map { it.refreshRate.roundToInt() }
            .filter { it in 24..240 }
            .distinct()
            .sortedDescending()
            .ifEmpty { listOf(currentDisplay?.mode?.refreshRate?.roundToInt()?.takeIf { it in 24..240 } ?: 60) }

        return DisplayInfo(
            width = landscapeW.coerceAtLeast(640),
            height = landscapeH.coerceAtLeast(480),
            refreshRates = refreshRates,
            densityDpi = resources.displayMetrics.densityDpi
        )
    }

    private fun updateSurfaceAspectRatio(config: VideoConfig) {
        val containerW = rootContainer.width
        val containerH = rootContainer.height
        if (containerW <= 0 || containerH <= 0 || config.width <= 0 || config.height <= 0) return

        val videoAspect = config.width.toDouble() / config.height.toDouble()
        val containerAspect = containerW.toDouble() / containerH.toDouble()

        val targetW: Int
        val targetH: Int
        if (abs(videoAspect - containerAspect) < 0.005) {
            targetW = FrameLayout.LayoutParams.MATCH_PARENT
            targetH = FrameLayout.LayoutParams.MATCH_PARENT
        } else if (videoAspect > containerAspect) {
            targetW = containerW
            targetH = (containerW / videoAspect).roundToInt().coerceAtLeast(1)
        } else {
            targetW = (containerH * videoAspect).roundToInt().coerceAtLeast(1)
            targetH = containerH
        }

        val lp = surfaceView.layoutParams as FrameLayout.LayoutParams
        if (lp.width != targetW || lp.height != targetH || lp.gravity != Gravity.CENTER) {
            lp.width = targetW
            lp.height = targetH
            lp.gravity = Gravity.CENTER
            surfaceView.layoutParams = lp
        }
    }

    private fun resetSurfaceToMatchParent() {
        val lp = surfaceView.layoutParams as FrameLayout.LayoutParams
        if (lp.width != FrameLayout.LayoutParams.MATCH_PARENT ||
            lp.height != FrameLayout.LayoutParams.MATCH_PARENT
        ) {
            lp.width = FrameLayout.LayoutParams.MATCH_PARENT
            lp.height = FrameLayout.LayoutParams.MATCH_PARENT
            lp.gravity = Gravity.CENTER
            surfaceView.layoutParams = lp
        }
    }

    companion object {
        private const val TAG = "MainActivity"
        private const val TARGET_REFRESH_RATE_HZ = 120f
        private const val LINK_STATS_UPDATE_INTERVAL_MS = 1_000L
    }
}

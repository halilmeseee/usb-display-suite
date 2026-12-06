package com.halil.usbdisplay.input

import android.view.MotionEvent
import android.view.View
import com.halil.usbdisplay.protocol.InputPackets
import com.halil.usbdisplay.protocol.InputPackets.MAX_CONTACTS

/**
 * Callback that writes a binary payload using packet_type `0x04` (INPUT) on the active TCP stream.
 * Implementations must not block the UI thread (the network write runs on a sender thread).
 */
fun interface InputPacketSender {
    fun sendInputPacket(payload: ByteArray, timestampUs: Long)
}

/** S-Pen and multi-touch forwarding from the video surface (`docs/PROTOCOL.md` §6). */
interface InputManager {
    /** Called from the video [android.view.SurfaceView]'s touch listener. */
    fun onTouchEvent(view: View, event: MotionEvent): Boolean

    /** Called from the video [android.view.SurfaceView]'s hover listener (S-Pen air hover). */
    fun onHoverEvent(view: View, event: MotionEvent): Boolean
}

/**
 * Turns [MotionEvent]s on the video surface into INPUT packets.
 *
 * - Stylus / eraser: one PEN packet per sample, including the batched historical samples, so
 *   strokes keep their full 120-240 Hz resolution. Hover (in range), contact, pressure, tilt,
 *   barrel button and eraser are sent.
 * - Fingers: one TOUCH packet per event with every finger on the surface; a finger reported
 *   without TOUCH_CONTACT was lifted in that event.
 * - Palm rejection: while the pen is in range, finger touches are cancelled and ignored.
 *
 * The SurfaceView keeps the video's aspect ratio, so view coordinates map 1:1 onto the
 * streamed monitor.
 */
class MotionInputManager(private val sender: InputPacketSender) : InputManager {
    private var penInRange = false
    private var touchActive = false
    private var lastTouchCount = 0
    private var lastPenTimeMs = 0L

    // Reused per event (no per-event array allocation; only the payload is new).
    private val ids = IntArray(MAX_CONTACTS)
    private val states = IntArray(MAX_CONTACTS)
    private val xs = IntArray(MAX_CONTACTS)
    private val ys = IntArray(MAX_CONTACTS)
    private val pressures = IntArray(MAX_CONTACTS)

    override fun onTouchEvent(view: View, event: MotionEvent): Boolean {
        if (view.width <= 0 || view.height <= 0) return false
        if (event.actionMasked == MotionEvent.ACTION_DOWN) {
            // Deliver moves as they arrive instead of once per vsync: lower pen latency.
            view.requestUnbufferedDispatch(event)
        }
        val penIndex = stylusIndex(event)
        if (penIndex >= 0) {
            if (touchActive) cancelTouch(event)
            sendPen(view, event, penIndex, hover = false)
            return true
        }
        // Palm resting while the pen hovers. Hover moves arrive continuously, so a pen that left
        // without HOVER_EXIT (styluses without hover) stops blocking fingers after PEN_TIMEOUT_MS.
        if (penInRange && event.eventTime - lastPenTimeMs < PEN_TIMEOUT_MS) return true
        sendTouch(view, event)
        return true
    }

    override fun onHoverEvent(view: View, event: MotionEvent): Boolean {
        if (view.width <= 0 || view.height <= 0) return false
        val penIndex = stylusIndex(event)
        if (penIndex < 0) return false
        if (event.actionMasked == MotionEvent.ACTION_HOVER_ENTER) view.requestUnbufferedDispatch(event)
        sendPen(view, event, penIndex, hover = true)
        return true
    }

    private fun stylusIndex(event: MotionEvent): Int {
        for (i in 0 until event.pointerCount) {
            val tool = event.getToolType(i)
            if (tool == MotionEvent.TOOL_TYPE_STYLUS || tool == MotionEvent.TOOL_TYPE_ERASER) return i
        }
        return -1
    }

    private fun sendPen(view: View, event: MotionEvent, i: Int, hover: Boolean) {
        val action = event.actionMasked
        val eraser = event.getToolType(i) == MotionEvent.TOOL_TYPE_ERASER
        val barrel = event.buttonState and
            (MotionEvent.BUTTON_STYLUS_PRIMARY or MotionEvent.BUTTON_SECONDARY) != 0
        var state = when {
            hover -> if (action == MotionEvent.ACTION_HOVER_EXIT) 0 else InputPackets.PEN_IN_RANGE
            action == MotionEvent.ACTION_CANCEL -> 0
            action == MotionEvent.ACTION_UP ||
                (action == MotionEvent.ACTION_POINTER_UP && event.actionIndex == i) -> InputPackets.PEN_IN_RANGE
            else -> InputPackets.PEN_IN_RANGE or InputPackets.PEN_CONTACT
        }
        if (state != 0) {
            if (barrel) state = state or InputPackets.PEN_BARREL
            if (eraser) state = state or InputPackets.PEN_ERASER
        }
        penInRange = state != 0
        lastPenTimeMs = event.eventTime
        val w = view.width.toFloat()
        val h = view.height.toFloat()
        val contact = state and InputPackets.PEN_CONTACT != 0
        // Historical samples first (oldest → newest), then the current one.
        if (action == MotionEvent.ACTION_MOVE || action == MotionEvent.ACTION_HOVER_MOVE) {
            for (k in 0 until event.historySize) {
                emitPen(
                    state,
                    event.getHistoricalX(i, k) / w,
                    event.getHistoricalY(i, k) / h,
                    if (contact) event.getHistoricalPressure(i, k) else 0f,
                    event.getHistoricalAxisValue(MotionEvent.AXIS_TILT, i, k),
                    event.getHistoricalAxisValue(MotionEvent.AXIS_ORIENTATION, i, k),
                    event.getHistoricalEventTime(k) * 1000
                )
            }
        }
        emitPen(
            state,
            event.getX(i) / w,
            event.getY(i) / h,
            if (contact) event.getPressure(i) else 0f,
            event.getAxisValue(MotionEvent.AXIS_TILT, i),
            event.getAxisValue(MotionEvent.AXIS_ORIENTATION, i),
            event.eventTime * 1000
        )
    }

    private fun emitPen(state: Int, x: Float, y: Float, pressure: Float, tilt: Float, orientation: Float, timeUs: Long) {
        val (tx, ty) = InputPackets.tiltCentiDegrees(tilt, orientation)
        sender.sendInputPacket(
            InputPackets.pen(state, InputPackets.norm16(x), InputPackets.norm16(y), InputPackets.norm16(pressure), tx, ty),
            timeUs
        )
    }

    private fun sendTouch(view: View, event: MotionEvent) {
        val action = event.actionMasked
        val w = view.width.toFloat()
        val h = view.height.toFloat()
        var n = 0
        for (i in 0 until event.pointerCount) {
            if (n == MAX_CONTACTS) break
            val tool = event.getToolType(i)
            if (tool != MotionEvent.TOOL_TYPE_FINGER && tool != MotionEvent.TOOL_TYPE_UNKNOWN) continue
            val lifted = action == MotionEvent.ACTION_UP ||
                (action == MotionEvent.ACTION_POINTER_UP && event.actionIndex == i)
            ids[n] = event.getPointerId(i) and 0xFF
            states[n] = when {
                action == MotionEvent.ACTION_CANCEL -> InputPackets.TOUCH_CANCELED
                lifted -> 0
                else -> InputPackets.TOUCH_CONTACT
            }
            xs[n] = InputPackets.norm16(event.getX(i) / w)
            ys[n] = InputPackets.norm16(event.getY(i) / h)
            pressures[n] = InputPackets.norm16(event.getPressure(i))
            n++
        }
        touchActive = action != MotionEvent.ACTION_UP && action != MotionEvent.ACTION_CANCEL
        lastTouchCount = n
        sender.sendInputPacket(InputPackets.touch(n, ids, states, xs, ys, pressures), event.eventTime * 1000)
    }

    /** The pen arrived while fingers were down: end the finger gesture without a click. */
    private fun cancelTouch(event: MotionEvent) {
        for (k in 0 until lastTouchCount) states[k] = InputPackets.TOUCH_CANCELED
        sender.sendInputPacket(
            InputPackets.touch(lastTouchCount, ids, states, xs, ys, pressures),
            event.eventTime * 1000
        )
        touchActive = false
        lastTouchCount = 0
    }
}

private const val PEN_TIMEOUT_MS = 500L

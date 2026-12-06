package com.halil.usbdisplay.protocol

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test
import kotlin.math.PI

class InputPacketsTest {

    @Test
    fun penMatchesProtocolDocExample() {
        // PROTOCOL.md §6.3; the same bytes are checked by ud-protocol's input tests.
        val expected = byteArrayOf(
            0x01, 0x03, 0x80.toByte(), 0x00, 0x40, 0x00, 0x7F, 0xFF.toByte(),
            0x0B, 0xB8.toByte(), 0xFC.toByte(), 0x18, 0, 0, 0, 0
        )
        val actual = InputPackets.pen(
            InputPackets.PEN_IN_RANGE or InputPackets.PEN_CONTACT, 0x8000, 0x4000, 0x7FFF, 3000, -1000
        )
        assertArrayEquals(expected, actual)
    }

    @Test
    fun touchLayoutAndLimit() {
        val ids = intArrayOf(3, 7)
        val states = intArrayOf(InputPackets.TOUCH_CONTACT, 0)
        val xs = intArrayOf(0x0102, 0xFFFF)
        val ys = intArrayOf(0x0304, 0)
        val ps = intArrayOf(0x0506, 0)
        val b = InputPackets.touch(2, ids, states, xs, ys, ps)
        assertEquals(2 + 2 * InputPackets.TOUCH_CONTACT_LEN, b.size)
        assertArrayEquals(
            byteArrayOf(2, 2, 3, 1, 1, 2, 3, 4, 5, 6, 7, 0, 0xFF.toByte(), 0xFF.toByte(), 0, 0, 0, 0),
            b
        )
        val big = IntArray(12)
        assertEquals(2 + 10 * 8, InputPackets.touch(12, big, big, big, big, big).size)
        assertArrayEquals(byteArrayOf(2, 0), InputPackets.touch(0, big, big, big, big, big))
    }

    @Test
    fun normalizationClamps() {
        assertEquals(0, InputPackets.norm16(-0.5f))
        assertEquals(65535, InputPackets.norm16(1.7f))
        assertEquals(32768, InputPackets.norm16(0.5f))
    }

    @Test
    fun tiltFollowsWindowsAxes() {
        // Upright pen: no tilt.
        assertEquals(0 to 0, InputPackets.tiltCentiDegrees(0f, 0f))
        // 30° tilt pointing right (orientation +π/2): x = +30°, y = 0.
        val (rx, ry) = InputPackets.tiltCentiDegrees((PI / 6).toFloat(), (PI / 2).toFloat())
        assertEquals(3000.0, rx.toDouble(), 2.0)
        assertEquals(0.0, ry.toDouble(), 2.0)
        // 30° tilt pointing up (orientation 0): leans away from the user → y = -30°.
        val (ux, uy) = InputPackets.tiltCentiDegrees((PI / 6).toFloat(), 0f)
        assertEquals(0.0, ux.toDouble(), 2.0)
        assertEquals(-3000.0, uy.toDouble(), 2.0)
        // Flat pen is clamped to ±90°.
        val (fx, _) = InputPackets.tiltCentiDegrees((PI / 2).toFloat(), (PI / 2).toFloat())
        assertEquals(9000, fx)
    }
}

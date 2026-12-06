package com.halil.usbdisplay.protocol

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream

class ProtocolTest {

    @Test
    fun headerMatchesProtocolDocExamples() {
        // PROTOCOL.md §2.7 example 1: VIDEO keyframe, ts=1_000_000, len=123_456
        val videoHeader = PacketHeader(
            packetType = Protocol.PacketType.VIDEO,
            flags = Protocol.Flags.KEYFRAME,
            timestampUs = 1_000_000L,
            payloadLen = 123_456
        )
        assertArrayEquals(
            byteArrayOf(
                0x55, 0x44, 0x01, 0x01,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x0F, 0x42, 0x40,
                0x00, 0x01, 0xE2.toByte(), 0x40
            ),
            videoHeader.encode()
        )
        assertTrue(videoHeader.isKeyframe)

        // PROTOCOL.md §2.7 example 2: AUDIO normal, ts=1_010_000, len=160
        val audioHeader = PacketHeader(
            packetType = Protocol.PacketType.AUDIO,
            flags = Protocol.Flags.NONE,
            timestampUs = 1_010_000L,
            payloadLen = 160
        )
        assertArrayEquals(
            byteArrayOf(
                0x55, 0x44, 0x02, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x0F, 0x69, 0x50,
                0x00, 0x00, 0x00, 0xA0.toByte()
            ),
            audioHeader.encode()
        )
        assertFalse(audioHeader.isKeyframe)
    }

    @Test
    fun headerRoundTripAndReservedFlagBitsIgnored() {
        val original = PacketHeader(
            packetType = Protocol.PacketType.VIDEO,
            flags = 0xFE.toByte(), // reserved bits set, KEYFRAME bit 0 unset
            timestampUs = Long.MAX_VALUE - 7L,
            payloadLen = 4096
        )
        val decoded = PacketHeader.decode(original.encode())
        assertEquals(original, decoded)
        assertFalse(decoded.isKeyframe)

        val keyframeWithReserved = PacketHeader(
            packetType = Protocol.PacketType.VIDEO,
            flags = 0xFF.toByte(),
            timestampUs = 42L,
            payloadLen = 0
        )
        assertTrue(PacketHeader.decode(keyframeWithReserved.encode()).isKeyframe)
    }

    @Test
    fun rejectsBadMagicAndOversizedPayloads() {
        val badMagic = PacketHeader(Protocol.PacketType.VIDEO, 0, 0, 0).encode()
        badMagic[0] = 0x00
        try {
            PacketHeader.decode(badMagic)
            fail("Expected BadMagic")
        } catch (_: ProtocolException.BadMagic) {
            // expected
        }

        val oversizedVideo = PacketHeader(
            Protocol.PacketType.VIDEO,
            0,
            0,
            Protocol.MAX_PAYLOAD_LEN + 1
        ).encode()
        try {
            PacketHeader.decode(oversizedVideo)
            fail("Expected PayloadTooLarge for VIDEO")
        } catch (_: ProtocolException.PayloadTooLarge) {
            // expected
        }

        val oversizedControl = PacketHeader(
            Protocol.PacketType.CONTROL,
            0,
            0,
            Protocol.MAX_CONTROL_PAYLOAD_LEN + 1
        ).encode()
        try {
            PacketHeader.decode(oversizedControl)
            fail("Expected PayloadTooLarge for CONTROL")
        } catch (_: ProtocolException.PayloadTooLarge) {
            // expected
        }

        // Negative signed int (unsigned > 2 GiB) must also be rejected
        val hugeUnsignedLen = PacketHeader(Protocol.PacketType.VIDEO, 0, 0, 0).encode()
        hugeUnsignedLen[12] = 0x80.toByte()
        try {
            PacketHeader.decode(hugeUnsignedLen)
            fail("Expected PayloadTooLarge for unsigned >2GiB length")
        } catch (_: ProtocolException.PayloadTooLarge) {
            // expected
        }
    }

    @Test
    fun streamSkipsUnknownPacketTypeWithoutError() {
        val out = ByteArrayOutputStream()
        PacketIo.writePacket(out, 0x7F, 0, 1L, "skip me".toByteArray())
        PacketIo.writePacket(out, Protocol.PacketType.AUDIO, 0, 2L, "opus".toByteArray())

        val input = ByteArrayInputStream(out.toByteArray())
        val h1 = PacketIo.readHeader(input)
        assertEquals(0x7F.toByte(), h1.packetType)
        PacketIo.skipExact(input, h1.payloadLen)

        val p2 = PacketIo.readPacket(input)
        assertEquals(Protocol.PacketType.AUDIO, p2.header.packetType)
        assertArrayEquals("opus".toByteArray(), p2.payload)
    }

    @Test
    fun controlMessagesSerializeAndParseCorrectly() {
        val hello = ControlMessage.Hello(
            version = 1,
            device = DeviceInfo("samsung", "SM-X910", 34),
            display = DisplayInfo(2560, 1600, listOf(120, 60), 274),
            video = VideoCaps(listOf("hevc"), 80_000),
            audio = AudioCaps(listOf("opus"))
        )
        val parsedHello = ControlMessage.fromUtf8Bytes(hello.toUtf8Bytes())
        assertEquals(hello, parsedHello)

        // Config with null audio and unknown extra field (forward compatibility §5)
        val configJson = """
            {
              "type": "config",
              "version": 1,
              "video": { "codec": "hevc", "width": 2560, "height": 1600, "fps": 120, "bitrate_kbps": 40000 },
              "audio": null,
              "future_field": 123
            }
        """.trimIndent().toByteArray()
        val parsedConfig = ControlMessage.fromUtf8Bytes(configJson) as ControlMessage.Config
        assertEquals(2560, parsedConfig.video.width)
        assertEquals(1600, parsedConfig.video.height)
        assertEquals(120, parsedConfig.video.fps)
        assertNull(parsedConfig.audio)

        // Unknown message type ignored
        val unknown = ControlMessage.fromUtf8Bytes("""{"type":"from_the_future","x":1}""".toByteArray())
        assertEquals(ControlMessage.Unknown("from_the_future"), unknown)

        // Pong roundtrip
        val pong = ControlMessage.Pong(seq = 42, clientTimeUs = 987654321L, hostTimeUs = 123456789L)
        assertEquals(pong, ControlMessage.fromUtf8Bytes(pong.toUtf8Bytes()))

        // RequestKeyframe
        assertEquals(
            ControlMessage.RequestKeyframe,
            ControlMessage.fromUtf8Bytes(ControlMessage.RequestKeyframe.toUtf8Bytes())
        )
    }
}

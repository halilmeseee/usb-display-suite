package com.halil.usbdisplay.protocol

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream

class AnnexBTest {

    private fun nal(type: Int, vararg body: Int): ByteArray {
        val out = ByteArray(2 + body.size)
        out[0] = ((type and 0x3F) shl 1).toByte()
        out[1] = 0x01
        for (i in body.indices) {
            out[2 + i] = body[i].toByte()
        }
        return out
    }

    @Test
    fun splitsThreeAndFourByteStartCodesIntoParameterSetsAndIdr() {
        val stream = ByteArrayOutputStream().apply {
            write(byteArrayOf(0, 0, 0, 1))
            write(nal(AnnexB.HEVC_NAL_VPS, 0xAA))
            write(byteArrayOf(0, 0, 1))
            write(nal(AnnexB.HEVC_NAL_SPS, 0xBB))
            write(byteArrayOf(0, 0, 0, 1))
            write(nal(AnnexB.HEVC_NAL_PPS, 0xCC))
            write(byteArrayOf(0, 0, 0, 1))
            write(nal(AnnexB.HEVC_NAL_IDR_W_RADL, 0x80, 0x11))
        }.toByteArray()

        val slices = AnnexB.findNalSlices(stream)
        assertEquals(4, slices.size)
        assertEquals(AnnexB.HEVC_NAL_VPS, slices[0].nalType)
        assertEquals(AnnexB.HEVC_NAL_SPS, slices[1].nalType)
        assertEquals(AnnexB.HEVC_NAL_PPS, slices[2].nalType)
        assertEquals(AnnexB.HEVC_NAL_IDR_W_RADL, slices[3].nalType)
        assertTrue(AnnexB.containsIdr(stream))

        val split = AnnexB.splitKeyframe(stream)
        assertNotNull(split)
        assertEquals(3, AnnexB.findNalSlices(split!!.parameterSets).size)
        assertEquals(1, AnnexB.findNalSlices(split.frameData).size)
        assertEquals(AnnexB.HEVC_NAL_IDR_W_RADL, AnnexB.findNalSlices(split.frameData)[0].nalType)
    }

    private fun h264Nal(type: Int, nalRefIdc: Int = 3, vararg body: Int): ByteArray {
        val out = ByteArray(1 + body.size)
        out[0] = (((nalRefIdc and 0x03) shl 5) or (type and 0x1F)).toByte()
        for (i in body.indices) {
            out[1 + i] = body[i].toByte()
        }
        return out
    }

    @Test
    fun pFrameReturnsNoParameterSets() {
        val stream = ByteArrayOutputStream().apply {
            write(byteArrayOf(0, 0, 0, 1))
            write(nal(1, 0x80, 0x22))
        }.toByteArray()

        assertFalse(AnnexB.containsIdr(stream))
        assertNull(AnnexB.splitKeyframe(stream))
    }

    @Test
    fun splitsH264ThreeAndFourByteStartCodesIntoParameterSetsAndIdr() {
        val stream = ByteArrayOutputStream().apply {
            write(byteArrayOf(0, 0, 0, 1))
            write(h264Nal(AnnexB.H264_NAL_SPS, nalRefIdc = 3, 0x64, 0x00, 0x2A))
            write(byteArrayOf(0, 0, 1))
            write(h264Nal(AnnexB.H264_NAL_PPS, nalRefIdc = 3, 0xEE, 0x3C, 0x80))
            write(byteArrayOf(0, 0, 0, 1))
            write(h264Nal(AnnexB.H264_NAL_IDR, nalRefIdc = 3, 0x88, 0x84))
        }.toByteArray()

        val slices = AnnexB.findH264NalSlices(stream)
        assertEquals(3, slices.size)
        assertEquals(AnnexB.H264_NAL_SPS, slices[0].nalType)
        assertEquals(AnnexB.H264_NAL_PPS, slices[1].nalType)
        assertEquals(AnnexB.H264_NAL_IDR, slices[2].nalType)
        assertTrue(AnnexB.isH264ParameterSet(AnnexB.H264_NAL_SPS))
        assertTrue(AnnexB.isH264ParameterSet(AnnexB.H264_NAL_PPS))
        assertFalse(AnnexB.isH264ParameterSet(AnnexB.H264_NAL_IDR))
        assertTrue(AnnexB.containsH264Idr(stream))

        val split = AnnexB.splitH264Keyframe(stream)
        assertNotNull(split)
        assertEquals(2, AnnexB.findH264NalSlices(split!!.parameterSets).size)
        assertEquals(1, AnnexB.findH264NalSlices(split.frameData).size)
        assertEquals(AnnexB.H264_NAL_IDR, AnnexB.findH264NalSlices(split.frameData)[0].nalType)
    }

    @Test
    fun h264PFrameAndMissingPpsReturnNullOnSplit() {
        val pFrame = ByteArrayOutputStream().apply {
            write(byteArrayOf(0, 0, 0, 1))
            write(h264Nal(1, nalRefIdc = 2, 0x9A, 0x22))
        }.toByteArray()

        assertFalse(AnnexB.containsH264Idr(pFrame))
        assertNull(AnnexB.splitH264Keyframe(pFrame))

        val missingPps = ByteArrayOutputStream().apply {
            write(byteArrayOf(0, 0, 0, 1))
            write(h264Nal(AnnexB.H264_NAL_SPS, nalRefIdc = 3, 0x64, 0x00, 0x2A))
            write(byteArrayOf(0, 0, 0, 1))
            write(h264Nal(AnnexB.H264_NAL_IDR, nalRefIdc = 3, 0x88, 0x84))
        }.toByteArray()

        assertTrue(AnnexB.containsH264Idr(missingPps))
        assertNull(AnnexB.splitH264Keyframe(missingPps))
    }
}

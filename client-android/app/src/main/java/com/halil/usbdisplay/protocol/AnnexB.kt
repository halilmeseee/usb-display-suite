package com.halil.usbdisplay.protocol

import java.io.ByteArrayOutputStream

/**
 * Minimal HEVC (H.265) and H.264 (AVC) Annex-B helpers matching `docs/PROTOCOL.md` §3.1.
 *
 * Every KEYFRAME packet carries parameter sets (VPS+SPS+PPS for HEVC; SPS+PPS for H.264) before
 * the IDR NAL. Splitting parameter sets allows submitting them cleanly as `BUFFER_FLAG_CODEC_CONFIG`
 * on initial startup and whenever the host switches encoders mid-session (e.g. QSV <-> NVENC).
 */
object AnnexB {
    const val HEVC_NAL_IDR_W_RADL = 19
    const val HEVC_NAL_IDR_N_LP = 20
    const val HEVC_NAL_CRA = 21
    const val HEVC_NAL_VPS = 32
    const val HEVC_NAL_SPS = 33
    const val HEVC_NAL_PPS = 34

    const val H264_NAL_IDR = 5
    const val H264_NAL_SPS = 7
    const val H264_NAL_PPS = 8

    private val START_CODE_4 = byteArrayOf(0, 0, 0, 1)

    data class NalSlice(
        val offset: Int,
        val length: Int,
        val nalType: Int
    )

    data class SplitKeyframe(
        val parameterSets: ByteArray,
        val frameData: ByteArray
    )

    /**
     * Parses an HEVC Annex-B byte stream into NAL slices (excluding start codes and trailing zero padding).
     * Supports both 3-byte (`00 00 01`) and 4-byte (`00 00 00 01`) start codes.
     */
    fun findNalSlices(data: ByteArray): List<NalSlice> = findNalSlicesWith(data, isH264 = false)

    /**
     * Parses an H.264 Annex-B byte stream into NAL slices (excluding start codes and trailing zero padding).
     * Supports both 3-byte (`00 00 01`) and 4-byte (`00 00 00 01`) start codes.
     */
    fun findH264NalSlices(data: ByteArray): List<NalSlice> = findNalSlicesWith(data, isH264 = true)

    private fun findNalSlicesWith(data: ByteArray, isH264: Boolean): List<NalSlice> {
        val starts = IntArray(16)
        var count = 0
        var i = 0
        val limit = data.size - 2
        while (i < limit) {
            if (data[i] == 0.toByte() && data[i + 1] == 0.toByte() && data[i + 2] == 1.toByte()) {
                val nalStart = i + 3
                if (count == starts.size) {
                    // Fallback to dynamic list if an access unit has >16 NALs
                    return findNalSlicesDynamic(data, isH264)
                }
                starts[count++] = nalStart
                i = nalStart
            } else {
                i++
            }
        }
        if (count == 0) return emptyList()
        return buildSlices(data, starts, count, isH264)
    }

    private fun findNalSlicesDynamic(data: ByteArray, isH264: Boolean): List<NalSlice> {
        val starts = ArrayList<Int>(32)
        var i = 0
        val limit = data.size - 2
        while (i < limit) {
            if (data[i] == 0.toByte() && data[i + 1] == 0.toByte() && data[i + 2] == 1.toByte()) {
                starts.add(i + 3)
                i += 3
            } else {
                i++
            }
        }
        if (starts.isEmpty()) return emptyList()
        val arr = IntArray(starts.size) { starts[it] }
        return buildSlices(data, arr, arr.size, isH264)
    }

    private fun buildSlices(
        data: ByteArray,
        starts: IntArray,
        count: Int,
        isH264: Boolean
    ): List<NalSlice> {
        val result = ArrayList<NalSlice>(count)
        for (k in 0 until count) {
            val s = starts[k]
            var end = if (k + 1 < count) starts[k + 1] - 3 else data.size
            // Trim trailing zero bytes belonging to the next 4-byte start code.
            while (end > s && data[end - 1] == 0.toByte()) {
                end--
            }
            val len = end - s
            if (len > 0) {
                val nalType = if (isH264) {
                    data[s].toInt() and 0x1F
                } else {
                    ((data[s].toInt() and 0xFF) ushr 1) and 0x3F
                }
                result.add(NalSlice(offset = s, length = len, nalType = nalType))
            }
        }
        return result
    }

    fun isParameterSet(nalType: Int): Boolean {
        return nalType == HEVC_NAL_VPS || nalType == HEVC_NAL_SPS || nalType == HEVC_NAL_PPS
    }

    fun isH264ParameterSet(nalType: Int): Boolean {
        return nalType == H264_NAL_SPS || nalType == H264_NAL_PPS
    }

    fun containsIdr(data: ByteArray): Boolean {
        return findNalSlices(data).any {
            it.nalType == HEVC_NAL_IDR_W_RADL || it.nalType == HEVC_NAL_IDR_N_LP || it.nalType == HEVC_NAL_CRA
        }
    }

    fun containsH264Idr(data: ByteArray): Boolean {
        return findH264NalSlices(data).any { it.nalType == H264_NAL_IDR }
    }

    /**
     * Separates HEVC VPS/SPS/PPS parameter sets from the remaining slice NALs of a keyframe.
     * Returns null if VPS, SPS, and PPS are not all present or if no frame NALs remain.
     */
    fun splitKeyframe(data: ByteArray): SplitKeyframe? = splitKeyframeInternal(data, isH264 = false)

    /**
     * Separates H.264 SPS/PPS parameter sets from the remaining slice NALs of a keyframe.
     * Returns null if SPS and PPS are not both present or if no frame NALs remain.
     */
    fun splitH264Keyframe(data: ByteArray): SplitKeyframe? = splitKeyframeInternal(data, isH264 = true)

    private fun splitKeyframeInternal(data: ByteArray, isH264: Boolean): SplitKeyframe? {
        val slices = if (isH264) findH264NalSlices(data) else findNalSlices(data)
        if (slices.isEmpty()) return null

        var seenParamsMask = 0
        val requiredParamsMask = if (isH264) 0b011 else 0b111

        val csdOut = ByteArrayOutputStream(256)
        val frameOut = ByteArrayOutputStream(data.size)

        for (slice in slices) {
            val paramBit = if (isH264) {
                when (slice.nalType) {
                    H264_NAL_SPS -> 0b001
                    H264_NAL_PPS -> 0b010
                    else -> 0
                }
            } else {
                when (slice.nalType) {
                    HEVC_NAL_VPS -> 0b001
                    HEVC_NAL_SPS -> 0b010
                    HEVC_NAL_PPS -> 0b100
                    else -> 0
                }
            }
            if (paramBit != 0) {
                seenParamsMask = seenParamsMask or paramBit
                csdOut.write(START_CODE_4)
                csdOut.write(data, slice.offset, slice.length)
            } else {
                frameOut.write(START_CODE_4)
                frameOut.write(data, slice.offset, slice.length)
            }
        }

        if (seenParamsMask != requiredParamsMask || frameOut.size() == 0) {
            return null
        }

        return SplitKeyframe(
            parameterSets = csdOut.toByteArray(),
            frameData = frameOut.toByteArray()
        )
    }
}

package com.halil.usbdisplay.media

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AvSyncClockTest {

    @Test
    fun initialStateAndZeroSkewWithoutOffsetOrVideoSample() {
        var now = 1_000_000L
        val clock = AvSyncClock(nowUs = { now })

        assertFalse(clock.hasOffset)
        assertEquals(0L, clock.rttUs)
        assertEquals(0L, clock.offsetUs)
        assertEquals(0L, clock.lastSkewUs)

        // Before offset is known, video samples are ignored and skew is 0.
        clock.onVideoFrameRendered(hostTsUs = 5_000_000L)
        assertEquals(0L, clock.audioSkewUs(hostTsUs = 5_000_000L, bufferedAudioUs = 80_000L))

        // Offset known, but still no video sample rendered yet -> skew must remain 0.
        clock.updateLinkStats(rttUs = 1_000L, offsetUs = 4_000_000L)
        assertTrue(clock.hasOffset)
        assertEquals(4_000_000L, clock.offsetUs)
        assertEquals(0L, clock.audioSkewUs(hostTsUs = 5_000_000L, bufferedAudioUs = 80_000L))
    }

    @Test
    fun firstSampleSetsOffsetDirectlyAndEwmaSmoothsSubsequentSamples() {
        val clock = AvSyncClock(nowUs = { 0L })

        // First accepted sample sets offset directly.
        clock.updateLinkStats(rttUs = 1_000L, offsetUs = 10_000L)
        assertTrue(clock.hasOffset)
        assertEquals(1_000L, clock.rttUs)
        assertEquals(10_000L, clock.offsetUs)
        assertEquals(90_000L, clock.hostToLocalUs(100_000L))

        // Second accepted sample (rtt = 1_200 <= 3*1000 + 2000 = 5_000):
        // EWMA alpha = 1/8 -> 10_000 + (10_800 - 10_000) / 8 = 10_100
        clock.updateLinkStats(rttUs = 1_200L, offsetUs = 10_800L)
        assertEquals(1_200L, clock.rttUs)
        assertEquals(10_100L, clock.offsetUs)

        // Third accepted sample: 10_100 + (10_900 - 10_100) / 8 = 10_200
        clock.updateLinkStats(rttUs = 800L, offsetUs = 10_900L)
        assertEquals(800L, clock.rttUs)
        assertEquals(10_200L, clock.offsetUs)
    }

    @Test
    fun outlierRttSamplesAreIgnoredForOffsetEstimation() {
        val clock = AvSyncClock(nowUs = { 0L })

        // minRtt = 1_000 -> outlier threshold is 3*1_000 + 2_000 = 5_000
        clock.updateLinkStats(rttUs = 1_000L, offsetUs = 50_000L)
        assertEquals(50_000L, clock.offsetUs)

        // Exactly on boundary (5_000) is accepted.
        clock.updateLinkStats(rttUs = 5_000L, offsetUs = 50_800L)
        assertEquals(50_100L, clock.offsetUs)

        // Above boundary (5_001) must be ignored for offset EWMA.
        clock.updateLinkStats(rttUs = 5_001L, offsetUs = 999_999L)
        assertEquals(50_100L, clock.offsetUs)

        // Lower minRtt tightens the threshold: minRtt = 500 -> threshold = 3_500.
        clock.updateLinkStats(rttUs = 500L, offsetUs = 50_100L)
        assertEquals(50_100L, clock.offsetUs)

        // 4_000 > 3_500 -> ignored.
        clock.updateLinkStats(rttUs = 4_000L, offsetUs = 1_000_000L)
        assertEquals(50_100L, clock.offsetUs)
    }

    @Test
    fun videoLatencyAndAudioSkewComputation() {
        var now = 2_000_000L
        val clock = AvSyncClock(nowUs = { now })

        // host clock is 5_000_000 us ahead of local clock: hostToLocal(host) = host - 5_000_000.
        clock.updateLinkStats(rttUs = 1_000L, offsetUs = 5_000_000L)

        // Video frame captured at host 6_985_000 (local 1_985_000), rendered at local 2_000_000
        // -> videoLatencyUs = 15_000 us (15 ms).
        clock.onVideoFrameRendered(hostTsUs = 6_985_000L)
        assertEquals(15_000L, clock.videoLatencyUs)

        // Matching audio packet captured at host 6_995_000 (local 1_995_000) with 10_000 us buffered:
        // expected audio latency = (2_000_000 + 10_000) - 1_995_000 = 15_000 us -> skew = 0.
        assertEquals(0L, clock.audioSkewUs(hostTsUs = 6_995_000L, bufferedAudioUs = 10_000L))
        assertEquals(0L, clock.lastSkewUs)

        // Audio lagging: 90_000 us buffered -> audio latency = 95_000 us -> skew = +80_000 us.
        assertEquals(80_000L, clock.audioSkewUs(hostTsUs = 6_995_000L, bufferedAudioUs = 90_000L))
        assertEquals(80_000L, clock.lastSkewUs)

        // Audio early: 0 us buffered -> audio latency = 5_000 us -> skew = -10_000 us.
        assertEquals(-10_000L, clock.audioSkewUs(hostTsUs = 6_995_000L, bufferedAudioUs = 0L))
        assertEquals(-10_000L, clock.lastSkewUs)

        // Second video sample with 23_000 us latency -> EWMA = 15_000 + (23_000 - 15_000)/8 = 16_000 us.
        now = 2_023_000L
        clock.onVideoFrameRendered(hostTsUs = 7_000_000L)
        assertEquals(16_000L, clock.videoLatencyUs)
    }

    @Test
    fun resetClearsAllState() {
        var now = 1_000_000L
        val clock = AvSyncClock(nowUs = { now })

        clock.updateLinkStats(rttUs = 1_000L, offsetUs = 500_000L)
        clock.onVideoFrameRendered(hostTsUs = 1_480_000L)
        val skewBefore = clock.audioSkewUs(hostTsUs = 1_480_000L, bufferedAudioUs = 50_000L)
        assertEquals(50_000L, skewBefore)

        clock.reset()

        assertFalse(clock.hasOffset)
        assertEquals(0L, clock.rttUs)
        assertEquals(0L, clock.offsetUs)
        assertEquals(0L, clock.videoLatencyUs)
        assertEquals(0L, clock.lastSkewUs)
        assertEquals(0L, clock.audioSkewUs(hostTsUs = 1_480_000L, bufferedAudioUs = 50_000L))

        // After reset, a previously-high RTT is accepted as the new minRtt baseline.
        clock.updateLinkStats(rttUs = 20_000L, offsetUs = 123_456L)
        assertTrue(clock.hasOffset)
        assertEquals(20_000L, clock.rttUs)
        assertEquals(123_456L, clock.offsetUs)
    }
}

package com.halil.usbdisplay.media

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AudioSyncGateTest {

    @Test
    fun sixtyMsSkewDoesNotDrop() {
        val gate = AudioSyncGate()
        repeat(60) {
            assertFalse(gate.shouldDrop(rawSkewUs = 60_000L, bufferedAudioUs = 100_000L))
        }
        assertFalse(gate.isDropping)
    }

    @Test
    fun ninetyMsSustainedSkewDropsAndResumesBelowFortyMs() {
        val gate = AudioSyncGate()
        var droppedAny = false
        repeat(30) {
            if (gate.shouldDrop(rawSkewUs = 90_000L, bufferedAudioUs = 100_000L)) {
                droppedAny = true
            }
        }
        assertTrue(droppedAny)
        assertTrue(gate.isDropping)

        // Once skew recovers to 10 ms, gate exits drop mode quickly as EWMA crosses < 40 ms.
        var resumed = false
        repeat(20) {
            if (!gate.shouldDrop(rawSkewUs = 10_000L, bufferedAudioUs = 100_000L)) {
                resumed = true
            }
        }
        assertTrue(resumed)
        assertFalse(gate.isDropping)
    }

    @Test
    fun singleHundredMsSpikeAmongTenMsSamplesDoesNotDrop() {
        val gate = AudioSyncGate()

        repeat(20) {
            assertFalse(gate.shouldDrop(rawSkewUs = 10_000L, bufferedAudioUs = 100_000L))
        }
        assertFalse(gate.shouldDrop(rawSkewUs = 100_000L, bufferedAudioUs = 100_000L))
        repeat(20) {
            assertFalse(gate.shouldDrop(rawSkewUs = 10_000L, bufferedAudioUs = 100_000L))
        }
        assertFalse(gate.isDropping)
    }

    @Test
    fun singleHundredMsSpikeAtStartFollowedByTenMsSamplesDoesNotDrop() {
        val gate = AudioSyncGate()

        assertFalse(gate.shouldDrop(rawSkewUs = 100_000L, bufferedAudioUs = 100_000L))
        repeat(20) {
            assertFalse(gate.shouldDrop(rawSkewUs = 10_000L, bufferedAudioUs = 100_000L))
        }
        assertFalse(gate.isDropping)
    }

    @Test
    fun insufficientBacklogPreventsAndStopsDrop() {
        val gate = AudioSyncGate()

        // Even with sustained 90 ms skew, do not drop when AudioTrack backlog is <= 40 ms.
        repeat(30) {
            assertFalse(gate.shouldDrop(rawSkewUs = 90_000L, bufferedAudioUs = 40_000L))
        }
        assertFalse(gate.isDropping)

        // With sufficient backlog it drops, then immediately resumes once backlog drains <= 40 ms.
        assertTrue(gate.shouldDrop(rawSkewUs = 90_000L, bufferedAudioUs = 100_000L))
        assertTrue(gate.isDropping)
        assertFalse(gate.shouldDrop(rawSkewUs = 90_000L, bufferedAudioUs = 40_000L))
        assertFalse(gate.isDropping)
    }

    @Test
    fun backlogLimitedExitDoesNotReenterOnNextPacket() {
        val gate = AudioSyncGate()
        repeat(30) { gate.shouldDrop(rawSkewUs = 90_000L, bufferedAudioUs = 100_000L) }
        assertTrue(gate.isDropping)
        assertFalse(gate.shouldDrop(rawSkewUs = 90_000L, bufferedAudioUs = 40_000L))
        // Backlog refilled, skew still high: must not flip straight back into drop mode.
        assertFalse(gate.shouldDrop(rawSkewUs = 90_000L, bufferedAudioUs = 100_000L))
    }
}

package com.semanticcraft.koe.platform.playback

import org.junit.Assert.assertEquals
import org.junit.Test

class PlaybackSpeedStoreTest {
    @Test fun cyclesAndSnapsRatesConsistentlyWithRust() {
        var speed = PlaybackSpeed.X1
        for (rate in listOf(1f, 1.25f, 1.5f, 2f)) {
            assertEquals(PlaybackSpeed.fromRate(rate), speed)
            assertEquals(rate, speed.rate, 0f)
            speed = speed.next()
        }
        assertEquals(PlaybackSpeed.X1, speed)
        assertEquals(PlaybackSpeed.X1, PlaybackSpeed.fromRate(Float.NaN))
        assertEquals(PlaybackSpeed.X1, PlaybackSpeed.fromRate(-1f))
        assertEquals(PlaybackSpeed.X15, PlaybackSpeed.fromRate(1.45f))
        assertEquals(PlaybackSpeed.X2, PlaybackSpeed.fromRate(3f))
    }

    @Test fun clampsSeeksWithoutOverflow() {
        assertEquals(0L, PlaybackSpeedStore.clampedSeekMs(300L, -15_000L, 1_000L))
        assertEquals(900L, PlaybackSpeedStore.clampedSeekMs(300L, 600L, 1_000L))
        assertEquals(1_000L, PlaybackSpeedStore.clampedSeekMs(300L, 15_000L, 1_000L))
        assertEquals(0L, PlaybackSpeedStore.clampedSeekMs(300L, 15_000L, -1L))
        assertEquals(Long.MAX_VALUE, PlaybackSpeedStore.clampedSeekMs(Long.MAX_VALUE - 1L, 15_000L, Long.MAX_VALUE))
    }
}

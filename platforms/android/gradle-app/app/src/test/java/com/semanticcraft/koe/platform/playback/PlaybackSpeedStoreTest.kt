package com.semanticcraft.koe.platform.playback

import org.junit.Assert.assertEquals
import org.junit.Test

class PlaybackSpeedStoreTest {
    @Test fun cyclesAndRestoresOnlyKnownRates() {
        PlaybackSpeedStore.set(PlaybackSpeed.X1)
        try {
            for (rate in listOf(1f, 1.25f, 1.5f, 2f)) {
                assertEquals(PlaybackSpeed.fromRate(rate), PlaybackSpeedStore.speed.value)
                assertEquals(rate, PlaybackSpeedStore.speed.value.rate, 0f)
                PlaybackSpeedStore.cycle()
            }
            assertEquals(PlaybackSpeed.X1, PlaybackSpeedStore.speed.value)
            assertEquals(PlaybackSpeed.X1, PlaybackSpeed.fromRate(Float.NaN))
            assertEquals(PlaybackSpeed.X1, PlaybackSpeed.fromRate(1.75f))
        } finally {
            PlaybackSpeedStore.set(PlaybackSpeed.X1)
        }
    }

    @Test fun clampsSeeksWithoutOverflow() {
        assertEquals(0L, PlaybackSpeedStore.clampedSeekMs(300L, -15_000L, 1_000L))
        assertEquals(900L, PlaybackSpeedStore.clampedSeekMs(300L, 600L, 1_000L))
        assertEquals(1_000L, PlaybackSpeedStore.clampedSeekMs(300L, 15_000L, 1_000L))
        assertEquals(0L, PlaybackSpeedStore.clampedSeekMs(300L, 15_000L, -1L))
        assertEquals(Long.MAX_VALUE, PlaybackSpeedStore.clampedSeekMs(Long.MAX_VALUE - 1L, 15_000L, Long.MAX_VALUE))
    }
}

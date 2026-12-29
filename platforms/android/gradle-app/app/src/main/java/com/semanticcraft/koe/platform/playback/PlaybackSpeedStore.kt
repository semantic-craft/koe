package com.semanticcraft.koe.platform.playback

import android.content.SharedPreferences
import androidx.core.content.edit

enum class PlaybackSpeed(val rate: Float, val label: String) {
    X1(1f, "1x"), X125(1.25f, "1.25x"), X15(1.5f, "1.5x"), X2(2f, "2x");

    fun next() = entries[(ordinal + 1) % entries.size]

    companion object {
        fun fromRate(rate: Float): PlaybackSpeed = when {
            !rate.isFinite() || rate <= 1.125f -> X1
            rate <= 1.375f -> X125
            rate <= 1.75f -> X15
            else -> X2
        }
    }
}

object PlaybackSpeedStore {
    private const val KEY = "speed"
    private var preferences: SharedPreferences? = null

    fun attach(preferences: SharedPreferences) {
        this.preferences = preferences
    }

    fun savedSpeed(): PlaybackSpeed =
        PlaybackSpeed.fromRate(preferences?.getFloat(KEY, 1f) ?: 1f)

    fun save(speed: PlaybackSpeed) {
        preferences?.edit { putFloat(KEY, speed.rate) }
    }

    fun clampedSeekMs(positionMs: Long, deltaMs: Long, durationMs: Long): Long {
        val end = durationMs.coerceAtLeast(0L)
        val start = positionMs.coerceIn(0L, end)
        return start + deltaMs.coerceIn(-start, end - start)
    }
}

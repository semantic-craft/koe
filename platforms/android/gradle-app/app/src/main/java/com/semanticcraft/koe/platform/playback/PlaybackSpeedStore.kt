package com.semanticcraft.koe.platform.playback

import android.content.SharedPreferences
import androidx.core.content.edit
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow

enum class PlaybackSpeed(val rate: Float, val label: String) {
    X1(1f, "1x"), X125(1.25f, "1.25x"), X15(1.5f, "1.5x"), X2(2f, "2x");

    fun next() = entries[(ordinal + 1) % entries.size]

    companion object {
        fun fromRate(rate: Float) = entries.firstOrNull { it.rate == rate } ?: X1
    }
}

object PlaybackSpeedStore {
    private const val KEY = "speed"
    private var preferences: SharedPreferences? = null
    private val current = MutableStateFlow(PlaybackSpeed.X1)
    val speed = current.asStateFlow()

    fun attach(preferences: SharedPreferences) {
        this.preferences = preferences
        current.value = PlaybackSpeed.fromRate(preferences.getFloat(KEY, 1f))
    }

    fun cycle() = set(current.value.next())

    fun set(speed: PlaybackSpeed) {
        current.value = speed
        preferences?.edit { putFloat(KEY, speed.rate) }
    }

    fun clampedSeekMs(positionMs: Long, deltaMs: Long, durationMs: Long): Long {
        val end = durationMs.coerceAtLeast(0L)
        val start = positionMs.coerceIn(0L, end)
        return start + deltaMs.coerceIn(-start, end - start)
    }
}

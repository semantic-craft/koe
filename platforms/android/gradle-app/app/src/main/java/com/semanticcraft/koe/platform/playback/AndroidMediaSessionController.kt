package com.semanticcraft.koe.platform.playback

import android.content.Context
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.os.Handler
import android.os.Looper
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.platform.AndroidHostAdapter

class AndroidMediaSessionController(private val context: Context) : AndroidHostAdapter {
    private var store: HostSessionStore? = null
    private var session: MediaSession? = null
    private var title: String? = null
    private var durationMs = 0L

    @Synchronized
    override fun onSessionBound(store: HostSessionStore) {
        if (this.store !== store) release()
        this.store = store
        publish(store)
    }

    @Synchronized
    override fun onSessionUnbound() {
        store = null
        release()
    }

    @Synchronized
    override fun onSnapshotChanged(snapshot: HostSnapshot) {
        store?.let(::publish)
    }

    private fun publish(store: HostSessionStore) {
        val playback = store.playback.value
        val id = playback.recordId ?: return release()
        val detail = store.navigation.value.takeIf { it.detailId == id }
        val record = if (detail == null) store.records.value.firstOrNull { it.id == id } else null
        val name = detail?.detailTitle ?: record?.title ?: "Koe 录音"
        val duration = playback.asset?.durationNs?.coerceAtLeast(0L)?.div(1_000_000L)?.takeIf { it > 0L }
            ?: detail?.detailDurationMs?.takeIf { it > 0L }
            ?: record?.durationMs?.coerceAtLeast(0L)
            ?: 0L
        val media = session ?: MediaSession(context, "Koe").also {
            session = it
            it.setCallback(Transport(it, store), Handler(Looper.getMainLooper()))
        }
        if (name != title || duration != durationMs) {
            title = name
            durationMs = duration
            media.setMetadata(MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, name)
                .putString(MediaMetadata.METADATA_KEY_ARTIST, "Koe")
                .putLong(MediaMetadata.METADATA_KEY_DURATION, duration)
                .build())
        }
        val state = if (playback.isPlaying) PlaybackState.STATE_PLAYING else PlaybackState.STATE_PAUSED
        val rate = if (playback.isPlaying) PlaybackSpeedStore.speed.value.rate else 0f
        media.setPlaybackState(PlaybackState.Builder()
            .setActions(PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or PlaybackState.ACTION_PLAY_PAUSE or
                PlaybackState.ACTION_SEEK_TO or PlaybackState.ACTION_REWIND or PlaybackState.ACTION_FAST_FORWARD)
            .setState(state, playback.positionMs, rate)
            .build())
        media.isActive = true
    }

    private inner class Transport(val owner: MediaSession, val target: HostSessionStore) : MediaSession.Callback() {
        private fun dispatch(command: (Long) -> HostCommand) {
            val intent = synchronized(this@AndroidMediaSessionController) {
                if (session !== owner || target.playback.value.recordId == null) return
                command(durationMs)
            }
            target.send(intent)
        }

        override fun onPlay() = dispatch { HostCommand.Playback(true) }
        override fun onPause() = dispatch { HostCommand.Playback(false) }
        override fun onSeekTo(pos: Long) = dispatch { HostCommand.Seek(pos.coerceIn(0L, it)) }
        override fun onRewind() = skip(-15_000L)
        override fun onFastForward() = skip(15_000L)

        private fun skip(delta: Long) = dispatch {
            HostCommand.Seek(PlaybackSpeedStore.clampedSeekMs(target.playback.value.positionMs, delta, it))
        }
    }

    private fun release() {
        session?.apply {
            setCallback(null, null)
            isActive = false
            release()
        }
        session = null
        title = null
    }
}

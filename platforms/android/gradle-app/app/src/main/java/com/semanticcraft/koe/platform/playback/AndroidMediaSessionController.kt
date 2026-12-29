package com.semanticcraft.koe.platform.playback

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.drawable.Icon
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.os.Build
import android.os.Handler
import android.os.Looper
import com.semanticcraft.koe.MainActivity
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.core.KoeLogger
import com.semanticcraft.koe.platform.AndroidHostAdapter

class AndroidMediaSessionController(private val context: Context) : AndroidHostAdapter {
    private var store: HostSessionStore? = null
    private var session: MediaSession? = null
    private var actionReceiver: BroadcastReceiver? = null
    private var channelCreated = false
    private var title: String? = null
    private var durationMs = 0L
    private var lastNotifiedState: Triple<String, Boolean, Float>? = null

    @Synchronized
    override fun onSessionBound(store: HostSessionStore) {
        if (this.store !== store) release()
        this.store = store
        val saved = PlaybackSpeedStore.savedSpeed()
        if (saved != PlaybackSpeed.X1 && PlaybackSpeed.fromRate(store.playback.value.rate) == PlaybackSpeed.X1) {
            store.send(HostCommand.SetPlaybackRate(saved.rate))
        }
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
        val record = store.records.value.firstOrNull { it.id == id }
        val name = detail?.detailTitle?.takeIf { it.isNotBlank() } ?: record?.title ?: "Koe 录音"
        val duration = playback.asset?.durationNs?.coerceAtLeast(0L)?.div(1_000_000L)?.takeIf { it > 0L }
            ?: detail?.detailDurationMs?.takeIf { it > 0L }
            ?: record?.durationMs?.coerceAtLeast(0L)
            ?: 0L
        val media = session ?: MediaSession(context, "Koe").also { created ->
            session = created
            val callback = Transport(created, store)
            created.setCallback(callback, Handler(Looper.getMainLooper()))
            registerActionReceiver(callback)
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
        val effectiveRate = PlaybackSpeed.fromRate(playback.rate).rate
        val rate = if (playback.isPlaying) effectiveRate else 0f
        media.setPlaybackState(PlaybackState.Builder()
            .setActions(PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or PlaybackState.ACTION_PLAY_PAUSE or
                PlaybackState.ACTION_SEEK_TO or PlaybackState.ACTION_REWIND or PlaybackState.ACTION_FAST_FORWARD)
            .setState(state, playback.positionMs, rate)
            .build())
        media.isActive = true
        publishNotification(media, name, playback.isPlaying, effectiveRate)
    }

    private fun registerActionReceiver(transport: Transport) {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(ctx: Context?, intent: Intent?) {
                when (intent?.action) {
                    ACTION_REWIND -> transport.onRewind()
                    ACTION_PLAY -> transport.onPlay()
                    ACTION_PAUSE -> transport.onPause()
                    ACTION_FAST_FORWARD -> transport.onFastForward()
                }
            }
        }
        val filter = IntentFilter().apply {
            addAction(ACTION_REWIND)
            addAction(ACTION_PLAY)
            addAction(ACTION_PAUSE)
            addAction(ACTION_FAST_FORWARD)
        }
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                context.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
            } else {
                @Suppress("UnspecifiedRegisterReceiverFlag")
                context.registerReceiver(receiver, filter)
            }
            actionReceiver = receiver
        }.onFailure {
            KoeLogger.w("KoePlayback", "register_media_receiver", "receiver registration failed", error = it)
        }
    }

    private fun publishNotification(media: MediaSession, name: String, isPlaying: Boolean, rate: Float) {
        val stateKey = Triple(name, isPlaying, rate)
        if (lastNotifiedState == stateKey) return
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        if (!channelCreated) {
            manager.createNotificationChannel(
                NotificationChannel(CHANNEL_ID, CHANNEL_NAME, NotificationManager.IMPORTANCE_LOW),
            )
            channelCreated = true
        }
        val openIntent = Intent(context, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val openPending = PendingIntent.getActivity(
            context,
            REQ_OPEN,
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val rewindAction = Notification.Action.Builder(
            Icon.createWithResource(context, android.R.drawable.ic_media_rew),
            "后退 15 秒",
            broadcastPendingIntent(ACTION_REWIND, REQ_REWIND),
        ).build()
        val toggleAction = if (isPlaying) {
            Notification.Action.Builder(
                Icon.createWithResource(context, android.R.drawable.ic_media_pause),
                "暂停",
                broadcastPendingIntent(ACTION_PAUSE, REQ_TOGGLE),
            ).build()
        } else {
            Notification.Action.Builder(
                Icon.createWithResource(context, android.R.drawable.ic_media_play),
                "播放",
                broadcastPendingIntent(ACTION_PLAY, REQ_TOGGLE),
            ).build()
        }
        val forwardAction = Notification.Action.Builder(
            Icon.createWithResource(context, android.R.drawable.ic_media_ff),
            "快进 15 秒",
            broadcastPendingIntent(ACTION_FAST_FORWARD, REQ_FORWARD),
        ).build()
        val notification = Notification.Builder(context, CHANNEL_ID)
            .setSmallIcon(if (isPlaying) android.R.drawable.ic_media_pause else android.R.drawable.ic_media_play)
            .setContentTitle(name)
            .setContentText(if (isPlaying) "正在播放 · ${PlaybackSpeed.fromRate(rate).label}" else "已暂停")
            .setOngoing(isPlaying)
            .setOnlyAlertOnce(true)
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .setContentIntent(openPending)
            .addAction(rewindAction)
            .addAction(toggleAction)
            .addAction(forwardAction)
            .setStyle(
                Notification.MediaStyle()
                    .setMediaSession(media.sessionToken)
                    .setShowActionsInCompactView(0, 1, 2),
            )
            .build()
        runCatching {
            manager.notify(NOTIFICATION_ID, notification)
            lastNotifiedState = stateKey
        }.onFailure {
            KoeLogger.w("KoePlayback", "notify_media", "media notification post failed", error = it)
        }
    }

    private fun broadcastPendingIntent(action: String, requestCode: Int): PendingIntent {
        val intent = Intent(action).setPackage(context.packageName)
        return PendingIntent.getBroadcast(
            context,
            requestCode,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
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
        actionReceiver?.let { receiver ->
            runCatching { context.unregisterReceiver(receiver) }
        }
        actionReceiver = null
        runCatching {
            context.getSystemService(NotificationManager::class.java)?.cancel(NOTIFICATION_ID)
        }
        session?.apply {
            setCallback(null, null)
            isActive = false
            release()
        }
        session = null
        title = null
        lastNotifiedState = null
    }

    companion object {
        internal const val CHANNEL_ID = "koe_playback"
        private const val CHANNEL_NAME = "Koe 播放控制"
        internal const val NOTIFICATION_ID = 4202
        internal const val ACTION_REWIND = "com.semanticcraft.koe.playback.REWIND"
        internal const val ACTION_PLAY = "com.semanticcraft.koe.playback.PLAY"
        internal const val ACTION_PAUSE = "com.semanticcraft.koe.playback.PAUSE"
        internal const val ACTION_FAST_FORWARD = "com.semanticcraft.koe.playback.FAST_FORWARD"
        private const val REQ_OPEN = 3001
        private const val REQ_REWIND = 3002
        private const val REQ_TOGGLE = 3003
        private const val REQ_FORWARD = 3004
    }
}

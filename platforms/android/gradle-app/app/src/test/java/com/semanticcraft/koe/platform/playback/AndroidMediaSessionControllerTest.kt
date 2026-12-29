package com.semanticcraft.koe.platform.playback

import android.app.Notification
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.os.Handler
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.PlaybackAssetSnapshot
import com.semanticcraft.koe.core.PlaybackSnapshot
import com.semanticcraft.koe.core.RecordSnapshot
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.Implementation
import org.robolectric.annotation.Implements

// Capture the framework calls at the boundary where Android would use the system media service.
@Implements(MediaSession::class)
@Suppress("UNUSED_PARAMETER")
class CapturingMediaSession {
    companion object { lateinit var latest: CapturingMediaSession }
    lateinit var published: MediaMetadata
    lateinit var state: PlaybackState
    var transport: MediaSession.Callback? = null
    var enabled = false
    var released = false

    @Implementation fun __constructor__(context: Context, tag: String) { latest = this }
    @Implementation fun getSessionToken(): MediaSession.Token? = null
    @Implementation fun setCallback(callback: MediaSession.Callback?, handler: Handler?) { transport = callback }
    @Implementation fun setMetadata(value: MediaMetadata) { published = value }
    @Implementation fun setPlaybackState(value: PlaybackState) { state = value }
    @Implementation fun setActive(value: Boolean) { enabled = value }
    @Implementation fun release() { released = true }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], shadows = [CapturingMediaSession::class])
class AndroidMediaSessionControllerTest {
    @Test fun speedSurvivesReattachingPreferences() {
        val app = RuntimeEnvironment.getApplication()
        val prefs = app.getSharedPreferences("playback-test", Context.MODE_PRIVATE)
        PlaybackSpeedStore.attach(prefs)
        try {
            PlaybackSpeedStore.save(PlaybackSpeed.X2)
            PlaybackSpeedStore.attach(app.getSharedPreferences("other", Context.MODE_PRIVATE))
            assertEquals(PlaybackSpeed.X1, PlaybackSpeedStore.savedSpeed())
            PlaybackSpeedStore.attach(prefs)
            assertEquals(PlaybackSpeed.X2, PlaybackSpeedStore.savedSpeed())
        } finally {
            PlaybackSpeedStore.save(PlaybackSpeed.X1)
        }
    }

    @Test fun publishesPlaybackAndMediaNotificationAndRoutesRemoteActionsUntilReleased() {
        val app = RuntimeEnvironment.getApplication()
        val notifications = shadowOf(app.getSystemService(NotificationManager::class.java))
        val bridge = StatefulPlaybackBridgeClient(emptyMap(), mapOf("a" to 40_000L))
        bridge.snapshot = bridge.snapshot.copy(
            records = listOf(RecordSnapshot("a", "Meeting", durationMs = 55_000)),
            playback = PlaybackSnapshot(
                recordId = "a", positionMs = 10_000L,
                asset = PlaybackAssetSnapshot("a.wav", durationNs = 40_000_000_000L),
            ),
        )
        val store = HostSessionStore("/tmp/koe-media", bridge)
        val controller = AndroidMediaSessionController(app)
        store.onSnapshotChanged = controller::onSnapshotChanged
        controller.onSessionBound(store)
        val session = CapturingMediaSession.latest
        try {
            assertTrue(session.enabled)
            assertEquals("Meeting", session.published.getString(MediaMetadata.METADATA_KEY_TITLE))
            assertEquals("Koe", session.published.getString(MediaMetadata.METADATA_KEY_ARTIST))
            assertEquals(40_000L, session.published.getLong(MediaMetadata.METADATA_KEY_DURATION))
            assertEquals(PlaybackState.STATE_PAUSED, session.state.state)
            assertEquals(10_000L, session.state.position)
            val posted = notifications.getNotification(AndroidMediaSessionController.NOTIFICATION_ID)
            assertNotNull(posted)
            assertEquals(Notification.VISIBILITY_PUBLIC, posted.visibility)
            assertEquals(listOf("后退 15 秒", "播放", "快进 15 秒"), posted.actions.map { it.title.toString() })
            val actions = PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or PlaybackState.ACTION_PLAY_PAUSE or
                PlaybackState.ACTION_SEEK_TO or PlaybackState.ACTION_REWIND or PlaybackState.ACTION_FAST_FORWARD
            assertEquals(actions, session.state.actions and actions)
            val callback = checkNotNull(session.transport)
            store.send(HostCommand.SetPlaybackRate(1.5f))
            callback.onPlay()
            assertEquals(PlaybackState.STATE_PLAYING, session.state.state)
            assertEquals(1.5f, session.state.playbackSpeed, 0f)
            val playingNotif = notifications.getNotification(AndroidMediaSessionController.NOTIFICATION_ID)
            assertEquals("暂停", playingNotif.actions[1].title.toString())
            callback.onPause()
            assertEquals(PlaybackState.STATE_PAUSED, session.state.state)
            callback.onRewind()
            callback.onFastForward()
            callback.onSeekTo(32_000L)
            callback.onFastForward()
            callback.onRewind()
            callback.onSeekTo(Long.MAX_VALUE)
            assertEquals(listOf("true", "false"), bridge.dispatchedCommands.mapNotNull { it["isPlaying"]?.jsonPrimitive?.content })
            assertEquals(listOf("0", "15000", "32000", "40000", "25000", "40000"),
                bridge.dispatchedCommands.mapNotNull { it["positionMs"]?.jsonPrimitive?.content })

            store.send(HostCommand.TrashRecord("a"))
            assertFalse(session.enabled)
            assertTrue(session.released)
            assertNull(notifications.getNotification(AndroidMediaSessionController.NOTIFICATION_ID))
            store.send(HostCommand.SelectRecord("a"))
            val next = CapturingMediaSession.latest
            assertNotSame(session, next)
            assertEquals(55_000L, next.published.getLong(MediaMetadata.METADATA_KEY_DURATION))
            assertNotNull(notifications.getNotification(AndroidMediaSessionController.NOTIFICATION_ID))
            controller.onSessionUnbound()
            assertFalse(next.enabled)
            assertTrue(next.released)
            assertNull(next.transport)
            assertNull(notifications.getNotification(AndroidMediaSessionController.NOTIFICATION_ID))
            val count = bridge.dispatchedCommands.size
            callback.onPlay()
            assertEquals(count, bridge.dispatchedCommands.size)
        } finally {
            controller.onSessionUnbound()
            store.shutdown()
        }
    }

    @Test fun fallsBackToDetailDurationWhenAssetDurationIsZero() {
        val bridge = StatefulPlaybackBridgeClient(emptyMap(), mapOf("a" to 55_000L))
        bridge.snapshot = bridge.snapshot.copy(
            records = listOf(RecordSnapshot("a", "ZeroAsset", durationMs = 55_000L)),
            playback = PlaybackSnapshot(
                recordId = "a", positionMs = 10_000L,
                asset = PlaybackAssetSnapshot("a.wav", durationNs = 0L),
            ),
        )
        val store = HostSessionStore("/tmp/koe-media-zero", bridge)
        val controller = AndroidMediaSessionController(RuntimeEnvironment.getApplication())
        controller.onSessionBound(store)
        val session = CapturingMediaSession.latest
        try {
            assertEquals(55_000L, session.published.getLong(MediaMetadata.METADATA_KEY_DURATION))
            checkNotNull(session.transport).onFastForward()
            assertEquals("25000", bridge.dispatchedCommands.last()["positionMs"]?.jsonPrimitive?.content)
        } finally {
            controller.onSessionUnbound()
            store.shutdown()
        }
    }
}

package dev.clipsync.core

import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.Uri
import android.os.IBinder
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import androidx.core.content.IntentCompat
import dev.clipsync.R
import dev.clipsync.app
import dev.clipsync.plugins.clipboard.ClipSendActivity
import dev.clipsync.plugins.clipboard.ClipboardPlugin
import dev.clipsync.plugins.files.FilesPlugin
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch

/**
 * Foreground service (type connectedDevice) that keeps the links to paired devices open.
 * Runs whenever at least one device is paired; stops itself when the last one is unpaired.
 * (Users can still stop it from Android's own "Active apps" panel.)
 */
class SyncService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        running = true
        goForeground(buildNotification(getString(R.string.status_starting)))
        app.engine.start()
        // Nothing left to sync with (last device unpaired): stop, so we cost nothing.
        scope.launch { app.peers.peers.collect { if (it.isEmpty()) stopSelf() } }
        scope.launch {
            combine(SyncState.peers, app.settings.enabledPlugins) { peers, _ -> summary(peers.values) }
                .distinctUntilChanged()
                .collect { Notifications.post(this@SyncService, Notifications.ID_SERVICE, buildNotification(it)) }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // Every startForegroundService() must be answered with startForeground().
        goForeground(buildNotification(summary(SyncState.peers.value.values)))
        when (intent?.action) {
            ACTION_SEND_FILES -> {
                val uris = buildList {
                    intent.clipData?.let { clip -> for (i in 0 until clip.itemCount) clip.getItemAt(i).uri?.let(::add) }
                    if (isEmpty()) IntentCompat.getParcelableArrayListExtra(intent, EXTRA_URIS, Uri::class.java)?.let(::addAll)
                }
                // Our URI grant came with this intent: open the files now, before it can lapse.
                app.registry.get<FilesPlugin>().sendUris(uris, intent.getStringExtra(EXTRA_PEER))
            }
            ACTION_SEND_FOLDER -> intent.data?.let { tree ->
                // A picked folder: we hold a persisted read grant on the tree, released after sending.
                app.registry.get<FilesPlugin>().sendFolder(tree, intent.getStringExtra(EXTRA_PEER))
            }
        }
        if (app.peers.peers.value.isEmpty()) {
            stopSelf()
            return START_NOT_STICKY
        }
        return START_STICKY
    }

    override fun onDestroy() {
        running = false
        scope.cancel()
        app.engine.stop()
        super.onDestroy()
    }

    private fun goForeground(notification: android.app.Notification) {
        ServiceCompat.startForeground(
            this, Notifications.ID_SERVICE, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
        )
    }

    private fun summary(peers: Collection<PeerStatus>): String {
        val connected = peers.filter { it.state == LinkState.CONNECTED }
        return when {
            connected.size == 1 -> getString(R.string.status_connected_to, connected[0].name)
            connected.size > 1 -> resources.getQuantityString(R.plurals.status_connected_n, connected.size, connected.size)
            peers.any { it.state == LinkState.REJECTED } -> getString(R.string.status_rejected)
            peers.isEmpty() -> getString(R.string.status_starting)
            else -> getString(R.string.status_searching)
        }
    }

    private fun buildNotification(text: String) = NotificationCompat.Builder(this, Notifications.CHANNEL_SERVICE)
        .setSmallIcon(R.drawable.ic_stat_clipsync)
        .setContentTitle(getString(R.string.app_name))
        .setContentText(text)
        .setOngoing(true)
        .setOnlyAlertOnce(true)
        .setShowWhen(false)
        .setCategory(NotificationCompat.CATEGORY_SERVICE)
        .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
        .setContentIntent(Notifications.openAppIntent(this))
        .apply {
            if (app.registry.isEnabled(ClipboardPlugin.ID)) {
                addAction(
                    R.drawable.ic_stat_clipsync, getString(R.string.action_send_clipboard),
                    PendingIntent.getActivity(
                        this@SyncService, 1, ClipSendActivity.intent(this@SyncService),
                        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
                    ),
                )
            }
        }
        .build()

    companion object {
        /** True between onCreate and onDestroy (same process; the service never runs elsewhere). */
        @Volatile
        var running = false
            private set

        const val ACTION_SEND_FILES = "in.thecodingant.clipsync.action.SEND_FILES"
        const val ACTION_SEND_FOLDER = "in.thecodingant.clipsync.action.SEND_FOLDER"
        const val EXTRA_URIS = "uris"
        /** Which paired Mac to send to (its device id). Without it, the first connected one. */
        const val EXTRA_PEER = "peer"

        fun start(context: Context) {
            ContextCompat.startForegroundService(context, Intent(context, SyncService::class.java))
        }

        /** The app's off switch: disconnects and stops everything until turned back on. */
        fun turnOff(context: Context) {
            context.app.settings.setSyncEnabled(false)
            context.stopService(Intent(context, SyncService::class.java))
        }

        fun turnOn(context: Context) {
            context.app.settings.setSyncEnabled(true)
            context.app.ensureSyncRunning()
        }
    }
}

/** Restarts sync after boot or an app update, if the user left it on. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.action) {
            Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED -> {
                val app = context.app
                if (app.settings.startOnBoot.value) app.ensureSyncRunning()
            }
        }
    }
}

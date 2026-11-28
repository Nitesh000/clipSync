package dev.clipsync.core

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import dev.clipsync.R
import dev.clipsync.ui.MainActivity
import java.util.concurrent.atomic.AtomicInteger

object Notifications {
    const val CHANNEL_SERVICE = "sync"
    const val CHANNEL_TRANSFERS = "transfers"
    const val CHANNEL_EVENTS = "events"
    const val ID_SERVICE = 1

    private val nextId = AtomicInteger(1000)

    fun createChannels(context: Context) {
        val nm = context.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannels(
            listOf(
                NotificationChannel(CHANNEL_SERVICE, "Sync status", NotificationManager.IMPORTANCE_LOW).apply {
                    description = "Shows while ClipSync keeps the connection to your devices."
                    setShowBadge(false)
                },
                NotificationChannel(CHANNEL_TRANSFERS, "File transfers", NotificationManager.IMPORTANCE_LOW).apply {
                    description = "Progress of files being sent or received."
                    setShowBadge(false)
                },
                NotificationChannel(CHANNEL_EVENTS, "Events", NotificationManager.IMPORTANCE_DEFAULT).apply {
                    description = "Received files, incoming file requests and pairing changes."
                },
            ),
        )
    }

    fun canPost(context: Context): Boolean =
        Build.VERSION.SDK_INT < 33 ||
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED

    fun post(context: Context, id: Int, notification: Notification) {
        if (!canPost(context)) return
        try {
            NotificationManagerCompat.from(context).notify(id, notification)
        } catch (_: SecurityException) {
        }
    }

    fun cancel(context: Context, id: Int) = NotificationManagerCompat.from(context).cancel(id)

    fun newId(): Int = nextId.incrementAndGet()

    fun openAppIntent(context: Context): PendingIntent = PendingIntent.getActivity(
        context, 0,
        Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    fun event(context: Context, title: String, text: String, contentIntent: PendingIntent? = null, id: Int = newId()) {
        post(
            context, id,
            NotificationCompat.Builder(context, CHANNEL_EVENTS)
                .setSmallIcon(R.drawable.ic_stat_clipsync)
                .setContentTitle(title)
                .setContentText(text)
                .setContentIntent(contentIntent ?: openAppIntent(context))
                .setAutoCancel(true)
                .build(),
        )
    }
}

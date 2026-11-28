package dev.clipsync.plugins.files

import android.app.Activity
import android.content.ClipData
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.widget.Toast
import androidx.core.content.ContextCompat
import androidx.core.content.IntentCompat
import dev.clipsync.R
import dev.clipsync.app
import kotlinx.coroutines.launch
import dev.clipsync.core.SyncService
import dev.clipsync.plugins.clipboard.ClipSendActivity
import dev.clipsync.plugins.clipboard.ClipboardPlugin

/** Share-sheet target. Files go to the files plugin; plain text goes to the clipboard plugin. */
class ShareActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        handle(intent)
        finish()
    }

    private fun handle(intent: Intent) {
        val uris = when (intent.action) {
            Intent.ACTION_SEND -> listOfNotNull(IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java))
            Intent.ACTION_SEND_MULTIPLE ->
                IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
            else -> emptyList()
        }
        val app = app
        if (uris.isEmpty()) {
            val text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()
            if (!app.registry.isEnabled(ClipboardPlugin.ID)) return toast(getString(R.string.clip_plugin_off))
            app.settings.setSyncEnabled(true) // sharing to ClipSync = "use it now"
        app.ensureSyncRunning()
            app.appScope.launch {
                val result = app.registry.get<ClipboardPlugin>().sendTextNow(app, text)
                Toast.makeText(app, ClipSendActivity.describe(app, result), Toast.LENGTH_SHORT).show()
            }
            return
        }
        if (!app.registry.isEnabled(FilesPlugin.ID)) return toast(getString(R.string.files_plugin_off))
        if (app.peers.peers.value.isEmpty()) return toast(getString(R.string.not_paired))

        val service = Intent(this, SyncService::class.java)
            .setAction(SyncService.ACTION_SEND_FILES)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        // ClipData carries the URI grants to the service.
        val clip = ClipData.newRawUri(null, uris[0])
        uris.drop(1).forEach { clip.addItem(ClipData.Item(it)) }
        service.clipData = clip
        ContextCompat.startForegroundService(this, service)
        toast(resources.getQuantityString(R.plurals.files_sending, uris.size, uris.size))
    }

    private fun toast(text: String) = Toast.makeText(applicationContext, text, Toast.LENGTH_SHORT).show()
}

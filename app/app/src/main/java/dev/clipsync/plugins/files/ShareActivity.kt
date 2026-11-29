package dev.clipsync.plugins.files

import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.core.content.ContextCompat
import androidx.core.content.IntentCompat
import dev.clipsync.R
import dev.clipsync.app
import dev.clipsync.core.SyncService
import dev.clipsync.plugins.clipboard.ClipSendActivity
import dev.clipsync.plugins.clipboard.ClipboardPlugin
import dev.clipsync.ui.ClipSyncTheme
import dev.clipsync.ui.MainActivity
import dev.clipsync.ui.SendRequest
import dev.clipsync.ui.SendToSheet
import kotlinx.coroutines.launch

/**
 * Share-sheet target, and where "Send files/folder" in the app lands. Files and folders get the
 * "Send to" sheet; plain text goes straight to the clipboard plugin.
 */
class ShareActivity : ComponentActivity() {
    private var request: SendRequest? = null
    private var sent = false

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        val req = requestFrom(intent)
        if (req == null) {
            if (intent.hasExtra(Intent.EXTRA_STREAM)) toast(getString(R.string.files_cant_read)) else sendText(intent)
            finish()
            return
        }
        val app = app
        val problem = when {
            !app.registry.isEnabled(FilesPlugin.ID) -> getString(R.string.files_plugin_off)
            app.peers.peers.value.isEmpty() -> getString(R.string.not_paired)
            else -> null
        }
        if (problem != null) {
            toast(problem)
            release(req)
            finish()
            return
        }
        request = req
        // Sharing to ClipSync means "use it now": make sure we're connecting while the user picks.
        app.settings.setSyncEnabled(true)
        app.ensureSyncRunning()
        app.engine.reconnectNow()
        setContent {
            ClipSyncTheme {
                SendToSheet(
                    request = req,
                    onPick = { peerId -> send(req, peerId) },
                    onDismiss = { finish() },
                )
            }
        }
    }

    override fun onDestroy() {
        if (!sent && isFinishing) request?.let(::release)
        super.onDestroy()
    }

    private fun requestFrom(intent: Intent): SendRequest? = when (intent.action) {
        // Only a folder this app picked (we hold its persisted grant); this activity is exported.
        ACTION_SEND_FOLDER -> intent.data
            ?.takeIf { tree -> contentResolver.persistedUriPermissions.any { it.uri == tree && it.isReadPermission } }
            ?.let { SendRequest.Folder(it) }
        Intent.ACTION_SEND -> IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
            ?.takeIf(::isShareable)?.let { SendRequest.Files(listOf(it)) }
        Intent.ACTION_SEND_MULTIPLE -> IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
            ?.filter(::isShareable)?.takeIf { it.isNotEmpty() }?.let { SendRequest.Files(it) }
        else -> null
    }

    /**
     * content:// only. A file:// URI would be opened with this app's own access, so another app
     * could point it at ClipSync's private files.
     */
    private fun isShareable(uri: Uri) = uri.scheme.equals("content", ignoreCase = true)

    private fun send(req: SendRequest, peerId: String) {
        if (sent) return
        sent = true
        val service = Intent(this, SyncService::class.java).putExtra(SyncService.EXTRA_PEER, peerId)
        when (req) {
            is SendRequest.Folder -> service.setAction(SyncService.ACTION_SEND_FOLDER).setData(req.tree)
            is SendRequest.Files -> {
                service.setAction(SyncService.ACTION_SEND_FILES).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                // ClipData carries our URI grants to the service.
                val clip = ClipData.newRawUri(null, req.uris[0])
                req.uris.drop(1).forEach { clip.addItem(ClipData.Item(it)) }
                service.clipData = clip
            }
        }
        ContextCompat.startForegroundService(this, service)
        // Straight to the transfer's progress, like AirDrop.
        startActivity(
            Intent(this, MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_TRANSFER, "")
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),
        )
        finish()
    }

    /** A picked folder comes with a persisted grant; give it back if nothing gets sent. */
    private fun release(req: SendRequest) {
        if (req is SendRequest.Folder) {
            runCatching { contentResolver.releasePersistableUriPermission(req.tree, Intent.FLAG_GRANT_READ_URI_PERMISSION) }
        }
    }

    private fun sendText(intent: Intent) {
        val text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString() ?: return
        val app = app
        if (!app.registry.isEnabled(ClipboardPlugin.ID)) return toast(getString(R.string.clip_plugin_off))
        app.settings.setSyncEnabled(true) // sharing to ClipSync = "use it now"
        app.ensureSyncRunning()
        app.appScope.launch {
            val result = app.registry.get<ClipboardPlugin>().sendTextNow(app, text)
            Toast.makeText(app, ClipSendActivity.describe(app, result), Toast.LENGTH_SHORT).show()
        }
    }

    private fun toast(text: String) = Toast.makeText(applicationContext, text, Toast.LENGTH_SHORT).show()

    companion object {
        /** In-app "Send folder…": data = the picked tree URI (we hold a persisted read grant). */
        const val ACTION_SEND_FOLDER = "in.thecodingant.clipsync.action.PICK_SEND_FOLDER"

        fun filesIntent(context: Context, uris: List<Uri>): Intent {
            val clip = ClipData.newRawUri(null, uris[0])
            uris.drop(1).forEach { clip.addItem(ClipData.Item(it)) }
            return Intent(context, ShareActivity::class.java)
                .setAction(Intent.ACTION_SEND_MULTIPLE)
                .setType("*/*")
                .putParcelableArrayListExtra(Intent.EXTRA_STREAM, ArrayList(uris))
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                .also { it.clipData = clip }
        }

        fun folderIntent(context: Context, tree: Uri): Intent =
            Intent(context, ShareActivity::class.java).setAction(ACTION_SEND_FOLDER).setData(tree)
    }
}

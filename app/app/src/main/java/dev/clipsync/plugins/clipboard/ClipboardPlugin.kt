package dev.clipsync.plugins.clipboard

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import dev.clipsync.app
import dev.clipsync.core.toHex
import dev.clipsync.plugin.Peer
import dev.clipsync.plugin.Plugin
import dev.clipsync.plugin.PluginHost
import dev.clipsync.plugins.files.ShareActivity
import org.json.JSONObject
import java.security.MessageDigest

/**
 * `clipboard` v1: text only, max 1 MB.
 * Receiving works in the background. Sending is user-triggered (tile, notification action,
 * share sheet) because Android 10+ blocks background clipboard reads, plus a watcher while
 * the app's own UI has focus.
 */
class ClipboardPlugin : Plugin {
    override val id = ID
    override val version = 1
    override val title = "Clipboard"
    override val description =
        "Copy on your Mac, paste on your phone. To send text the other way, use the Quick Settings tile, " +
            "the notification button, or Share → ClipSync."
    override val components: List<Class<*>> = listOf(SendClipTile::class.java, ClipSendActivity::class.java, ShareActivity::class.java)

    private var host: PluginHost? = null
    private val main = Handler(Looper.getMainLooper())

    /** Hash of text we last put on the clipboard from a peer; the watcher ignores it (echo guard). */
    @Volatile private var lastAppliedHash: String? = null
    @Volatile private var lastSentHash: String? = null
    private var watcher: ClipboardManager.OnPrimaryClipChangedListener? = null

    sealed class SendResult {
        data class Sent(val peers: List<Peer>) : SendResult()
        data object NotConnected : SendResult()
        data object Empty : SendResult()
        data object TooLarge : SendResult()
        data object Skipped : SendResult()
    }

    override fun onAttach(host: PluginHost) {
        this.host = host
    }

    override fun onDetach() {
        host = null
    }

    override fun onMessage(peer: Peer, type: String, body: JSONObject) {
        if (type != "text") return
        val text = body.optString("text")
        if (text.isEmpty() || text.toByteArray().size > MAX_BYTES) return
        val hash = sha256(text)
        lastAppliedHash = hash
        lastSentHash = hash
        val context = host?.context ?: return
        main.post {
            val clip = ClipData.newPlainText("ClipSync", text)
            context.getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
        }
    }

    /**
     * Sends [text] to every connected peer. [fromWatcher] sends skip text we just received or
     * already sent, which prevents echo loops.
     */
    fun sendText(text: String?, fromWatcher: Boolean = false): SendResult {
        val h = host ?: return SendResult.NotConnected
        if (text.isNullOrEmpty()) return SendResult.Empty
        if (text.toByteArray().size > MAX_BYTES) return SendResult.TooLarge
        val hash = sha256(text)
        if (fromWatcher && (hash == lastAppliedHash || hash == lastSentHash)) return SendResult.Skipped
        val peers = h.peers()
        if (peers.isEmpty()) return SendResult.NotConnected
        val body = JSONObject().put("text", text).put("hash", hash)
        val sent = peers.filter { h.send(it, "text", body) }
        if (sent.isEmpty()) return SendResult.NotConnected
        lastSentHash = hash
        return SendResult.Sent(sent)
    }

    /** User-triggered send: if the link is dozing, reconnect first (waits up to a few seconds). */
    suspend fun sendTextNow(context: Context, text: String?): SendResult {
        if (text.isNullOrEmpty()) return SendResult.Empty
        context.app.engine.awaitPeers(ID)
        return sendText(text)
    }

    /** Reads the current clipboard. Only works while one of our windows has focus. */
    fun readClipboard(context: Context): String? {
        val cm = context.getSystemService(ClipboardManager::class.java)
        val clip = cm.primaryClip ?: return null
        if (clip.itemCount == 0) return null
        return clip.getItemAt(0).coerceToText(context)?.toString()
    }

    /** Watches the clipboard while the app UI is visible. Sensitive clips (passwords) are not auto-sent. */
    fun startWatching(context: Context) {
        if (watcher != null) return
        val cm = context.getSystemService(ClipboardManager::class.java)
        val l = ClipboardManager.OnPrimaryClipChangedListener {
            val clip = cm.primaryClip ?: return@OnPrimaryClipChangedListener
            if (isSensitive(clip.description)) return@OnPrimaryClipChangedListener
            sendText(readClipboard(context), fromWatcher = true)
        }
        cm.addPrimaryClipChangedListener(l)
        watcher = l
    }

    fun stopWatching(context: Context) {
        val l = watcher ?: return
        context.getSystemService(ClipboardManager::class.java).removePrimaryClipChangedListener(l)
        watcher = null
    }

    private fun isSensitive(desc: ClipDescription?): Boolean {
        val extras: PersistableBundle = desc?.extras ?: return false
        val key = if (Build.VERSION.SDK_INT >= 33) ClipDescription.EXTRA_IS_SENSITIVE else "android.content.extra.IS_SENSITIVE"
        return extras.getBoolean(key, false)
    }

    companion object {
        const val ID = "clipboard"
        const val MAX_BYTES = 1024 * 1024

        fun sha256(text: String): String =
            MessageDigest.getInstance("SHA-256").digest(text.toByteArray(Charsets.UTF_8)).toHex()
    }
}

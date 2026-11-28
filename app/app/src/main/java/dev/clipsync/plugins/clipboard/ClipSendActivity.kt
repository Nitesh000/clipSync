package dev.clipsync.plugins.clipboard

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.view.Gravity
import android.view.WindowManager
import android.widget.Toast
import dev.clipsync.R
import dev.clipsync.app
import kotlinx.coroutines.launch

/**
 * "Send clipboard" from the Quick Settings tile or the notification.
 *
 * Android only lets an app read the clipboard while one of its windows has focus, so this opens
 * an invisible 1×1 window, reads the clipboard the moment it gets focus, and closes straight away.
 * The send continues in the background.
 *
 * Feedback stays at the bottom of the screen, where Android's own messages appear:
 *  - Android itself shows "ClipSync pasted from your clipboard" whenever an app reads a clip it
 *    didn't copy. Apps can't turn that off.
 *  - ClipSync's result ("Sent to MacBook", "Clipboard is empty", …) follows as a normal toast.
 *    Toasts queue, so the two never overlap.
 */
class ClipSendActivity : Activity() {
    private var handled = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        noAnimation(open = true)
        window.apply {
            setLayout(1, 1)
            setGravity(Gravity.TOP or Gravity.START)
            // Touches anywhere else go to whatever is underneath.
            addFlags(WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL)
            setDimAmount(0f)
        }
        app.settings.setSyncEnabled(true) // sending is an explicit "use ClipSync now"
        app.ensureSyncRunning()
        // Should focus never arrive (e.g. a dialog on top), don't leave an invisible window behind.
        window.decorView.postDelayed({ if (!handled) finish() }, 2_000)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus || handled) return
        handled = true
        val app = app
        if (!app.registry.isEnabled(ClipboardPlugin.ID)) {
            finish()
            toast(app, getString(R.string.clip_plugin_off))
            return
        }
        val plugin = app.registry.get<ClipboardPlugin>()
        val text = plugin.readClipboard(this) // must happen now, while focused
        finish()
        app.appScope.launch { // main-thread scope; survives this activity
            toast(app, describe(app, plugin.sendTextNow(app, text)))
        }
    }

    override fun finish() {
        super.finish()
        noAnimation(open = false)
    }

    @Suppress("DEPRECATION")
    private fun noAnimation(open: Boolean) {
        if (Build.VERSION.SDK_INT >= 34) {
            overrideActivityTransition(if (open) OVERRIDE_TRANSITION_OPEN else OVERRIDE_TRANSITION_CLOSE, 0, 0)
        } else {
            overridePendingTransition(0, 0)
        }
    }

    companion object {
        fun intent(context: Context) = Intent(context, ClipSendActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

        private fun toast(context: Context, text: String) =
            Toast.makeText(context.applicationContext, text, Toast.LENGTH_SHORT).show()

        fun describe(context: Context, result: ClipboardPlugin.SendResult): String = when (result) {
            is ClipboardPlugin.SendResult.Sent ->
                context.getString(R.string.clip_sent_to, result.peers.joinToString { it.name })
            ClipboardPlugin.SendResult.Empty -> context.getString(R.string.clip_empty)
            ClipboardPlugin.SendResult.TooLarge -> context.getString(R.string.clip_too_large)
            ClipboardPlugin.SendResult.NotConnected -> context.getString(R.string.not_connected)
            ClipboardPlugin.SendResult.Skipped -> context.getString(R.string.clip_already_sent)
        }
    }
}

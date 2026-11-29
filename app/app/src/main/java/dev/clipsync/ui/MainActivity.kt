package dev.clipsync.ui

import androidx.compose.foundation.layout.consumeWindowInsets
import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Build
import androidx.compose.material.icons.filled.Home
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.Icon
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.core.content.ContextCompat
import androidx.compose.ui.graphics.vector.ImageVector
import dev.clipsync.app
import dev.clipsync.core.SyncState
import dev.clipsync.plugins.clipboard.ClipboardPlugin
import dev.clipsync.plugins.fastlane.FastLanePlugin

class MainActivity : ComponentActivity() {
    /** A pair link delivered by deep link (e.g. scanned with the system camera). */
    private val pendingLink = mutableStateOf<String?>(null)
    /** A transfer to show, from tapping a transfer notification. */
    private val pendingTransfer = mutableStateOf<String?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        pendingLink.value = linkFrom(intent)
        pendingTransfer.value = intent?.getStringExtra(EXTRA_TRANSFER)
        setContent {
            ClipSyncTheme {
                AppRoot(
                    pendingLink.value, onLinkConsumed = { pendingLink.value = null },
                    pendingTransfer.value, onTransferConsumed = { pendingTransfer.value = null },
                )
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        linkFrom(intent)?.let { pendingLink.value = it }
        intent.getStringExtra(EXTRA_TRANSFER)?.let { pendingTransfer.value = it }
    }

    override fun onStart() {
        super.onStart()
        SyncState.uiVisible.value = true
        app.ensureSyncRunning()
        app.engine.reconnectNow()
        if (app.registry.isEnabled(ClipboardPlugin.ID)) app.registry.get<ClipboardPlugin>().startWatching(this)
    }

    override fun onStop() {
        SyncState.uiVisible.value = false
        app.registry.get<ClipboardPlugin>().stopWatching(this)
        super.onStop()
    }

    private fun linkFrom(intent: Intent?): String? =
        intent?.takeIf { it.action == Intent.ACTION_VIEW }?.dataString?.takeIf { it.startsWith("clipsync://", true) }

    companion object {
        const val EXTRA_TRANSFER = "in.thecodingant.clipsync.extra.TRANSFER"
    }
}

private enum class Tab(val label: String, val icon: ImageVector) {
    DEVICES("Devices", Icons.Filled.Home),
    PLUGINS("Plugins", Icons.Filled.Build),
    SETTINGS("Settings", Icons.Filled.Settings),
}

@Composable
private fun AppRoot(
    deepLink: String?,
    onLinkConsumed: () -> Unit,
    transferId: String?,
    onTransferConsumed: () -> Unit,
) {
    var tab by rememberSaveable { mutableStateOf(Tab.DEVICES) }
    var pairing by rememberSaveable { mutableStateOf(false) }
    var showTransfers by rememberSaveable { mutableStateOf(false) }
    var highlight by rememberSaveable { mutableStateOf<String?>(null) }

    LaunchedEffect(transferId) {
        if (transferId != null) {
            highlight = transferId
            showTransfers = true
            onTransferConsumed()
        }
    }
    var initialLink by rememberSaveable { mutableStateOf<String?>(null) }

    LaunchedEffect(deepLink) {
        if (deepLink != null) {
            initialLink = deepLink
            pairing = true
            onLinkConsumed()
        }
    }

    val context = LocalContext.current
    val app = context.app
    val startupPermissions = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {}
    LaunchedEffect(Unit) {
        if (Build.VERSION.SDK_INT >= 33) {
            // Notifications for transfer progress; Nearby devices for fast transfer's private hotspot
            // (only if this phone can do it and the user hasn't turned it off).
            val wanted = buildList {
                add(Manifest.permission.POST_NOTIFICATIONS)
                if (FastLanePlugin.ID in app.settings.enabledPlugins.value &&
                    FastLanePlugin.hardwareUnsupportedReason(context) == null
                ) {
                    add(Manifest.permission.NEARBY_WIFI_DEVICES)
                }
            }.filter { ContextCompat.checkSelfPermission(context, it) != PackageManager.PERMISSION_GRANTED }
            if (wanted.isNotEmpty()) startupPermissions.launch(wanted.toTypedArray())
        }
    }

    if (showTransfers) {
        BackHandler { showTransfers = false }
        TransfersScreen(
            highlight = highlight?.let { runCatching { java.util.UUID.fromString(it) }.getOrNull() },
            onClose = { showTransfers = false; highlight = null },
        )
        return
    }

    if (pairing) {
        BackHandler { pairing = false }
        PairScreen(initialLink = initialLink, onClose = { pairing = false; initialLink = null })
        return
    }

    Scaffold(
        bottomBar = {
            NavigationBar {
                Tab.entries.forEach {
                    NavigationBarItem(
                        selected = tab == it,
                        onClick = { tab = it },
                        icon = { Icon(it.icon, contentDescription = null) },
                        label = { Text(it.label) },
                    )
                }
            }
        },
    ) { padding ->
        // Consumed, so a screen that makes room for the keyboard doesn't also count the tab bar twice.
        val modifier = Modifier.padding(padding).consumeWindowInsets(padding)
        when (tab) {
            Tab.DEVICES -> DevicesScreen(modifier, onPair = { pairing = true }, onTransfers = { showTransfers = true })
            Tab.PLUGINS -> PluginsScreen(modifier)
            Tab.SETTINGS -> SettingsScreen(modifier)
        }
    }
}

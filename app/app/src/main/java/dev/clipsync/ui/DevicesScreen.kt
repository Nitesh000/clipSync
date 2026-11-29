package dev.clipsync.ui

import androidx.compose.ui.text.style.TextAlign
import android.content.Intent
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.ui.res.painterResource
import dev.clipsync.R
import dev.clipsync.plugins.files.ShareActivity
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.Send
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.clipsync.app
import kotlinx.coroutines.launch
import dev.clipsync.core.LinkState
import dev.clipsync.core.PairedPeer
import dev.clipsync.core.PeerStatus
import dev.clipsync.core.SyncState
import dev.clipsync.plugins.files.FilesPlugin
import dev.clipsync.plugins.files.Transfers
import androidx.compose.foundation.clickable
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material.icons.filled.List
import dev.clipsync.core.SyncService
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Switch
import dev.clipsync.plugins.clipboard.ClipSendActivity
import dev.clipsync.plugins.clipboard.ClipboardPlugin
import dev.clipsync.plugins.fastlane.FastLanePlugin

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun DevicesScreen(modifier: Modifier, onPair: () -> Unit, onTransfers: () -> Unit) {
    val context = LocalContext.current
    val app = context.app
    val peers by app.peers.peers.collectAsStateWithLifecycle()
    val statuses by SyncState.peers.collectAsStateWithLifecycle()
    val running by SyncState.running.collectAsStateWithLifecycle()
    val discovered by SyncState.discovered.collectAsStateWithLifecycle()
    val enabledPlugins by app.settings.enabledPlugins.collectAsStateWithLifecycle()
    val syncOn by app.settings.syncEnabled.collectAsStateWithLifecycle()
    val transfers by Transfers.list.collectAsStateWithLifecycle()
    var unpairTarget by remember { mutableStateOf<PairedPeer?>(null) }
    var addressTarget by remember { mutableStateOf<PairedPeer?>(null) }
    var sendMenu by remember { mutableStateOf(false) }
    // Picked files and folders go through the same "Send to" sheet as the share sheet.
    val pickFiles = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        if (uris.isNotEmpty()) context.startActivity(ShareActivity.filesIntent(context, uris))
    }
    val pickFolder = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocumentTree()) { tree ->
        if (tree != null) {
            // Persisted, so the grant outlives this screen while the folder sends; released when done.
            runCatching { context.contentResolver.takePersistableUriPermission(tree, Intent.FLAG_GRANT_READ_URI_PERMISSION) }
            context.startActivity(ShareActivity.folderIntent(context, tree))
        }
    }

    if (sendMenu) {
        AlertDialog(
            onDismissRequest = { sendMenu = false },
            icon = { Icon(painterResource(R.drawable.ic_upload), null) },
            title = { Text("What do you want to send?", textAlign = TextAlign.Center) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    SendChoice(R.drawable.ic_file, "Files", "One or more files, any size") {
                        sendMenu = false
                        pickFiles.launch(arrayOf("*/*"))
                    }
                    SendChoice(R.drawable.ic_folder, "Folder", "A whole folder, with its subfolders") {
                        sendMenu = false
                        pickFolder.launch(null)
                    }
                }
            },
            confirmButton = {},
            dismissButton = { TextButton(onClick = { sendMenu = false }) { Text("Cancel") } },
        )
    }

    Scaffold(
        modifier = modifier,
        topBar = {
            TopAppBar(
                title = { Text("ClipSync") },
                actions = {
                    if (peers.isNotEmpty()) IconButton(onClick = onPair) { Icon(Icons.Filled.Add, contentDescription = "Pair device") }
                    IconButton(onClick = onTransfers) { Icon(Icons.Filled.List, contentDescription = "Transfers") }
                },
            )
        },
        floatingActionButton = {
            if (peers.isEmpty()) {
                ExtendedFloatingActionButton(onClick = onPair, icon = { Icon(Icons.Filled.Add, null) }, text = { Text("Pair device") })
            } else if (FilesPlugin.ID in enabledPlugins) {
                ExtendedFloatingActionButton(
                    onClick = { sendMenu = true },
                    icon = { Icon(painterResource(R.drawable.ic_upload), null) },
                    text = { Text("Send") },
                )
            }
        },
    ) { inner ->
        LazyColumn(
            modifier = Modifier.padding(inner).fillMaxSize(),
            contentPadding = PaddingValues(16.dp, 8.dp, 16.dp, 96.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (peers.isNotEmpty()) {
                item {
                    val connected = statuses.values.filter { it.state == LinkState.CONNECTED }
                    Card(
                        Modifier.fillMaxWidth(),
                        colors = CardDefaults.cardColors(
                            containerColor = if (syncOn) MaterialTheme.colorScheme.primaryContainer
                            else MaterialTheme.colorScheme.surfaceVariant,
                        ),
                    ) {
                        ListItem(
                            colors = cardListItemColors(),
                            headlineContent = {
                                Text(if (syncOn) "ClipSync is on" else "ClipSync is off", style = MaterialTheme.typography.titleMedium)
                            },
                            supportingContent = {
                                Text(
                                    when {
                                        !syncOn -> "Paused. Nothing runs in the background until you turn it back on."
                                        connected.isNotEmpty() -> "Syncing with " + connected.joinToString { it.name }
                                        else -> "Waiting for your Mac…"
                                    },
                                )
                            },
                            trailingContent = {
                                Switch(
                                    checked = syncOn,
                                    onCheckedChange = { on -> if (on) SyncService.turnOn(context) else SyncService.turnOff(context) },
                                )
                            },
                        )
                    }
                }
            }

            val active = transfers.filter { it.active }
            if (active.isNotEmpty()) {
                item {
                    Card(Modifier.fillMaxWidth().clickable(onClick = onTransfers)) {
                        ListItem(
                            colors = cardListItemColors(),
                            headlineContent = {
                                Text(if (active.size == 1) active[0].name else "${active.size} transfers in progress", maxLines = 1)
                            },
                            supportingContent = {
                                val t = active[0]
                                Column {
                                    if (t.state == Transfers.State.RUNNING) {
                                        LinearProgressIndicator(progress = { t.fraction }, modifier = Modifier.fillMaxWidth().padding(vertical = 6.dp))
                                        Text(
                                            listOfNotNull(
                                                t.takeIf { it.isBatch }?.let { "${it.filesDone} of ${it.files} files" },
                                                "${t.percent}%",
                                                FilesPlugin.formatRate(t.bytesPerSecond),
                                                "tap for details",
                                            ).joinToString(" · "),
                                        )
                                    } else {
                                        LinearProgressIndicator(Modifier.fillMaxWidth().padding(vertical = 6.dp))
                                        Text(t.detail ?: "Starting…")
                                    }
                                }
                            },
                        )
                    }
                }
            }

            if (peers.isEmpty()) {
                item {
                    Box(Modifier.fillMaxWidth().padding(vertical = 32.dp), contentAlignment = Alignment.Center) {
                        Column(horizontalAlignment = Alignment.CenterHorizontally) {
                            Text("No Mac paired yet", style = MaterialTheme.typography.titleMedium)
                            Spacer(Modifier.size(4.dp))
                            Text(
                                "On your Mac, choose “Pair New Device…” from the ClipSync menu bar icon. Then tap Pair device here and scan the code.",
                                style = MaterialTheme.typography.bodyMedium,
                                textAlign = TextAlign.Center,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
            }

            items(peers, key = { it.id }) { peer ->
                PeerCard(
                    peer = peer,
                    status = statuses[peer.id],
                    running = running,
                    clipboardOn = ClipboardPlugin.ID in enabledPlugins,
                    pluginTitles = app.registry.all.filter { it.id != FastLanePlugin.ID }.associate { it.id to it.title },
                    onSendClipboard = {
                        val plugin = app.registry.get<ClipboardPlugin>()
                        val text = plugin.readClipboard(context)
                        app.appScope.launch {
                            val msg = ClipSendActivity.describe(app, plugin.sendTextNow(app, text))
                            Toast.makeText(app, msg, Toast.LENGTH_SHORT).show()
                        }
                    },
                    onEditAddress = { addressTarget = peer },
                    onUnpair = { unpairTarget = peer },
                )
            }

            if (running && discovered.isNotEmpty()) {
                item {
                    Text(
                        "Macs nearby",
                        style = MaterialTheme.typography.titleSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.padding(top = 8.dp),
                    )
                }
                items(discovered, key = { "d:" + it.serviceName }) { s ->
                    val paired = peers.any { it.id == s.id }
                    ListItem(
                        colors = cardListItemColors(),
                        headlineContent = { Text(s.name) },
                        supportingContent = { Text(if (paired) "Paired" else "Not paired") },
                    )
                }
            }
        }
    }

    unpairTarget?.let { peer ->
        AlertDialog(
            onDismissRequest = { unpairTarget = null },
            title = { Text("Unpair ${peer.name}?") },
            text = { Text("This phone will stop syncing with ${peer.name}. You can pair again at any time.") },
            confirmButton = {
                TextButton(onClick = {
                    app.engine.unpair(peer.id)
                    unpairTarget = null
                }) { Text("Unpair") }
            },
            dismissButton = { TextButton(onClick = { unpairTarget = null }) { Text("Cancel") } },
        )
    }

    addressTarget?.let { peer ->
        AddressDialog(
            peer = peer,
            onDismiss = { addressTarget = null },
            onSave = { host, port ->
                app.peers.update(peer.id) { it.copy(manualHost = host, manualPort = port ?: 0) }
                app.engine.reconnectNow()
                addressTarget = null
            },
        )
    }
}

@Composable
private fun PeerCard(
    peer: PairedPeer,
    status: PeerStatus?,
    running: Boolean,
    clipboardOn: Boolean,
    pluginTitles: Map<String, String>,
    onSendClipboard: () -> Unit,
    onEditAddress: () -> Unit,
    onUnpair: () -> Unit,
) {
    val (label, color) = when {
        !running -> "Sync is off" to MaterialTheme.colorScheme.outline
        status == null -> "Starting…" to MaterialTheme.colorScheme.outline
        else -> when (status.state) {
            LinkState.CONNECTED -> "Connected" to Color(0xFF2E7D32)
            LinkState.CONNECTING -> "Connecting…" to Color(0xFFF9A825)
            LinkState.SEARCHING -> "Looking for it on your Wi-Fi…" to Color(0xFFF9A825)
            LinkState.WAITING -> "Not reachable. Retrying…" to MaterialTheme.colorScheme.outline
            LinkState.REJECTED -> "Needs pairing again" to MaterialTheme.colorScheme.error
        }
    }
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(16.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Surface(Modifier.size(10.dp).clip(CircleShape), color = color) {}
                Spacer(Modifier.width(10.dp))
                Column(Modifier.weight(1f)) {
                    Text(peer.name, style = MaterialTheme.typography.titleMedium)
                    Text(
                        label,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                IconButton(onClick = onEditAddress) { Icon(Icons.Filled.Edit, contentDescription = "Connect by IP") }
                IconButton(onClick = onUnpair) { Icon(Icons.Filled.Delete, contentDescription = "Unpair") }
            }
            status?.detail?.takeIf { status.state == LinkState.REJECTED }?.let {
                Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(top = 8.dp))
            }
            if (status?.state == LinkState.CONNECTED) {
                if (status.activePlugins.isNotEmpty()) {
                    Text(
                        status.activePlugins.mapNotNull { pluginTitles[it] }.sorted().joinToString(" · "),
                        style = MaterialTheme.typography.bodySmall,
                        modifier = Modifier.padding(top = 8.dp),
                    )
                }
                if (clipboardOn) {
                    OutlinedButton(onClick = onSendClipboard, modifier = Modifier.padding(top = 8.dp)) {
                        Icon(Icons.Filled.Send, null, Modifier.size(18.dp))
                        Spacer(Modifier.width(8.dp))
                        Text("Send clipboard")
                    }
                }
            }
        }
    }
}

@Composable
private fun AddressDialog(peer: PairedPeer, onDismiss: () -> Unit, onSave: (String?, Int?) -> Unit) {
    var host by remember { mutableStateOf(peer.manualHost.orEmpty()) }
    var port by remember { mutableStateOf(peer.manualPort.takeIf { it > 0 }?.toString().orEmpty()) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Connect by IP address") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Only needed if your Mac doesn't show up automatically, which happens on some routers. Leave it empty to find it automatically.")
                OutlinedTextField(host, { host = it.trim() }, label = { Text("IP address") }, singleLine = true)
                OutlinedTextField(
                    port, { port = it.filter(Char::isDigit).take(5) }, label = { Text("Port") }, singleLine = true,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                )
                peer.lastHost?.let { Text("Last seen at $it:${peer.lastPort}", style = MaterialTheme.typography.bodySmall) }
            }
        },
        confirmButton = {
            TextButton(onClick = { onSave(host.ifBlank { null }, port.toIntOrNull()) }) { Text("Save") }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}

@Composable
private fun SendChoice(icon: Int, title: String, subtitle: String, onClick: () -> Unit) {
    Surface(
        onClick = onClick,
        shape = MaterialTheme.shapes.large,
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        modifier = Modifier.fillMaxWidth(),
    ) {
        ListItem(
            leadingContent = { Icon(painterResource(icon), null, tint = MaterialTheme.colorScheme.primary) },
            headlineContent = { Text(title, style = MaterialTheme.typography.titleMedium) },
            supportingContent = { Text(subtitle) },
            colors = androidx.compose.material3.ListItemDefaults.colors(containerColor = Color.Transparent),
        )
    }
}

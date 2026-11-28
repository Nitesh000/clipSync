package dev.clipsync.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import android.content.pm.PackageManager
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import dev.clipsync.plugins.fastlane.FastLanePlugin
import dev.clipsync.plugins.files.FilesPlugin
import androidx.compose.foundation.layout.Column
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.TextButton
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.clipsync.app
import dev.clipsync.core.LinkState
import dev.clipsync.core.SyncState

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun PluginsScreen(modifier: Modifier) {
    val context = LocalContext.current
    val app = context.app
    val enabled by app.settings.enabledPlugins.collectAsStateWithLifecycle()
    val statuses by SyncState.peers.collectAsStateWithLifecycle()
    var pendingEnable by remember { mutableStateOf<String?>(null) }
    var resumeTick by remember { mutableIntStateOf(0) }
    LifecycleEventEffect(Lifecycle.Event.ON_RESUME) { resumeTick++ }

    val permissionLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { result ->
        val id = pendingEnable
        pendingEnable = null
        if (id != null && result.values.all { it }) {
            app.registry.setEnabled(id, true)
        } else if (id != null) {
            Toast.makeText(context, "ClipSync needs that permission to turn this on", Toast.LENGTH_SHORT).show()
        }
        resumeTick++
    }

    fun toggle(plugin: dev.clipsync.plugin.Plugin, on: Boolean, force: Boolean = false) {
        val missing = plugin.requiredPermissions.filter {
            ContextCompat.checkSelfPermission(context, it) != PackageManager.PERMISSION_GRANTED
        }
        if (on && missing.isNotEmpty()) {
            if (force) app.registry.setEnabled(plugin.id, false) // re-enabled once granted
            pendingEnable = plugin.id
            permissionLauncher.launch(missing.toTypedArray())
        } else {
            app.registry.setEnabled(plugin.id, on)
        }
    }

    Scaffold(modifier = modifier, topBar = { TopAppBar(title = { Text("Plugins") }) }) { inner ->
        LazyColumn(
            Modifier.padding(inner).fillMaxSize(),
            contentPadding = PaddingValues(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            item {
                Text(
                    "Choose what ClipSync does. Anything you turn off stops completely, including its tile " +
                        "and share-sheet entry.",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            // Fast transfer is shown as an option of Files, not as a plugin of its own.
            items(app.registry.all.filter { it.id != FastLanePlugin.ID }, key = { it.id }) { plugin ->
                val on = plugin.id in enabled
                val activeOn = statuses.values.filter { it.state == LinkState.CONNECTED && plugin.id in it.activePlugins }
                Card(Modifier.fillMaxWidth()) {
                    ListItem(
                        colors = cardListItemColors(),
                        headlineContent = { Text(plugin.title) },
                        supportingContent = {
                            val extra = when {
                                !on -> null
                                activeOn.isNotEmpty() -> "Working with " + activeOn.joinToString { it.name }
                                statuses.values.any { it.state == LinkState.CONNECTED } ->
                                    "Your Mac's ClipSync doesn't support this yet. Update it to use this."
                                else -> null
                            }
                            Text(listOfNotNull(plugin.description, extra).joinToString("\n"))
                        },
                        trailingContent = {
                            Switch(checked = on, onCheckedChange = { toggle(plugin, it) })
                        },
                    )
                    if (plugin.id == FilesPlugin.ID) {
                        val fast = app.registry.all.first { it.id == FastLanePlugin.ID }
                        val fastOn = fast.id in enabled
                        val hardware = resumeTick.let { FastLanePlugin.hardwareUnsupportedReason(context) }
                        val permitted = resumeTick.let { FastLanePlugin.hasPermission(context) }
                        val usable = on && hardware == null
                        val fastActive = statuses.values.filter {
                            it.state == LinkState.CONNECTED && fast.id in it.activePlugins
                        }
                        HorizontalDivider(Modifier.padding(horizontal = 16.dp))
                        ListItem(
                            colors = cardListItemColors(),
                            headlineContent = { Text(fast.title) },
                            supportingContent = {
                                val status = when {
                                    hardware != null -> hardware
                                    !on || !fastOn -> null
                                    !permitted -> "Needs the Nearby devices permission to open the hotspot."
                                    fastActive.isNotEmpty() -> "Ready with " + fastActive.joinToString { it.name }
                                    statuses.values.any { it.state == LinkState.CONNECTED } ->
                                        "Turn on Fast transfer in ClipSync on your Mac too."
                                    else -> null
                                }
                                Column {
                                    Text(listOfNotNull(fast.description, status).joinToString("\n"))
                                    if (usable && fastOn && !permitted) {
                                        TextButton(onClick = { toggle(fast, true, force = true) }) { Text("Allow") }
                                    }
                                }
                            },
                            trailingContent = {
                                Switch(
                                    checked = fastOn && hardware == null,
                                    enabled = usable,
                                    onCheckedChange = { toggle(fast, it) },
                                )
                            },
                        )
                    }
                }
            }
        }
    }
}

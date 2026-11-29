package dev.clipsync.ui

import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.consumeWindowInsets
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.os.PowerManager
import android.provider.Settings
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Favorite
import androidx.compose.material.icons.filled.Home
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.style.TextAlign
import dev.clipsync.R
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.foundation.clickable
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.core.net.toUri
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.clipsync.BuildConfig
import dev.clipsync.Links
import dev.clipsync.app
import dev.clipsync.core.FileAcceptMode
import dev.clipsync.core.Notifications

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsScreen(modifier: Modifier) {
    val context = LocalContext.current
    val app = context.app
    val name by app.identity.name.collectAsStateWithLifecycle()
    val acceptMode by app.settings.fileAcceptMode.collectAsStateWithLifecycle()
    val startOnBoot by app.settings.startOnBoot.collectAsStateWithLifecycle()
    var draftName by remember(name) { mutableStateOf(name) }
    var batteryUnrestricted by remember { mutableStateOf(isIgnoringBatteryOptimizations(context)) }
    var notificationsAllowed by remember { mutableStateOf(Notifications.canPost(context)) }

    LifecycleEventEffect(Lifecycle.Event.ON_RESUME) {
        batteryUnrestricted = isIgnoringBatteryOptimizations(context)
        notificationsAllowed = Notifications.canPost(context)
    }

    Scaffold(modifier = modifier, topBar = { TopAppBar(title = { Text("Settings") }) }) { inner ->
        Column(
            // imePadding: shrink above the keyboard so the field being typed in scrolls into view.
            Modifier.padding(inner).consumeWindowInsets(inner).imePadding().fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Section("This device") {
                Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(16.dp)) {
                    OutlinedTextField(
                        value = draftName,
                        onValueChange = { draftName = it.take(64) },
                        label = { Text("Device name") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                    TextButton(
                        enabled = draftName.isNotBlank() && draftName != name,
                        onClick = {
                            app.identity.rename(draftName)
                            app.engine.renegotiate()
                        },
                    ) { Text("Save") }
                }
            }

            Section("Incoming files") {
                FileAcceptMode.entries.forEach { mode ->
                    ListItem(
                        colors = cardListItemColors(),
                        modifier = Modifier.selectable(selected = acceptMode == mode, onClick = { app.settings.setFileAcceptMode(mode) }),
                        headlineContent = { Text(if (mode == FileAcceptMode.AUTO) "Accept automatically" else "Ask every time") },
                        supportingContent = {
                            Text(if (mode == FileAcceptMode.AUTO) "Files from paired devices are saved to Downloads." else "Shows a notification to accept or decline.")
                        },
                        leadingContent = { RadioButton(selected = acceptMode == mode, onClick = null) },
                    )
                }
            }

            Section("Background") {
                ListItem(
                    colors = cardListItemColors(),
                    headlineContent = { Text("Start on boot") },
                    supportingContent = { Text("Reconnect to your devices after the phone restarts.") },
                    trailingContent = { Switch(checked = startOnBoot, onCheckedChange = app.settings::setStartOnBoot) },
                )
                ListItem(
                    colors = cardListItemColors(),
                    headlineContent = { Text("Battery usage") },
                    supportingContent = {
                        Text(
                            if (batteryUnrestricted) "Unrestricted. ClipSync can stay connected."
                            else "Optimized. Android may cut the connection while the phone is idle. " +
                                "Find ClipSync in the list and choose “Don't optimize” or “Unrestricted”.",
                        )
                    },
                )
                Row(Modifier.padding(horizontal = 16.dp, vertical = 4.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(onClick = { openBatterySettings(context) }) { Text("Battery settings") }
                    OutlinedButton(onClick = { openUrl(context, "https://dontkillmyapp.com/") }) { Text("Phone-specific tips") }
                }
                ListItem(
                    colors = cardListItemColors(),
                    headlineContent = { Text("Notifications") },
                    supportingContent = {
                        Text(if (notificationsAllowed) "Allowed." else "Off. You won't see transfer progress or incoming file requests.")
                    },
                    trailingContent = {
                        if (!notificationsAllowed) TextButton(onClick = { openNotificationSettings(context) }) { Text("Turn on") }
                    },
                )
            }

            Section("Privacy") {
                Text(
                    "ClipSync has no servers and no accounts. Clipboard text and files go directly from this phone to " +
                        "devices you paired, over your local network, encrypted with AES-256-GCM. Nothing is collected, " +
                        "analysed or sent anywhere else. Clipboard items that apps mark as sensitive, such as passwords, " +
                        "are never sent automatically.",
                    style = MaterialTheme.typography.bodyMedium,
                    modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 16.dp),
                )
                FilledTonalButton(
                    onClick = { openUrl(context, Links.PRIVACY) },
                    modifier = Modifier.padding(start = 16.dp, top = 12.dp, bottom = 12.dp),
                    contentPadding = ButtonDefaults.ButtonWithIconContentPadding,
                ) {
                    Icon(Icons.Filled.Lock, contentDescription = null, Modifier.size(ButtonDefaults.IconSize))
                    Spacer(Modifier.width(ButtonDefaults.IconSpacing))
                    Text("Privacy policy")
                }
            }

            AboutCard(
                onSupport = { openUrl(context, Links.SUPPORT) },
                onWebsite = { openUrl(context, Links.WEBSITE) },
            )

            Text(
                "Device ID ${app.identity.deviceId.take(8)}",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.fillMaxWidth(),
                textAlign = TextAlign.Center,
            )
        }
    }
}

@Composable
private fun AboutCard(onSupport: () -> Unit, onWebsite: () -> Unit) {
    Card(Modifier.fillMaxWidth()) {
        Column(
            Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 24.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            // Same tile as the launcher and Mac icon: blue→teal gradient, white glyph.
            Box(
                Modifier
                    .size(72.dp)
                    .clip(RoundedCornerShape(18.dp))
                    .background(Brush.linearGradient(listOf(Color(0xFF3B82F6), Color(0xFF0D9488)))),
            ) {
                Icon(
                    painterResource(R.drawable.ic_launcher_foreground), contentDescription = null,
                    tint = Color.White, modifier = Modifier.fillMaxSize().scale(1.5f),
                )
            }
            Spacer(Modifier.height(12.dp))
            Text("ClipSync", style = MaterialTheme.typography.titleLarge)
            Text(
                "Version ${BuildConfig.VERSION_NAME}",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(12.dp))
            Text(
                "Free and private. No ads, no accounts, no tracking. If ClipSync saves you time, " +
                    "you can support its development.",
                style = MaterialTheme.typography.bodyMedium,
                textAlign = TextAlign.Center,
            )
            Spacer(Modifier.height(16.dp))
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterHorizontally), modifier = Modifier.fillMaxWidth()) {
                if (Links.SHOW_SUPPORT) {
                    Button(
                        onClick = onSupport,
                        colors = ButtonDefaults.buttonColors(
                            containerColor = MaterialTheme.colorScheme.tertiary,
                            contentColor = MaterialTheme.colorScheme.onTertiary,
                        ),
                        contentPadding = ButtonDefaults.ButtonWithIconContentPadding,
                    ) {
                        Icon(Icons.Filled.Favorite, contentDescription = null, Modifier.size(ButtonDefaults.IconSize))
                        Spacer(Modifier.width(ButtonDefaults.IconSpacing))
                        Text("Support on Ko-fi")
                    }
                }
                OutlinedButton(onClick = onWebsite, contentPadding = ButtonDefaults.ButtonWithIconContentPadding) {
                    Icon(Icons.Filled.Home, contentDescription = null, Modifier.size(ButtonDefaults.IconSize))
                    Spacer(Modifier.width(ButtonDefaults.IconSpacing))
                    Text("Website")
                }
            }
        }
    }
}

@Composable
private fun Section(title: String, content: @Composable () -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(title, style = MaterialTheme.typography.titleSmall, color = MaterialTheme.colorScheme.primary)
        Card(Modifier.fillMaxWidth()) { Column(Modifier.padding(vertical = 4.dp)) { content() } }
    }
}

private fun isIgnoringBatteryOptimizations(context: Context): Boolean =
    context.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(context.packageName)

/** Opens the system list (no special permission needed; Play-policy safe), falling back to app details. */
private fun openBatterySettings(context: Context) {
    val intents = listOf(
        Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS),
        Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, "package:${context.packageName}".toUri()),
    )
    for (i in intents) {
        try {
            context.startActivity(i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            return
        } catch (_: ActivityNotFoundException) {
        }
    }
}

private fun openNotificationSettings(context: Context) {
    context.startActivity(
        Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
            .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
    )
}

private fun openUrl(context: Context, url: String) {
    runCatching { context.startActivity(Intent(Intent.ACTION_VIEW, url.toUri()).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
}

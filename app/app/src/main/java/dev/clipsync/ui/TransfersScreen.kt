package dev.clipsync.ui

import android.content.Intent
import android.widget.Toast
import androidx.compose.foundation.background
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
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.clipsync.app
import dev.clipsync.plugins.files.FilesPlugin
import dev.clipsync.plugins.files.FilesPlugin.Companion.formatRate
import dev.clipsync.plugins.files.FilesPlugin.Companion.formatSize
import dev.clipsync.plugins.files.Transfers
import java.util.UUID

/** Live progress of current and recent file transfers. Opened from any transfer notification. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TransfersScreen(highlight: UUID?, onClose: () -> Unit) {
    val list by Transfers.list.collectAsStateWithLifecycle()
    val listState = rememberLazyListState()
    LaunchedEffect(highlight, list.size) {
        val i = list.indexOfFirst { it.id == highlight }
        if (i >= 0) listState.animateScrollToItem(i)
    }
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Transfers") },
                navigationIcon = {
                    IconButton(onClick = onClose) { Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back") }
                },
                actions = {
                    if (list.any { !it.active }) TextButton(onClick = Transfers::clearFinished) { Text("Clear") }
                },
            )
        },
    ) { inner ->
        if (list.isEmpty()) {
            Box(Modifier.padding(inner).fillMaxSize().padding(32.dp), contentAlignment = Alignment.Center) {
                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                    Text("No transfers yet", style = MaterialTheme.typography.titleMedium)
                    Spacer(Modifier.size(4.dp))
                    Text(
                        "Share a file to ClipSync, or send one from your Mac. Its progress shows up here.",
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
            return@Scaffold
        }
        LazyColumn(
            state = listState,
            modifier = Modifier.padding(inner).fillMaxSize(),
            contentPadding = PaddingValues(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            items(list, key = { it.id }) { t -> TransferCard(t, highlighted = t.id == highlight) }
        }
    }
}

@Composable
private fun TransferCard(t: Transfers.Info, highlighted: Boolean) {
    val context = LocalContext.current
    val colors = MaterialTheme.colorScheme
    val (icon: ImageVector, tint) = when (t.state) {
        Transfers.State.DONE -> Icons.Filled.Check to colors.primary
        Transfers.State.FAILED -> Icons.Filled.Warning to colors.error
        Transfers.State.CANCELLED -> Icons.Filled.Close to colors.outline
        else -> (if (t.outgoing) Icons.Filled.KeyboardArrowUp else Icons.Filled.KeyboardArrowDown) to colors.primary
    }
    Card(
        Modifier.fillMaxWidth(),
        colors = if (highlighted) CardDefaults.cardColors(containerColor = colors.secondaryContainer) else CardDefaults.cardColors(),
    ) {
        Column(Modifier.padding(16.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Box(
                    Modifier.size(40.dp).clip(CircleShape).background(colors.surface),
                    contentAlignment = Alignment.Center,
                ) { Icon(icon, contentDescription = null, tint = tint) }
                Spacer(Modifier.width(12.dp))
                Column(Modifier.weight(1f)) {
                    Text(t.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                    Text(
                        (if (t.outgoing) "To " else "From ") + t.peerName + " · " + formatSize(t.total),
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.onSurfaceVariant,
                    )
                }
            }
            Spacer(Modifier.size(12.dp))
            when (t.state) {
                Transfers.State.WAITING -> {
                    LinearProgressIndicator(Modifier.fillMaxWidth())
                    Spacer(Modifier.size(8.dp))
                    Text(t.detail ?: "Starting…", style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
                }
                Transfers.State.RUNNING -> {
                    LinearProgressIndicator(progress = { t.fraction }, modifier = Modifier.fillMaxWidth())
                    Spacer(Modifier.size(8.dp))
                    Text(
                        listOfNotNull(
                            "${t.percent}%",
                            "${formatSize(t.done)} of ${formatSize(t.total)}",
                            formatRate(t.bytesPerSecond),
                            t.secondsLeft?.let(::timeLeft),
                        ).joinToString(" · "),
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
                Transfers.State.DONE -> Text(
                    "Done · average ${formatRate(t.bytesPerSecond)}" + if (!t.outgoing) " · Saved to Downloads" else "",
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.primary,
                )
                Transfers.State.FAILED -> Text(t.detail ?: "Didn't finish.", style = MaterialTheme.typography.bodySmall, color = colors.error)
                Transfers.State.CANCELLED -> Text("Cancelled", style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
            }
            if (t.active) {
                OutlinedButton(
                    onClick = { context.app.registry.get<FilesPlugin>().cancelTransfer(t.id) },
                    modifier = Modifier.padding(top = 8.dp),
                ) { Text("Cancel") }
            } else if (t.state == Transfers.State.DONE && t.fileUri != null) {
                FilledTonalButton(
                    onClick = {
                        runCatching {
                            context.startActivity(
                                Intent(Intent.ACTION_VIEW).setDataAndType(t.fileUri, t.mime ?: "*/*")
                                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION),
                            )
                        }.onFailure { Toast.makeText(context, "No app can open this file", Toast.LENGTH_SHORT).show() }
                    },
                    modifier = Modifier.padding(top = 8.dp),
                ) { Text("Open") }
            }
        }
    }
}

private fun timeLeft(seconds: Long): String = when {
    seconds < 60 -> "${seconds.coerceAtLeast(1)} s left"
    seconds < 3600 -> "about ${(seconds + 30) / 60} min left"
    else -> "about ${seconds / 3600} h ${(seconds % 3600) / 60} min left"
}

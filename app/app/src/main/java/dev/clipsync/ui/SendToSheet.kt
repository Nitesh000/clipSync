package dev.clipsync.ui

import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.clipsync.R
import dev.clipsync.app
import dev.clipsync.core.LinkState
import dev.clipsync.core.SyncState
import dev.clipsync.plugins.files.Batch
import dev.clipsync.plugins.files.FilesPlugin
import dev.clipsync.plugins.files.FilesPlugin.Companion.formatSize
import dev.clipsync.plugins.files.FolderWalker
import dev.clipsync.plugins.files.TooManyFilesException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** What the user is about to send. */
sealed class SendRequest {
    data class Files(val uris: List<Uri>) : SendRequest()
    data class Folder(val tree: Uri) : SendRequest()
}

private data class Summary(val title: String, val subtitle: String)

/**
 * "Send to": the paired Macs, with what's being sent on top. Connected Macs are tappable; others are
 * greyed out ("Not connected") and light up live when they connect. Shown even with one Mac, so
 * sending always looks the same.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SendToSheet(request: SendRequest, onPick: (peerId: String) -> Unit, onDismiss: () -> Unit) {
    val context = LocalContext.current
    val app = context.app
    val paired by app.peers.peers.collectAsStateWithLifecycle()
    val statuses by SyncState.peers.collectAsStateWithLifecycle()
    val sheet = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var summary by remember { mutableStateOf<Summary?>(null) }

    LaunchedEffect(request) {
        summary = withContext(Dispatchers.IO) { summarize(context, request) }
    }

    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = sheet) {
        Column(Modifier.fillMaxWidth().navigationBarsPadding().padding(bottom = 16.dp)) {
            Text("Send to", style = MaterialTheme.typography.titleLarge, modifier = Modifier.padding(horizontal = 24.dp))
            Spacer(Modifier.size(16.dp))

            // What's being sent.
            Row(Modifier.padding(horizontal = 24.dp), verticalAlignment = Alignment.CenterVertically) {
                Box(
                    Modifier.size(48.dp).clip(RoundedCornerShape(12.dp)).background(MaterialTheme.colorScheme.secondaryContainer),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        painterResource(if (request is SendRequest.Folder) R.drawable.ic_folder else R.drawable.ic_file),
                        contentDescription = null,
                        tint = MaterialTheme.colorScheme.onSecondaryContainer,
                    )
                }
                Spacer(Modifier.width(16.dp))
                Column(Modifier.weight(1f)) {
                    Text(summary?.title ?: "…", style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                    Text(
                        summary?.subtitle ?: if (request is SendRequest.Folder) "Counting files…" else " ",
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 2,
                    )
                }
            }

            HorizontalDivider(Modifier.padding(top = 20.dp, bottom = 8.dp))

            paired.forEach { peer ->
                val status = statuses[peer.id]
                val ready = status?.state == LinkState.CONNECTED && FilesPlugin.ID in status.activePlugins
                val label = when {
                    ready -> "Connected"
                    status?.state == LinkState.CONNECTED -> "File sharing is off on this Mac"
                    status?.state == LinkState.CONNECTING || status?.state == LinkState.SEARCHING -> "Connecting…"
                    else -> "Not connected"
                }
                Row(
                    Modifier
                        .fillMaxWidth()
                        .clickable(enabled = ready) { onPick(peer.id) }
                        .padding(horizontal = 24.dp, vertical = 12.dp)
                        .alpha(if (ready) 1f else 0.45f),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Box(
                        Modifier.size(44.dp).clip(CircleShape).background(
                            if (ready) MaterialTheme.colorScheme.primaryContainer else MaterialTheme.colorScheme.surfaceVariant,
                        ),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            painterResource(R.drawable.ic_laptop),
                            contentDescription = null,
                            tint = if (ready) MaterialTheme.colorScheme.onPrimaryContainer else MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    Spacer(Modifier.width(16.dp))
                    Column(Modifier.weight(1f)) {
                        Text(peer.name, style = MaterialTheme.typography.titleMedium)
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Surface(
                                Modifier.size(8.dp).clip(CircleShape),
                                color = if (ready) Color(0xFF2E7D32) else MaterialTheme.colorScheme.outline,
                            ) {}
                            Spacer(Modifier.width(6.dp))
                            Text(label, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                    }
                }
            }

            if (paired.none { statuses[it.id]?.state == LinkState.CONNECTED }) {
                Text(
                    "Make sure your Mac is awake, ClipSync is running on it, and both are on the same Wi-Fi.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(horizontal = 24.dp, vertical = 8.dp),
                )
            }
        }
    }
}

private fun summarize(context: Context, request: SendRequest): Summary = when (request) {
    is SendRequest.Folder -> try {
        val contents = FolderWalker.walk(context, request.tree)
        val n = contents.files.size
        Summary(
            contents.name,
            if (n == 0) "No files in this folder" else context.resources.getQuantityString(R.plurals.files_count, n, n) + " · " + formatSize(contents.bytes),
        )
    } catch (_: TooManyFilesException) {
        Summary("Folder", "More than ${Batch.MAX_FILES} files. That's too many to send at once.")
    } catch (_: Exception) {
        Summary("Folder", "ClipSync can't read this folder.")
    }
    is SendRequest.Files -> {
        val infos = request.uris.map { uri -> nameAndSize(context, uri) }
        val total = infos.sumOf { it.second.coerceAtLeast(0) }
        if (infos.size == 1) {
            Summary(infos[0].first, if (infos[0].second >= 0) formatSize(infos[0].second) else "")
        } else {
            val names = infos.take(2).joinToString(", ") { it.first } + if (infos.size > 2) " and ${infos.size - 2} more" else ""
            Summary(context.resources.getQuantityString(R.plurals.files_count, infos.size, infos.size) + " · " + formatSize(total), names)
        }
    }
}

private fun nameAndSize(context: Context, uri: Uri): Pair<String, Long> = runCatching {
    context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
        if (!c.moveToFirst()) return@use null
        val name = c.getColumnIndex(OpenableColumns.DISPLAY_NAME).takeIf { it >= 0 }?.let { c.getString(it) }
        val size = c.getColumnIndex(OpenableColumns.SIZE).takeIf { it >= 0 && !c.isNull(it) }?.let { c.getLong(it) } ?: -1L
        (name ?: uri.lastPathSegment ?: "file") to size
    }
}.getOrNull() ?: ((uri.lastPathSegment ?: "file") to -1L)

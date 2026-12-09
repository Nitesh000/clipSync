package dev.clipsync.plugins.files

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.net.toUri
import dev.clipsync.R
import dev.clipsync.app
import dev.clipsync.core.FileAcceptMode
import dev.clipsync.core.PeerGoneException
import dev.clipsync.core.Notifications
import dev.clipsync.core.toHex
import dev.clipsync.plugin.Peer
import dev.clipsync.plugin.Plugin
import dev.clipsync.plugin.PluginHost
import dev.clipsync.plugins.fastlane.FastLanePlugin
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.onFailure
import kotlinx.coroutines.channels.trySendBlocking
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject
import java.io.File
import java.io.FileInputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.channels.FileChannel
import java.security.MessageDigest
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

/**
 * `files` v1, with folders and batches. One active stream per direction per connection; outgoing
 * jobs (a file, several files, or a folder) are queued per peer and their files go one at a time.
 * Built to be network-bound: reading, hashing and encryption are far faster than Wi-Fi, ~4 MB
 * stays in flight, and disk writes run off the socket thread.
 */
class FilesPlugin : Plugin {
    override val id = ID
    override val version = 1
    override val title = "Files"
    override val description = "Send files and folders to your Mac. Files from your Mac are saved to Downloads."
    override val components: List<Class<*>> = listOf(ShareActivity::class.java)

    private var host: PluginHost? = null
    private var scope: CoroutineScope? = null
    private var locks: TransferLocks? = null
    private var resume: ResumeStore? = null

    // ======================= outgoing state =======================

    /**
     * One file to send. Shared files are opened eagerly (the URI grant may lapse); files from a picked
     * folder are opened just before they're offered, so a big folder doesn't hold thousands of descriptors.
     */
    private class Outgoing(
        val name: String,
        val size: Long,
        val mime: String,
        val path: String? = null,
        private var pfd: ParcelFileDescriptor? = null,
        private val uri: Uri? = null,
        private val spoolFile: File? = null,
        /** Same key = same bytes, so the receiver can continue a partial copy. Null = not resumable. */
        val resumeKey: String? = null,
    ) {
        val lazy get() = uri != null

        fun withPath(path: String) = Outgoing(name, size, mime, path, pfd, uri, spoolFile, resumeKey)

        fun open(context: Context): ParcelFileDescriptor = pfd
            ?: (context.contentResolver.openFileDescriptor(uri ?: throw IOException("no source"), "r") ?: throw IOException("can't open"))
                .also { pfd = it }

        fun close() {
            runCatching { pfd?.close() }
            pfd = null
            spoolFile?.delete()
        }
    }

    /** What the user sent in one go. [batch] is set for a folder or several files. */
    private class OutJob(val t: OutTransfer, val items: List<Outgoing>, val batch: Batch?, val treeUri: Uri? = null) {
        val bytes get() = batch?.bytes ?: items.sumOf { it.size }
    }

    private sealed class Reply {
        /** [offset]: bytes the receiver already has (resume), 0 to start from the beginning. */
        data class Accepted(val offset: Long) : Reply()
        data class Rejected(val reason: String) : Reply()
        data object Cancelled : Reply()
        data object Disconnected : Reply()
    }

    private sealed class FileResult {
        data class Sent(val elapsedMs: Long) : FileResult()
        data class Failed(val reason: String, val stopsBatch: Boolean) : FileResult()
        data object Cancelled : FileResult()
    }

    /** One job to one peer, as the user sees it (one row, one notification). Survives link drops. */
    private class OutTransfer(val id: UUID, @Volatile var peerId: String, val notificationId: Int) {
        @Volatile var streamId: UUID? = null
        /** Stop now: set by the user here, or by the receiver's cancel ([remoteReason] then set). */
        @Volatile var cancelled = false
        @Volatile var remoteReason: String? = null
        @Volatile var label = ""
        @Volatile var total = 0L
        /** 0 for a single file. */
        @Volatile var files = 0
        @Volatile var filesDone = 0
        @Volatile var bytesBefore = 0L
        @Volatile var accepted = false
        val userCancelled get() = cancelled && remoteReason == null
    }

    private class PeerGone : Exception()

    private class OutQueue(val channel: Channel<OutJob>, val job: Job)

    private val outQueues = ConcurrentHashMap<String, OutQueue>()
    private val replies = ConcurrentHashMap<UUID, CompletableDeferred<Reply>>()
    /** Streams we finished recently: the receiver may still cancel them (e.g. "checksum mismatch"). */
    private val recentlyDone = ConcurrentHashMap<UUID, String>()
    /** Outgoing jobs by transfer id (the id the notification's Cancel action and the Transfers row carry). */
    private val outTransfers = ConcurrentHashMap<UUID, OutTransfer>()

    // ======================= incoming state =======================

    private enum class Decision { PENDING, ACCEPTED, DECLINED, CANCELLED }

    /** A batch being received from one peer. Kept until [Batch.FORGET_MS] after its last offer. */
    private class InBatch(val peer: Peer, val batch: Batch, val notificationId: Int) {
        val key get() = key(peer.id, batch.id)
        /** The batch's resume key: a re-send of the same selection continues its note. */
        val noteKey get() = batch.key
        @Volatile var decision = Decision.PENDING
        /** The user cancelled it here (vs the sender stopping it). */
        @Volatile var cancelledHere = false
        @Volatile var stopReason: String? = null
        /** Offered top-level folder → the unique folder it's saved under ("Photos" → "Photos (1)"). */
        val folders = ConcurrentHashMap<String, String>()
        /** File key (path or name) → saved OK. Connection drops aren't recorded: the sender retries those. */
        val results = ConcurrentHashMap<String, Boolean>()
        @Volatile var bytesDone = 0L
        @Volatile var started = false
        @Volatile var finished = false
        var forget: Job? = null

        /** Where to point "open": the batch folder if there's exactly one, else Downloads. */
        val savedTo: String
            get() = folders.values.singleOrNull()?.let { DownloadsWriter.relativePath(listOf(it)) }
                ?: DownloadsWriter.relativePath(emptyList())

        companion object {
            fun key(peerId: String, id: UUID) = "$peerId:$id"
        }
    }

    private class Incoming(
        val peer: Peer,
        val streamId: UUID,
        val name: String,
        val size: Long,
        val mime: String,
        /** Null when the file was already received in an earlier try ([verifySha] is then set). */
        val writer: DownloadsWriter?,
        val notificationId: Int,
        val batch: InBatch?,
        val fileKey: String,
        val resumeKey: String?,
        /** Running checksum; already fed with a resumed partial's bytes. */
        val digest: MessageDigest,
        /** Already-received file: no data comes, only a done whose sha256 must match this. */
        val verifySha: String? = null,
        val path: String? = null,
    ) {
        /** Decouples disk writes from the socket thread; full queue = TCP backpressure. */
        val disk = Channel<ByteArray>(capacity = 64)
        var writerJob: Job? = null
        @Volatile var writeError: Throwable? = null
        var nextSeq = 0
        var received = 0L
        var startedAt = 0L
        var lastProgressAt = 0L
    }

    private data class PendingOffer(
        val peer: Peer,
        val streamId: UUID,
        val name: String,
        val size: Long,
        val mime: String,
        val notificationId: Int,
        val batch: InBatch? = null,
        val path: String? = null,
        val resumeKey: String? = null,
    )

    private val incoming = ConcurrentHashMap<String, Incoming>()
    private val pendingOffers = ConcurrentHashMap<UUID, PendingOffer>()
    private val inBatches = ConcurrentHashMap<String, InBatch>()

    override fun onAttach(host: PluginHost) {
        this.host = host
        scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        locks = TransferLocks(host.context)
        val store = ResumeStore(File(host.context.filesDir, "resume.json"))
        resume = store
        scope?.launch { expireResume(host.context, store) }
    }

    /**
     * ClipSync stopping is like the app quitting: a resumable partial is kept, anything else is
     * deleted. Runs right here, since the plugin's scope is about to be cancelled.
     */
    private fun stopIncoming(inc: Incoming) {
        if (!incoming.remove(inc.peer.id, inc)) return
        inc.disk.close()
        inc.writerJob?.cancel()
        val key = inc.resumeKey
        if (key != null) {
            inc.writer?.keep() // whatever reached the disk is a valid start; resume re-reads it
            resume?.touchPartial(inc.peer.id, key)
        } else {
            inc.writer?.abort()
        }
        locks?.release()
        host?.context?.let { Notifications.cancel(it, inc.batch?.notificationId ?: inc.notificationId) }
        if (inc.batch == null) Transfers.settle(inc.streamId, cancelled = false)
    }

    /** Drops resume notes untouched for a day, deleting their partial files. */
    private fun expireResume(context: Context, store: ResumeStore) {
        store.expire().forEach { DownloadsWriter.delete(context, it.toUri()) }
    }

    override fun onDetach() {
        outQueues.keys.toList().forEach(::dropOutgoing)
        incoming.values.toList().forEach(::stopIncoming)
        inBatches.values.toList().forEach { finalizeBatch(it) }
        inBatches.clear()
        scope?.cancel()
        scope = null
        host = null
    }

    override fun onPeerDisconnected(peer: Peer) {
        // Keep the outgoing queue: the current file is re-offered once the peer reconnects.
        outTransfers.values.filter { it.peerId == peer.id }.forEach { t ->
            t.streamId?.let { replies[it]?.complete(Reply.Disconnected) }
        }
        incoming[peer.id]?.let { abortIncoming(it, notify = true, reason = "connection lost") }
        pendingOffers.values.filter { it.peer.id == peer.id }.forEach {
            pendingOffers.remove(it.streamId)
            host?.context?.let { c -> Notifications.cancel(c, it.notificationId) }
        }
    }

    override fun onMessage(peer: Peer, type: String, body: JSONObject) {
        val streamId = runCatching { UUID.fromString(body.getString("streamId")) }.getOrNull() ?: return
        when (type) {
            "offer" -> onOffer(peer, streamId, body)
            "accept" -> replies[streamId]?.complete(Reply.Accepted(body.optLong("offset", 0).coerceAtLeast(0)))
            "reject" -> replies[streamId]?.complete(Reply.Rejected(body.optString("reason").ifBlank { "declined" }))
            "done" -> onDone(peer, streamId, body.optString("sha256"))
            "cancel" -> onRemoteCancel(peer, streamId, body.optString("reason"))
        }
    }

    /** Anything moving with [peerId] right now (queued/active sends or an incoming file)? */
    fun isBusy(peerId: String): Boolean =
        outTransfers.values.any { it.peerId == peerId } ||
            outQueues[peerId]?.channel?.isEmptyCompat() == false ||
            incoming.containsKey(peerId) ||
            pendingOffers.values.any { it.peer.id == peerId }

    @OptIn(ExperimentalCoroutinesApi::class)
    private fun Channel<OutJob>.isEmptyCompat() = isEmpty

    // ======================= sending =======================

    /**
     * Sends shared or picked files to [peerId] (or the first connected Mac). Opens every URI right
     * away, while our grant is fresh. More than one file becomes one batch.
     */
    fun sendUris(uris: List<Uri>, peerId: String? = null) {
        val h = host ?: return
        val s = scope ?: return
        if (uris.isEmpty()) return
        val context = h.context
        val t = newOutTransfer(context, peerId, label = context.resources.getQuantityString(R.plurals.files_count, uris.size, uris.size))
        s.launch {
            val sources = uris.mapNotNull { uri ->
                runCatching { open(context, uri) to uri }.onFailure { Log.w(TAG, "can't open shared file", it) }.getOrNull()
            }
            if (sources.isEmpty()) {
                abandon(context, t, context.getString(R.string.files_send_failed), context.getString(R.string.files_cant_read))
                return@launch
            }
            // A file manager sharing a folder sends its files loose; put the tree back where the URIs show it.
            val tree = BatchPaths.sharedTree(sources.map { (_, uri) -> SharedFolders.of(context, uri) })
            val opened = if (tree == null) {
                sources.map { it.first }
            } else {
                sources.mapIndexed { i, (item, _) -> item.withPath(tree.path(i, item.name)) }
            }
            val batch = if (opened.size > 1) {
                Batch(
                    UUID.randomUUID(), tree?.root ?: BatchPaths.itemsLabel(opened.size), opened.size, opened.sumOf { it.size },
                    key = ResumeKeys.forBatch(opened.map { it.resumeKey }),
                )
            } else {
                null
            }
            enqueue(context, OutJob(t, opened, batch), peerId)
        }
    }

    /** Sends a folder picked with ACTION_OPEN_DOCUMENT_TREE (we hold a persisted read grant, released afterwards). */
    fun sendFolder(treeUri: Uri, peerId: String? = null) {
        val h = host ?: return
        val s = scope ?: return
        val context = h.context
        val t = newOutTransfer(context, peerId, label = context.getString(R.string.files_preparing_folder))
        s.launch {
            val contents = try {
                FolderWalker.walk(context, treeUri)
            } catch (_: TooManyFilesException) {
                releaseTree(context, treeUri)
                abandon(context, t, context.getString(R.string.files_send_failed), context.getString(R.string.files_folder_too_many, Batch.MAX_FILES))
                return@launch
            } catch (e: Exception) {
                Log.w(TAG, "can't read folder", e)
                releaseTree(context, treeUri)
                abandon(context, t, context.getString(R.string.files_send_failed), context.getString(R.string.files_cant_read_folder))
                return@launch
            }
            if (contents.files.isEmpty()) {
                releaseTree(context, treeUri)
                abandon(context, t, context.getString(R.string.files_send_failed), context.getString(R.string.files_folder_empty, contents.name))
                return@launch
            }
            val items = contents.files.map {
                Outgoing(it.name, it.size, it.mime, path = it.path, uri = it.uri, resumeKey = ResumeKeys.forFile(it.uri.toString(), it.size, it.lastModified))
            }
            val batch = Batch(UUID.randomUUID(), contents.name, items.size, contents.bytes, key = ResumeKeys.forBatch(items.map { it.resumeKey }))
            enqueue(context, OutJob(t, items, batch, treeUri), peerId)
        }
    }

    /** Registers the transfer at once, so the Transfers screen shows it while files are opened/counted. */
    private fun newOutTransfer(context: Context, peerId: String?, label: String): OutTransfer {
        val t = OutTransfer(UUID.randomUUID(), peerId.orEmpty(), Notifications.newId())
        t.label = label
        outTransfers[t.id] = t
        val peerName = context.app.peers.peers.value.firstOrNull { it.id == peerId }?.name ?: "your Mac"
        Transfers.progress(t.id, label, peerName, outgoing = true, total = 0, done = 0, waiting = context.getString(R.string.files_preparing))
        return t
    }

    /** Ends a transfer that never got to the queue. */
    private fun abandon(context: Context, t: OutTransfer, title: String, text: String) {
        outTransfers.remove(t.id)
        if (t.userCancelled) {
            Transfers.settle(t.id, cancelled = true)
            return
        }
        failed(context, t.id, title, text)
    }

    private suspend fun enqueue(context: Context, job: OutJob, peerId: String?) {
        val t = job.t
        t.label = job.batch?.name ?: job.items.first().name
        t.total = job.bytes
        t.files = job.batch?.files ?: 0
        // The service may have only just started, or the link may be dozing: reconnect and wait.
        val peer = awaitTarget(context, peerId)
        if (peer == null || t.cancelled) {
            closeJob(context, job)
            if (peer == null) abandon(context, t, context.getString(R.string.files_send_failed), context.getString(R.string.not_connected))
            else abandon(context, t, "", "")
            return
        }
        t.peerId = peer.id
        Transfers.progress(t.id, t.label, peer.name, outgoing = true, total = 0, done = 0, waiting = context.getString(R.string.files_queued), files = t.files)
        queueFor(peer).channel.trySend(job).onFailure {
            closeJob(context, job)
            abandon(context, t, context.getString(R.string.files_send_failed), context.getString(R.string.not_connected))
        }
    }

    private suspend fun awaitTarget(context: Context, peerId: String?): Peer? {
        val engine = context.app.engine
        if (peerId.isNullOrEmpty()) return engine.awaitPeers(ID, timeoutMs = 20_000).firstOrNull()
        return withTimeoutOrNull(20_000) {
            var found: Peer? = null
            while (found == null) {
                found = engine.awaitPeers(ID, timeoutMs = 10_000).firstOrNull { it.id == peerId }
                if (found == null) delay(1_000)
            }
            found
        }
    }

    private fun closeJob(context: Context, job: OutJob) {
        job.items.forEach { it.close() }
        job.treeUri?.let { releaseTree(context, it) }
    }

    private fun releaseTree(context: Context, treeUri: Uri) {
        runCatching { context.contentResolver.releasePersistableUriPermission(treeUri, Intent.FLAG_GRANT_READ_URI_PERMISSION) }
    }

    private fun open(context: Context, uri: Uri): Outgoing {
        val resolver = context.contentResolver
        var name: String? = null
        var querySize = -1L
        resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                c.getColumnIndex(OpenableColumns.DISPLAY_NAME).takeIf { it >= 0 }?.let { name = c.getString(it) }
                c.getColumnIndex(OpenableColumns.SIZE).takeIf { it >= 0 && !c.isNull(it) }?.let { querySize = c.getLong(it) }
            }
        }
        val displayName = DownloadsWriter.sanitizeName(name ?: uri.lastPathSegment ?: "file")
        val mime = DownloadsWriter.guessMime(displayName, resolver.getType(uri))
        val pfd = resolver.openFileDescriptor(uri, "r") ?: throw IOException("can't open")
        val size = pfd.statSize.takeIf { it >= 0 } ?: querySize
        if (size >= 0 && pfd.fileDescriptor.valid() && isSeekable(pfd)) {
            return Outgoing(displayName, size, mime, pfd = pfd, resumeKey = ResumeKeys.forFile(uri.toString(), size, lastModified(context, uri)))
        }
        // Unknown size or a pipe: spool to cache so we can declare the size.
        val dir = File(context.cacheDir, "outgoing").apply { mkdirs() }
        val spool = File(dir, UUID.randomUUID().toString())
        ParcelFileDescriptor.AutoCloseInputStream(pfd).use { input -> spool.outputStream().use { input.copyTo(it, CHUNK) } }
        return Outgoing(displayName, spool.length(), mime, pfd = ParcelFileDescriptor.open(spool, ParcelFileDescriptor.MODE_READ_ONLY), spoolFile = spool)
    }

    /**
     * When a shared file last changed, if its provider says: documents (Files app, the in-app
     * pickers) in ms, MediaStore in seconds. File managers' own providers usually don't say.
     */
    private fun lastModified(context: Context, uri: Uri): Long? = runCatching {
        val column = when {
            DocumentsContract.isDocumentUri(context, uri) -> DocumentsContract.Document.COLUMN_LAST_MODIFIED
            uri.authority == MediaStore.AUTHORITY -> MediaStore.MediaColumns.DATE_MODIFIED
            else -> return null
        }
        context.contentResolver.query(uri, arrayOf(column), null, null, null)?.use { c ->
            if (c.moveToFirst() && !c.isNull(0)) c.getLong(0) else null
        }
    }.getOrNull()

    private fun isSeekable(pfd: ParcelFileDescriptor): Boolean =
        runCatching { FileInputStream(pfd.fileDescriptor).channel.position(0); true }.getOrDefault(false)

    private fun fastLane(): FastLanePlugin? = host?.context?.app?.registry?.attached(FastLanePlugin.ID) as? FastLanePlugin

    @OptIn(ExperimentalCoroutinesApi::class)
    @Synchronized
    private fun queueFor(peer: Peer): OutQueue {
        outQueues[peer.id]?.let { return it }
        val channel = Channel<OutJob>(Channel.UNLIMITED)
        val job = scope!!.launch {
            for (job in channel) {
                try {
                    runJob(peer, job)
                } catch (e: Exception) {
                    if (e is kotlinx.coroutines.CancellationException) throw e
                    Log.w(TAG, "send failed", e)
                } finally {
                    host?.context?.let { closeJob(it, job) }
                }
                // Queue drained: once nothing moves either way for a moment, hand the Mac back its Wi-Fi.
                val lane = fastLane()?.takeIf { it.isActive(peer.id) }
                if (lane != null && channel.isEmpty) {
                    var idleMs = 0L
                    while (idleMs < FAST_LANE_IDLE_MS && channel.isEmpty) {
                        delay(500)
                        idleMs = if (incoming.containsKey(peer.id)) 0 else idleMs + 500
                    }
                    if (channel.isEmpty && !incoming.containsKey(peer.id)) lane.finish(peer)
                }
            }
        }
        return OutQueue(channel, job).also { outQueues[peer.id] = it }
    }

    private fun dropOutgoing(peerId: String) {
        val q = outQueues.remove(peerId) ?: return
        q.channel.close()
        q.job.cancel()
        while (true) {
            val job = q.channel.tryReceive().getOrNull() ?: break
            host?.context?.let { closeJob(it, job) }
            Transfers.settle(job.t.id, cancelled = true)
        }
        outTransfers.values.filter { it.peerId == peerId }.forEach { t ->
            t.cancelled = true
            t.streamId?.let { replies[it]?.complete(Reply.Cancelled) }
        }
    }

    /**
     * Sends a job's files in order, then reports once. A batch stops early when the receiver
     * declines, cancels or doesn't answer, or the link stays down; other failures skip that file.
     */
    private suspend fun runJob(initialPeer: Peer, job: OutJob) {
        val h = host ?: return
        val context = h.context
        val t = job.t
        var peer = initialPeer
        try {
            if (t.cancelled) return
            // Big job (one big file, or a batch whose total is big): try the direct link first.
            // It falls back to the normal link on its own.
            if (job.bytes >= FastLanePlugin.THRESHOLD) fastLane()?.ensure(peer, job.bytes)
            var sent = 0
            var failedCount = 0
            var lastReason: String? = null
            var streamMs = 0L
            for (item in job.items) {
                if (t.cancelled) break
                val (result, p) = sendFile(h, peer, item, t, job.batch)
                peer = p
                if (item.lazy) item.close() // folder files: free each descriptor as we go
                t.filesDone++
                t.bytesBefore += item.size
                when (result) {
                    is FileResult.Sent -> {
                        sent++
                        streamMs += result.elapsedMs
                    }
                    is FileResult.Failed -> {
                        failedCount++
                        lastReason = result.reason
                        if (job.batch == null || result.stopsBatch) break
                    }
                    FileResult.Cancelled -> break
                }
            }
            report(context, peer, job, sent, lastReason ?: t.remoteReason, streamMs)
        } finally {
            Notifications.cancel(context, t.notificationId)
            outTransfers.remove(t.id)
            Transfers.settle(t.id, cancelled = t.userCancelled)
        }
    }

    private fun report(context: Context, peer: Peer, job: OutJob, sent: Int, reason: String?, streamMs: Long) {
        val t = job.t
        val batch = job.batch
        if (t.userCancelled) return // settled as cancelled; the user knows
        val why = explain(context, reason ?: "connection lost", peer.name)
        if (batch == null) {
            val item = job.items.first()
            if (sent == 1) {
                Transfers.finish(t.id, Transfers.State.DONE)
                Notifications.event(
                    context,
                    title = context.getString(R.string.files_sent, item.name),
                    text = context.getString(R.string.files_sent_detail, peer.name, formatSize(item.size), formatSpeed(item.size, streamMs)),
                    contentIntent = Transfers.openIntent(context, t.id),
                )
            } else {
                failed(context, t.id, context.getString(R.string.files_send_failed_named, item.name), why)
            }
            return
        }
        when (sent) {
            batch.files -> {
                Transfers.finish(t.id, Transfers.State.DONE, filesDone = sent)
                Notifications.event(
                    context,
                    title = context.getString(R.string.files_batch_sent, batch.name, peer.name),
                    text = context.resources.getQuantityString(R.plurals.files_count, sent, sent) +
                        " · " + formatSize(batch.bytes) + " · " + formatSpeed(batch.bytes, streamMs),
                    contentIntent = Transfers.openIntent(context, t.id),
                )
            }
            0 -> failed(context, t.id, context.getString(R.string.files_send_failed_named, batch.name), why)
            else -> {
                val title = context.getString(R.string.files_batch_sent_partial, sent, batch.files, peer.name)
                Transfers.finish(t.id, Transfers.State.FAILED, "$title. $why", filesDone = sent)
                Notifications.event(context, title, why, contentIntent = Transfers.openIntent(context, t.id))
            }
        }
    }

    /** Sends one file, re-offering it (fresh streamId) if the link drops, up to [MAX_ATTEMPTS]. */
    private suspend fun sendFile(h: PluginHost, initialPeer: Peer, item: Outgoing, t: OutTransfer, batch: Batch?): Pair<FileResult, Peer> {
        val context = h.context
        var peer = initialPeer
        for (attempt in 0 until MAX_ATTEMPTS) {
            if (attempt > 0) {
                progressOut(context, t, peer, sentInFile = 0, waiting = context.getString(R.string.files_reconnecting, peer.name))
                peer = awaitPeer(context, t) ?: break
            }
            try {
                return attemptOnce(h, peer, item, t, batch) to peer
            } catch (_: PeerGone) {
                Log.i(TAG, "link lost during transfer, will retry")
            }
            if (t.cancelled) return FileResult.Cancelled to peer
        }
        return (if (t.cancelled) FileResult.Cancelled else FileResult.Failed("connection lost", stopsBatch = true)) to peer
    }

    /** Waits for [t]'s peer to come back (nudging reconnects), or null on timeout/cancel. */
    private suspend fun awaitPeer(context: Context, t: OutTransfer): Peer? = withTimeoutOrNull(RECONNECT_WAIT_MS) {
        var found: Peer? = null
        while (found == null && !t.cancelled) {
            found = context.app.engine.awaitPeers(ID, timeoutMs = 10_000).firstOrNull { it.id == t.peerId }
            if (found == null) delay(1_000)
        }
        found
    }

    /** One offer → accept → stream → done cycle. Throws [PeerGone] if the link drops. */
    private suspend fun attemptOnce(h: PluginHost, peer: Peer, item: Outgoing, t: OutTransfer, batch: Batch?): FileResult {
        val context = h.context
        // Open before offering: a file that vanished from the folder is skipped without a stream.
        val pfd = try {
            item.open(context)
        } catch (e: Exception) {
            Log.w(TAG, "can't open file to send", e)
            return FileResult.Failed("can't read file", stopsBatch = false)
        }
        val streamId = UUID.randomUUID()
        val reply = CompletableDeferred<Reply>()
        replies[streamId] = reply
        t.streamId = streamId
        try {
            val offer = JSONObject()
                .put("streamId", streamId.toString())
                .put("name", item.name)
                .put("size", item.size)
                .put("mime", item.mime)
            item.path?.let { offer.put("path", it) }
            batch?.let { offer.put("batch", it.toJson()) }
            item.resumeKey?.let { offer.put("resumeKey", it) }
            if (!h.send(peer, "offer", offer)) throw PeerGone()
            if (!t.accepted) progressOut(context, t, peer, sentInFile = 0, waiting = context.getString(R.string.files_waiting, peer.name))

            // Only an offer with a resumeKey may be answered with an offset.
            val offset = when (val r = withTimeoutOrNull(OFFER_TIMEOUT_MS) { reply.await() } ?: Reply.Rejected("no response")) {
                is Reply.Rejected -> return FileResult.Failed(r.reason, stopsBatch = stopsBatch(r.reason))
                Reply.Cancelled -> return FileResult.Cancelled
                Reply.Disconnected -> throw PeerGone()
                is Reply.Accepted -> if (item.resumeKey != null) r.offset else 0L
            }
            t.accepted = true
            if (offset > item.size) {
                h.send(peer, "cancel", JSONObject().put("streamId", streamId.toString()).put("reason", "invalid offset"))
                return FileResult.Failed("invalid offset", stopsBatch = false)
            }
            if (offset > 0) {
                Log.i(TAG, "resuming at $offset of ${item.size} bytes")
                Transfers.discount(t.id, offset)
            }

            locks?.acquire()
            try {
                val (sha, elapsed) = stream(h, peer, streamId, t, item, pfd, offset)
                if (!h.send(peer, "done", JSONObject().put("streamId", streamId.toString()).put("sha256", sha))) throw PeerGone()
                recentlyDone[streamId] = item.name
                scope?.launch { delay(60_000); recentlyDone.remove(streamId) }
                return FileResult.Sent(elapsed)
            } finally {
                locks?.release()
            }
        } catch (_: TransferCancelled) {
            return FileResult.Cancelled
        } catch (_: PeerGoneException) {
            throw PeerGone()
        } catch (e: IOException) {
            Log.w(TAG, "send failed", e)
            if (h.peers().none { it.id == peer.id }) throw PeerGone()
            // Tell the receiver this one file is off, so it isn't left waiting for chunks.
            h.send(peer, "cancel", JSONObject().put("streamId", streamId.toString()).put("reason", "read failed"))
            return FileResult.Failed(e.message.orEmpty(), stopsBatch = false)
        } finally {
            replies.remove(streamId)
        }
    }

    /** Reject reasons that stop the rest of a batch (agreed with the Mac). */
    private fun stopsBatch(reason: String): Boolean {
        val r = reason.lowercase()
        return r == "declined" || r.startsWith("cancel") || r == "timed out" || r == "no response"
    }

    private class TransferCancelled : Exception()

    private class Block(val buf: ByteArray, val len: Int)

    /**
     * Streams the file as 64 KB chunks. Pipelined: a reader coroutine pulls 1 MB blocks
     * (large reads matter for FUSE-backed media) and hashes them, while this coroutine
     * encrypts and enqueues; OkHttp's writer thread does the socket writes.
     * Resuming at [startAt]: bytes before it are only hashed (done.sha256 covers the whole file).
     * Returns (sha256 hex, elapsed ms).
     */
    private suspend fun stream(
        h: PluginHost, peer: Peer, streamId: UUID, t: OutTransfer, item: Outgoing, pfd: ParcelFileDescriptor, startAt: Long = 0,
    ): Pair<String, Long> =
        coroutineScope {
            val context = h.context
            val digest = MessageDigest.getInstance("SHA-256")
            val free = Channel<ByteArray>(BLOCKS_IN_FLIGHT).apply { repeat(BLOCKS_IN_FLIGHT) { trySend(ByteArray(BLOCK)) } }
            val full = Channel<Block>(BLOCKS_IN_FLIGHT)
            val start = SystemClock.elapsedRealtime()

            // Show where it picks up at once, before the local re-hash of what the receiver has.
            if (startAt > 0) progressOut(context, t, peer, sentInFile = startAt)
            launch(Dispatchers.IO) {
                val file = FileInputStream(pfd.fileDescriptor).channel
                var pos = 0L
                try {
                    if (startAt > 0) {
                        val buf = ByteArray(BLOCK)
                        while (pos < startAt) {
                            val n = readAt(file, buf, pos, minOf(BLOCK.toLong(), startAt - pos).toInt())
                            if (n <= 0) throw IOException("file changed while sending")
                            digest.update(buf, 0, n)
                            pos += n
                        }
                    }
                    while (true) {
                        val buf = free.receive()
                        val n = readAt(file, buf, pos)
                        if (n <= 0) break
                        digest.update(buf, 0, n)
                        full.send(Block(buf, n))
                        pos += n
                        if (n < buf.size) break
                    }
                } finally {
                    full.close()
                }
            }

            var seq = 0
            var sent = 0L
            var lastUi = 0L
            for (block in full) {
                var off = 0
                while (off < block.len) {
                    val len = minOf(CHUNK, block.len - off)
                    h.sendChunk(peer, streamId, seq++, block.buf, off, len) // copies before returning
                    off += len
                    sent += len
                    if (t.cancelled) throw TransferCancelled()
                }
                free.trySend(block.buf)
                val now = SystemClock.elapsedRealtime()
                if (now - lastUi > PROGRESS_INTERVAL_MS) {
                    lastUi = now
                    progressOut(context, t, peer, sentInFile = startAt + sent)
                }
            }
            if (startAt + sent != item.size) throw IOException("file changed while sending")
            digest.digest().toHex() to (SystemClock.elapsedRealtime() - start)
        }

    /** Fills [buf] (its first [len] bytes) from [position] with positional reads; returns bytes read (short only at EOF). */
    private fun readAt(file: FileChannel, buf: ByteArray, position: Long, len: Int = buf.size): Int {
        val bb = ByteBuffer.wrap(buf, 0, len)
        while (bb.hasRemaining()) {
            val r = file.read(bb, position + bb.position())
            if (r < 0) break
        }
        return bb.position()
    }

    private fun progressOut(context: Context, t: OutTransfer, peer: Peer, sentInFile: Long, waiting: String? = null) {
        progress(
            context, t.notificationId, t.id, waiting ?: context.getString(R.string.files_sending_to, peer.name),
            t.label, t.total, t.bytesBefore + sentInFile, outgoing = true, peerName = peer.name,
            waiting = waiting != null || t.total <= 0, files = t.files, filesDone = t.filesDone,
        )
    }

    // ======================= receiving =======================

    private fun onOffer(peer: Peer, streamId: UUID, body: JSONObject) {
        val h = host ?: return
        val size = body.optLong("size", -1)
        if (size < 0) return reject(peer, streamId, "invalid size")
        if (incoming.containsKey(peer.id) || pendingOffers.values.any { it.peer.id == peer.id }) {
            return reject(peer, streamId, "busy")
        }
        val name = DownloadsWriter.sanitizeName(body.optString("name"))
        val mime = DownloadsWriter.guessMime(name, body.optString("mime"))
        val askMode = h.context.app.settings.fileAcceptMode.value == FileAcceptMode.ASK
        val batch = Batch.parse(body.optJSONObject("batch"))
        val resumeKey = ResumeKeys.valid(body.optString("resumeKey").takeIf { body.has("resumeKey") })
        if (resumeKey != null) resume?.let { store -> scope?.launch { expireResume(h.context, store) } }
        if (batch == null) {
            if (askMode) ask(PendingOffer(peer, streamId, name, size, mime, Notifications.newId(), resumeKey = resumeKey))
            else scope?.launch { accept(peer, streamId, name, size, mime, resumeKey = resumeKey) }
            return
        }
        val path = body.optString("path").takeIf { body.has("path") && it.isNotBlank() }
        val b = inBatches.getOrPut(InBatch.key(peer.id, batch.id)) { newInBatch(peer, batch) }
        touch(b)
        when (b.decision) {
            Decision.DECLINED -> reject(peer, streamId, "declined")
            Decision.CANCELLED -> reject(peer, streamId, "cancelled")
            Decision.ACCEPTED -> scope?.launch { accept(peer, streamId, name, size, mime, b.notificationId, b, path, resumeKey) }
            Decision.PENDING ->
                if (askMode) {
                    ask(PendingOffer(peer, streamId, name, size, mime, b.notificationId, b, path, resumeKey))
                } else {
                    b.decision = Decision.ACCEPTED
                    scope?.launch { accept(peer, streamId, name, size, mime, b.notificationId, b, path, resumeKey) }
                }
        }
    }

    /** A batch seen for the first time. A re-send of an unfinished one goes back into its folders. */
    private fun newInBatch(peer: Peer, batch: Batch): InBatch {
        val b = InBatch(peer, batch, Notifications.newId())
        val key = batch.key ?: return b
        val note = resume?.batch(peer.id, key) ?: return b
        resume?.touchBatch(peer.id, key)
        note.folders.forEach { (offered, savedAs) ->
            if (DownloadsWriter.existsInDownloads(savedAs)) b.folders[offered] = savedAs
        }
        return b
    }

    /** Restarts the batch's "forget" timer; when it fires, anything unfinished is reported. */
    private fun touch(b: InBatch) {
        b.forget?.cancel()
        b.forget = scope?.launch {
            delay(Batch.FORGET_MS)
            if (incoming[b.peer.id]?.batch === b) return@launch // still receiving; the next offer re-arms it
            finalizeBatch(b)
            inBatches.remove(b.key, b)
        }
    }

    private fun reject(peer: Peer, streamId: UUID, reason: String) {
        host?.send(peer, "reject", JSONObject().put("streamId", streamId.toString()).put("reason", reason))
    }

    /** Folder components to save a batch file under; the top folder is made unique once per batch. */
    private fun foldersFor(b: InBatch, path: String?): List<String> {
        val folders = BatchPaths.folders(path)
        if (folders.isEmpty()) return folders
        val top = synchronized(b) {
            b.folders.getOrPut(folders[0]) {
                BatchPaths.unique(folders[0], DownloadsWriter::existsInDownloads).also { savedAs ->
                    b.noteKey?.let { resume?.putFolder(b.peer.id, it, folders[0], savedAs) }
                }
            }
        }
        return listOf(top) + folders.drop(1)
    }

    private fun accept(
        peer: Peer,
        streamId: UUID,
        name: String,
        size: Long,
        mime: String,
        notificationId: Int = Notifications.newId(),
        batch: InBatch? = null,
        path: String? = null,
        resumeKey: String? = null,
    ) {
        val h = host ?: return
        val s = scope ?: return
        val context = h.context
        val store = resume
        val digest = MessageDigest.getInstance("SHA-256")
        val fileKey = path ?: name

        // Received in full by an earlier try of this batch, and still there: only the checksum must match.
        val noteKey = batch?.noteKey
        val finished = if (resumeKey != null && noteKey != null) store?.batch(peer.id, noteKey)?.files?.get(resumeKey) else null
        if (finished != null && finished.size == size && DownloadsWriter.sizeOf(context, finished.uri.toUri()) == size) {
            val inc = Incoming(peer, streamId, name, size, mime, null, notificationId, batch, fileKey, resumeKey, digest, finished.sha256, path)
            inc.received = size
            start(h, inc, offset = size)
            return
        }

        val writer = try {
            resumeKey?.let { resumePartial(context, peer, it, size, digest) }
                ?: DownloadsWriter.create(context, name, mime, if (batch != null) foldersFor(batch, path) else emptyList()).also { w ->
                    // Noted before any data arrives, so even the app being killed leaves a resumable partial.
                    resumeKey?.let { store?.putPartial(peer.id, it, w.uri.toString(), size) }
                }
        } catch (e: Exception) {
            Log.w(TAG, "can't create download", e)
            if (batch == null) Notifications.cancel(context, notificationId)
            return reject(peer, streamId, "storage unavailable")
        }
        val inc = Incoming(peer, streamId, name, size, mime, writer, notificationId, batch, fileKey, resumeKey, digest, path = path)
        inc.received = writer.startAt
        inc.writerJob = s.launch {
            try {
                for (data in inc.disk) writer.write(data)
            } catch (e: Exception) {
                inc.writeError = e
            }
        }
        if (writer.startAt > 0) Log.i(TAG, "resuming at ${writer.startAt} of $size bytes")
        start(h, inc, offset = writer.startAt)
    }

    private fun start(h: PluginHost, inc: Incoming, offset: Long) {
        incoming[inc.peer.id] = inc
        inc.batch?.started = true
        locks?.acquire()
        inc.startedAt = SystemClock.elapsedRealtime()
        val accept = JSONObject().put("streamId", inc.streamId.toString())
        if (offset > 0) {
            accept.put("offset", offset)
            Transfers.discount(inc.batch?.batch?.id ?: inc.streamId, offset)
        }
        h.send(inc.peer, "accept", accept)
        progressIn(h.context, inc)
    }

    /**
     * Reopens the partial kept for ([peer], [key]) when it's for the same size, feeding its bytes
     * into [digest]. Null to start fresh; a partial that can't be continued is deleted.
     */
    private fun resumePartial(context: Context, peer: Peer, key: String, size: Long, digest: MessageDigest): DownloadsWriter? {
        val store = resume ?: return null
        val kept = store.partial(peer.id, key) ?: return null
        val uri = kept.uri.toUri()
        if (kept.size == size) {
            try {
                return DownloadsWriter.resume(context, uri, size, digest).also { store.touchPartial(peer.id, key) }
            } catch (e: Exception) {
                Log.w(TAG, "can't continue partial file, starting over", e)
                digest.reset()
            }
        }
        DownloadsWriter.delete(context, uri)
        store.removePartial(peer.id, key)
        return null
    }

    private fun progressIn(context: Context, inc: Incoming, waiting: String? = null) {
        val title = waiting ?: context.getString(R.string.files_receiving_from, inc.peer.name)
        val b = inc.batch
        if (b == null) {
            progress(context, inc.notificationId, inc.streamId, title, inc.name, inc.size, inc.received, outgoing = false, peerName = inc.peer.name)
        } else {
            progress(
                context, b.notificationId, b.batch.id, title, b.batch.name, b.batch.bytes, b.bytesDone + inc.received,
                outgoing = false, peerName = inc.peer.name, waiting = waiting != null,
                files = b.batch.files, filesDone = b.results.size,
            )
        }
    }

    private fun ask(offer: PendingOffer) {
        val h = host ?: return
        val context = h.context
        pendingOffers[offer.streamId] = offer
        fun action(accept: Boolean) = PendingIntent.getBroadcast(
            context, (offer.streamId.hashCode() shl 1) + if (accept) 1 else 0,
            Intent(context, FileActionReceiver::class.java).addFlags(Intent.FLAG_RECEIVER_FOREGROUND)
                .setAction(if (accept) FileActionReceiver.ACTION_ACCEPT else FileActionReceiver.ACTION_DECLINE)
                .putExtra(FileActionReceiver.EXTRA_STREAM, offer.streamId.toString()),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val b = offer.batch?.batch
        val (title, text) = if (b != null) {
            context.getString(R.string.files_batch_offer_title, offer.peer.name, b.name) to
                (context.resources.getQuantityString(R.plurals.files_count, b.files, b.files) + ", " + formatSize(b.bytes))
        } else {
            context.getString(R.string.files_offer_title, offer.peer.name) to "${offer.name} (${formatSize(offer.size)})"
        }
        Notifications.post(
            context, offer.notificationId,
            NotificationCompat.Builder(context, Notifications.CHANNEL_EVENTS)
                .setSmallIcon(R.drawable.ic_stat_clipsync)
                .setContentTitle(title)
                .setContentText(text)
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setContentIntent(Notifications.openAppIntent(context))
                .addAction(0, context.getString(R.string.files_accept), action(true))
                .addAction(0, context.getString(R.string.files_decline), action(false))
                .setTimeoutAfter(OFFER_TIMEOUT_MS)
                .build(),
        )
        scope?.launch {
            delay(OFFER_TIMEOUT_MS)
            if (pendingOffers.remove(offer.streamId) != null) {
                // Nobody answered: a batch counts as declined, so its later offers don't ask again.
                offer.batch?.decision = Decision.DECLINED
                reject(offer.peer, offer.streamId, "timed out")
            }
        }
    }

    /**
     * Accept/Decline from the notification. The notification changes first (optimistically), so the
     * tap feels instant; creating the file in Downloads and replying to the Mac happen after.
     * For a batch the answer covers every file in it.
     */
    fun respondToOffer(streamId: UUID, accept: Boolean) {
        val offer = pendingOffers.remove(streamId) ?: return
        val h = host ?: return
        val s = scope ?: return
        offer.batch?.decision = if (accept) Decision.ACCEPTED else Decision.DECLINED
        if (accept) {
            // Same notification id: the request turns into the progress notification without flicker.
            val b = offer.batch
            if (b == null) {
                progress(
                    h.context, offer.notificationId, streamId,
                    h.context.getString(R.string.files_receiving_from, offer.peer.name), offer.name, offer.size, 0,
                    outgoing = false, peerName = offer.peer.name, waiting = true,
                )
            } else {
                progress(
                    h.context, b.notificationId, b.batch.id,
                    h.context.getString(R.string.files_receiving_from, offer.peer.name), b.batch.name, b.batch.bytes, 0,
                    outgoing = false, peerName = offer.peer.name, waiting = true, files = b.batch.files,
                )
            }
            s.launch { accept(offer.peer, streamId, offer.name, offer.size, offer.mime, offer.notificationId, offer.batch, offer.path, offer.resumeKey) }
        } else {
            Notifications.cancel(h.context, offer.notificationId)
            s.launch {
                reject(offer.peer, streamId, "declined")
                // Declining is deliberate: nothing kept for this file or batch is wanted any more.
                offer.resumeKey?.let { forgetPartial(h.context, offer.peer.id, it) }
                offer.batch?.noteKey?.let { resume?.removeBatch(offer.peer.id, it) }
            }
        }
    }

    /** Cancel from a notification or the Transfers screen. [id] is a transfer, stream or batch id. */
    fun cancelTransfer(id: UUID) {
        // Optimistic. For an outgoing batch, count what's really done (progress ticks lag up to 1 s).
        Transfers.finish(id, Transfers.State.CANCELLED, filesDone = outTransfers[id]?.filesDone)
        val h = host ?: return
        outTransfers[id]?.let { t -> // outgoing: the transfer id; cancels the current file and drops the rest
            t.cancelled = true
            Notifications.cancel(h.context, t.notificationId) // optimistic: gone the moment it's tapped
            t.streamId?.let { sid ->
                replies[sid]?.complete(Reply.Cancelled)
                h.peers().firstOrNull { it.id == t.peerId }?.let {
                    h.send(it, "cancel", JSONObject().put("streamId", sid.toString()).put("reason", "cancelled by user"))
                }
            }
            return
        }
        inBatches.values.firstOrNull { it.batch.id == id && !it.finished }?.let { b ->
            // Incoming batch: cancel the current file, and reject the rest with "cancelled".
            b.decision = Decision.CANCELLED
            b.cancelledHere = true
            incoming[b.peer.id]?.takeIf { it.batch === b }?.let { inc ->
                h.send(inc.peer, "cancel", JSONObject().put("streamId", inc.streamId.toString()).put("reason", "cancelled by user"))
                abortIncoming(inc, notify = false)
            }
            finalizeBatch(b)
            return
        }
        incoming.values.firstOrNull { it.streamId == id }?.let { inc ->
            h.send(inc.peer, "cancel", JSONObject().put("streamId", id.toString()).put("reason", "cancelled by user"))
            abortIncoming(inc, notify = false)
        }
    }

    /** Deletes a kept partial and its note. */
    private fun forgetPartial(context: Context, peerId: String, key: String) {
        val store = resume ?: return
        store.partial(peerId, key)?.let { DownloadsWriter.delete(context, it.uri.toUri()) }
        store.removePartial(peerId, key)
    }

    override fun onChunk(peer: Peer, streamId: UUID, seq: Int, data: ByteArray) {
        val inc = incoming[peer.id] ?: return
        if (inc.streamId != streamId) return
        val problem = when {
            inc.writeError != null -> "write failed: ${inc.writeError?.javaClass?.simpleName}: ${inc.writeError?.message}"
            seq != inc.nextSeq -> "seq gap: got $seq, expected ${inc.nextSeq}"
            inc.received + data.size > inc.size -> "more data than offered (${inc.size} bytes)"
            else -> null
        }
        if (problem != null) {
            Log.w(TAG, "cancelling incoming ${inc.streamId}: $problem")
            host?.send(peer, "cancel", JSONObject().put("streamId", streamId.toString()).put("reason", problem))
            // Our cancel stops the sender's batch, so report it now rather than when it's forgotten.
            abortIncoming(inc, notify = true, reason = problem, endsBatch = true)
            return
        }
        inc.nextSeq++
        inc.received += data.size
        inc.digest.update(data)
        inc.disk.trySendBlocking(data)
        val now = SystemClock.elapsedRealtime()
        if (now - inc.lastProgressAt > PROGRESS_INTERVAL_MS) {
            inc.lastProgressAt = now
            host?.context?.let { progressIn(it, inc) }
        }
    }

    private fun onDone(peer: Peer, streamId: UUID, sha256: String) {
        val inc = incoming[peer.id]?.takeIf { it.streamId == streamId } ?: return
        incoming.remove(peer.id)
        val elapsed = SystemClock.elapsedRealtime() - inc.startedAt
        val actual = inc.verifySha ?: inc.digest.digest().toHex()
        val ok = inc.received == inc.size && actual.equals(sha256, ignoreCase = true)
        val h = host ?: return
        val s = scope ?: return
        // A checksum mismatch is reported to the sender (it may otherwise count the file as sent).
        if (inc.received == inc.size && !ok) {
            h.send(peer, "cancel", JSONObject().put("streamId", streamId.toString()).put("reason", "checksum mismatch"))
        }
        s.launch {
            inc.disk.close()
            inc.writerJob?.join()
            val context = h.context
            val b = inc.batch
            val noteKey = b?.noteKey
            if (b == null) Notifications.cancel(context, inc.notificationId)
            fun fail(reason: String) {
                inc.writer?.abort()
                inc.resumeKey?.let { key ->
                    resume?.removePartial(peer.id, key)
                    // An earlier copy that no longer matches: leave that file alone, but don't trust the note.
                    if (inc.writer == null && noteKey != null) resume?.forgetFinished(peer.id, noteKey, key)
                }
                if (b != null) return batchFileDone(b, inc, ok = false, reason = reason)
                failed(context, inc.streamId, context.getString(R.string.files_receive_failed_named, inc.name), explain(context, reason, peer.name))
            }
            try {
                if (!ok || inc.writeError != null) return@launch fail(if (inc.writeError != null) "write failed" else "verification failed")
                val writer = inc.writer
                if (writer == null) {
                    // Already here from an earlier try, and the checksum matches: counts as received.
                    return@launch batchFileDone(b ?: return@launch, inc, ok = true)
                }
                writer.commit()
                inc.resumeKey?.let { key ->
                    resume?.removePartial(peer.id, key)
                    if (noteKey != null) {
                        resume?.putFinished(peer.id, noteKey, key, ResumeStore.Finished(writer.uri.toString(), inc.fileKey, inc.size, actual.lowercase()))
                    }
                }
                if (b != null) return@launch batchFileDone(b, inc, ok = true)
                val open = PendingIntent.getActivity(
                    context, inc.notificationId,
                    Intent(Intent.ACTION_VIEW).setDataAndType(writer.uri, inc.mime)
                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK),
                    PendingIntent.FLAG_IMMUTABLE,
                )
                Transfers.finish(inc.streamId, Transfers.State.DONE, fileUri = writer.uri, mime = inc.mime)
                Notifications.event(
                    context,
                    context.getString(R.string.files_received, inc.name),
                    context.getString(R.string.files_received_detail, peer.name, formatSize(inc.size), formatSpeed(inc.size, elapsed)),
                    contentIntent = open,
                )
            } catch (e: Exception) {
                Log.w(TAG, "saving incoming ${inc.streamId} failed", e)
                fail("write failed")
            } finally {
                locks?.release()
            }
        }
    }

    /** One file of a batch is handled. The batch is reported once every file is. */
    private fun batchFileDone(b: InBatch, inc: Incoming, ok: Boolean, reason: String? = null) {
        if (b.results[inc.fileKey] != true) b.results[inc.fileKey] = ok
        b.bytesDone += inc.size
        if (!ok && reason != null) b.stopReason = reason
        val context = host?.context ?: return
        if (b.results.size >= b.batch.files) {
            finalizeBatch(b)
        } else if (!b.finished) {
            progress(
                context, b.notificationId, b.batch.id, context.getString(R.string.files_receiving_from, b.peer.name),
                b.batch.name, b.batch.bytes, b.bytesDone, outgoing = false, peerName = b.peer.name,
                files = b.batch.files, filesDone = b.results.size,
            )
        }
    }

    /** Reports a batch once: one notification for the whole thing. Safe to call more than once. */
    private fun finalizeBatch(b: InBatch) {
        synchronized(b) {
            if (b.finished) return
            b.finished = true
        }
        val ok = b.results.values.count { it }
        val total = b.batch.files
        // The resume note goes once nothing is left to continue: all received, or cancelled/declined.
        if (ok == total || b.decision == Decision.CANCELLED || b.decision == Decision.DECLINED) {
            b.noteKey?.let { resume?.removeBatch(b.peer.id, it) }
        }
        val context = host?.context ?: return
        Notifications.cancel(context, b.notificationId)
        if (!b.started) return
        val id = b.batch.id
        val open = PendingIntent.getActivity(context, b.notificationId, FolderOpener.intent(context, b.savedTo), PendingIntent.FLAG_IMMUTABLE)
        when {
            b.cancelledHere -> Transfers.finish(id, Transfers.State.CANCELLED, filesDone = ok, folder = b.savedTo)
            ok == total -> {
                Transfers.finish(id, Transfers.State.DONE, filesDone = ok, folder = b.savedTo)
                Notifications.event(
                    context,
                    context.resources.getQuantityString(R.plurals.files_batch_received, total, total, b.peer.name),
                    b.batch.name + " · " + formatSize(b.batch.bytes),
                    contentIntent = open,
                )
            }
            ok == 0 -> failed(
                context, id, context.getString(R.string.files_receive_failed_named, b.batch.name),
                explain(context, b.stopReason ?: "connection lost", b.peer.name),
            )
            else -> {
                val title = context.getString(R.string.files_batch_received_partial, ok, total)
                val why = explain(context, b.stopReason ?: "connection lost", b.peer.name)
                Transfers.finish(id, Transfers.State.FAILED, "$title. $why", filesDone = ok, folder = b.savedTo)
                Notifications.event(context, title, context.getString(R.string.files_batch_received_partial_detail, b.batch.name, b.peer.name), contentIntent = open)
            }
        }
    }

    private fun onRemoteCancel(peer: Peer, streamId: UUID, reason: String) {
        recentlyDone.remove(streamId)?.let { name ->
            host?.context?.let { c -> Notifications.event(c, c.getString(R.string.files_send_failed_named, name), explain(c, reason, peer.name)) }
        }
        outTransfers.values.firstOrNull { it.streamId == streamId && it.peerId == peer.id }?.let { t ->
            // The receiver's cancel stops this file and, for a batch, the rest of it.
            t.remoteReason = reason.ifBlank { "cancelled" }
            t.cancelled = true
            replies[streamId]?.complete(Reply.Cancelled)
        }
        incoming[peer.id]?.takeIf { it.streamId == streamId }?.let {
            // A sender cancels a whole batch with a "cancel…" reason; anything else ends just that file.
            val r = reason.ifBlank { "cancelled" }
            abortIncoming(it, notify = true, reason = r, endsBatch = r.lowercase().startsWith("cancel"))
        }
        pendingOffers.remove(streamId)?.let { o -> host?.context?.let { Notifications.cancel(it, o.notificationId) } }
    }

    /**
     * Drops an incoming file. [notify] false means the user cancelled it here. For a batch file,
     * [endsBatch] reports the batch now; a dropped connection waits for the sender to retry.
     */
    private fun abortIncoming(inc: Incoming, notify: Boolean, reason: String = "", endsBatch: Boolean = false) {
        if (!incoming.remove(inc.peer.id, inc)) return
        inc.disk.close()
        val s = scope
        // A dropped connection (or ClipSync stopping) keeps a resumable partial; any deliberate end deletes it.
        val keep = reason == "connection lost" && inc.resumeKey != null
        if (!keep) inc.writerJob?.cancel() // when keeping, let queued data reach the disk first
        val cleanup = {
            val key = inc.resumeKey
            if (keep && key != null) {
                inc.writer?.keep()
                resume?.touchPartial(inc.peer.id, key)
            } else {
                inc.writer?.abort()
                if (key != null && inc.writer != null) resume?.removePartial(inc.peer.id, key)
            }
            locks?.release()
        }
        if (s != null) s.launch { inc.writerJob?.join(); cleanup() } else cleanup()
        val c = host?.context ?: return
        val b = inc.batch
        if (b != null) {
            when {
                !notify -> {
                    b.decision = Decision.CANCELLED
                    b.cancelledHere = true
                    finalizeBatch(b)
                }
                reason == "connection lost" -> {
                    Notifications.cancel(c, b.notificationId)
                    progressIn(c, inc.also { it.received = 0 }, waiting = c.getString(R.string.files_waiting_for_peer, b.peer.name))
                }
                else -> {
                    batchFileDone(b, inc, ok = false, reason = reason)
                    if (endsBatch) {
                        b.decision = Decision.CANCELLED
                        finalizeBatch(b)
                    }
                }
            }
            return
        }
        Notifications.cancel(c, inc.notificationId)
        if (notify) {
            failed(c, inc.streamId, c.getString(R.string.files_receive_failed_named, inc.name), explain(c, reason, inc.peer.name))
        } else {
            Transfers.finish(inc.streamId, Transfers.State.CANCELLED)
        }
    }

    // ======================= notifications =======================

    /** Records a failed transfer and posts a notification that opens it on the Transfers screen. */
    private fun failed(context: Context, id: UUID, title: String, text: String) {
        Transfers.finish(id, Transfers.State.FAILED, text)
        Notifications.event(context, title, text, contentIntent = Transfers.openIntent(context, id))
    }

    /** Turns a protocol/IO reason (logged and sent to the peer as-is) into a sentence for people. */
    private fun explain(context: Context, reason: String, peerName: String): String {
        val r = reason.lowercase()
        val id = when {
            r.isBlank() || r.startsWith("cancel") -> R.string.files_reason_cancelled_by
            r == "busy" || "busy" in r -> R.string.files_reason_busy
            "declin" in r || "reject" in r -> R.string.files_reason_declined
            "no response" in r || "timed out" in r || "timeout" in r -> R.string.files_reason_no_answer
            "space" in r || "storage" in r || "disk" in r || "full" in r -> R.string.files_reason_no_space
            "write" in r || "save" in r -> R.string.files_reason_save_failed
            "read" in r -> R.string.files_reason_read_failed
            "seq" in r || "checksum" in r || "verif" in r || "sha" in r || "more data" in r || "changed" in r ->
                R.string.files_reason_damaged
            "connection" in r || "disconnect" in r || "closed" in r -> R.string.files_reason_connection
            else -> R.string.files_reason_generic
        }
        return context.getString(id, peerName)
    }

    private fun progress(
        context: Context,
        id: Int,
        transferId: UUID,
        title: String,
        name: String,
        total: Long,
        done: Long,
        outgoing: Boolean,
        peerName: String,
        waiting: Boolean = total <= 0,
        files: Int = 0,
        filesDone: Int = 0,
    ) {
        val info = Transfers.progress(transferId, name, peerName, outgoing, total, done, waiting = if (waiting) title else null, files = files, filesDone = filesDone)
        val parts = buildList {
            add(name)
            if (files > 0) add(context.getString(R.string.files_n_of_m, (filesDone + 1).coerceAtMost(files), files))
            if (info.state == Transfers.State.RUNNING) {
                add("${info.percent}%")
                add(formatRate(info.bytesPerSecond))
            }
        }
        val cancel = PendingIntent.getBroadcast(
            context, id,
            Intent(context, FileActionReceiver::class.java).addFlags(Intent.FLAG_RECEIVER_FOREGROUND)
                .setAction(FileActionReceiver.ACTION_CANCEL)
                .putExtra(FileActionReceiver.EXTRA_STREAM, transferId.toString()),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val builder = NotificationCompat.Builder(context, Notifications.CHANNEL_TRANSFERS)
            .setSmallIcon(R.drawable.ic_stat_clipsync)
            .setContentTitle(title)
            .setContentText(parts.joinToString(" · "))
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            .setContentIntent(Transfers.openIntent(context, transferId))
            .addAction(0, context.getString(R.string.cancel), cancel)
        if (total <= 0 || waiting) builder.setProgress(0, 0, true)
        else builder.setProgress(1000, ((done * 1000) / total).toInt().coerceIn(0, 1000), false)
        Notifications.post(context, id, builder.build())
    }

    companion object {
        const val ID = "files"
        const val CHUNK = 64 * 1024
        private const val BLOCK = 1024 * 1024
        private const val BLOCKS_IN_FLIGHT = 4
        private const val TAG = "FilesPlugin"
        private const val OFFER_TIMEOUT_MS = 2 * 60 * 1000L
        /** Notification/UI refresh: once a second is smooth enough and cheap on battery. */
        private const val PROGRESS_INTERVAL_MS = 1_000L
        private const val MAX_ATTEMPTS = 3
        private const val FAST_LANE_IDLE_MS = 3_000L
        private const val RECONNECT_WAIT_MS = 2 * 60 * 1000L

        fun formatRate(bytesPerSecond: Long): String = formatSpeed(bytesPerSecond, 1_000)

        fun formatSize(bytes: Long): String = when {
            bytes >= 1L shl 30 -> String.format(Locale.US, "%.2f GB", bytes / (1L shl 30).toDouble())
            bytes >= 1L shl 20 -> String.format(Locale.US, "%.1f MB", bytes / (1L shl 20).toDouble())
            bytes >= 1L shl 10 -> String.format(Locale.US, "%.0f KB", bytes / 1024.0)
            else -> "$bytes B"
        }

        fun formatSpeed(bytes: Long, ms: Long): String {
            if (ms <= 0) return "—"
            val mbps = bytes / (1024.0 * 1024.0) / (ms / 1000.0)
            return String.format(Locale.US, "%.1f MB/s", mbps)
        }
    }
}

/** Accept/Decline (ask mode) and Cancel actions from transfer notifications. */
class FileActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val streamId = runCatching { UUID.fromString(intent.getStringExtra(EXTRA_STREAM)) }.getOrNull() ?: return
        val plugin = context.app.registry.get<FilesPlugin>()
        when (intent.action) {
            ACTION_ACCEPT -> plugin.respondToOffer(streamId, true)
            ACTION_DECLINE -> plugin.respondToOffer(streamId, false)
            ACTION_CANCEL -> plugin.cancelTransfer(streamId)
        }
    }

    companion object {
        const val ACTION_ACCEPT = "in.thecodingant.clipsync.files.ACCEPT"
        const val ACTION_DECLINE = "in.thecodingant.clipsync.files.DECLINE"
        const val ACTION_CANCEL = "in.thecodingant.clipsync.files.CANCEL"
        const val EXTRA_STREAM = "streamId"
    }
}

package dev.clipsync.plugins.files

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.provider.OpenableColumns
import android.util.Log
import androidx.core.app.NotificationCompat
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
 * `files` v1. One active stream per direction per connection; outgoing files are queued
 * per peer. Built to be network-bound: reading, hashing and encryption are far faster than
 * Wi-Fi, ~4 MB stays in flight, and disk writes run off the socket thread.
 */
class FilesPlugin : Plugin {
    override val id = ID
    override val version = 1
    override val title = "Files"
    override val description = "Share any file to your Mac from the share sheet. Files from your Mac are saved to Downloads."
    override val components: List<Class<*>> = listOf(ShareActivity::class.java)

    private var host: PluginHost? = null
    private var scope: CoroutineScope? = null
    private var locks: TransferLocks? = null

    // ---- outgoing state ----
    private class Outgoing(
        val name: String,
        val size: Long,
        val mime: String,
        val pfd: ParcelFileDescriptor,
        val spoolFile: File? = null,
    ) {
        fun close() {
            runCatching { pfd.close() }
            spoolFile?.delete()
        }
    }

    private sealed class Reply {
        data object Accepted : Reply()
        data class Rejected(val reason: String) : Reply()
        data object Cancelled : Reply()
        data object Disconnected : Reply()
    }

    /** One queued file to one peer; survives link drops (each attempt gets a fresh streamId). */
    private class OutTransfer(val id: UUID, val peerId: String, val notificationId: Int) {
        @Volatile var streamId: UUID? = null
        @Volatile var cancelled = false
    }

    private class PeerGone : Exception()

    private class OutQueue(val channel: Channel<Outgoing>, val job: Job)

    private val outQueues = ConcurrentHashMap<String, OutQueue>()
    private val replies = ConcurrentHashMap<UUID, CompletableDeferred<Reply>>()
    /** Streams we finished recently: the receiver may still cancel them (e.g. "checksum mismatch"). */
    private val recentlyDone = ConcurrentHashMap<UUID, String>()
    /** Active outgoing transfers by transfer id (the id used by the notification's Cancel action). */
    private val outTransfers = ConcurrentHashMap<UUID, OutTransfer>()

    // ---- incoming state ----
    private class Incoming(
        val peer: Peer,
        val streamId: UUID,
        val name: String,
        val size: Long,
        val mime: String,
        val writer: DownloadsWriter,
        val notificationId: Int,
    ) {
        val digest: MessageDigest = MessageDigest.getInstance("SHA-256")
        /** Decouples disk writes from the socket thread; full queue = TCP backpressure. */
        val disk = Channel<ByteArray>(capacity = 64)
        var writerJob: Job? = null
        @Volatile var writeError: Throwable? = null
        var nextSeq = 0
        var received = 0L
        var startedAt = 0L
        var lastProgressAt = 0L
    }

    private data class PendingOffer(val peer: Peer, val streamId: UUID, val name: String, val size: Long, val mime: String, val notificationId: Int)

    private val incoming = ConcurrentHashMap<String, Incoming>()
    private val pendingOffers = ConcurrentHashMap<UUID, PendingOffer>()

    override fun onAttach(host: PluginHost) {
        this.host = host
        scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        locks = TransferLocks(host.context)
    }

    override fun onDetach() {
        outQueues.keys.toList().forEach(::dropOutgoing)
        incoming.values.toList().forEach { abortIncoming(it, notify = false) }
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
            "accept" -> replies[streamId]?.complete(Reply.Accepted)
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
    private fun Channel<Outgoing>.isEmptyCompat() = isEmpty

    // ======================= sending =======================

    /** Opens every URI right away (while our grant is fresh), then queues them to all connected peers. */
    fun sendUris(uris: List<Uri>) {
        val h = host ?: return
        val s = scope ?: return
        if (uris.isEmpty()) return
        val context = h.context
        s.launch {
            val opened = uris.mapNotNull { uri ->
                runCatching { open(context, uri) }.onFailure { Log.w(TAG, "can't open shared file", it) }.getOrNull()
            }
            if (opened.isEmpty()) {
                h.notify(context.getString(R.string.files_send_failed), context.getString(R.string.files_cant_read))
                return@launch
            }
            // The service may have only just started, or the link may be dozing: reconnect and wait.
            val peers = context.app.engine.awaitPeers(ID, timeoutMs = 20_000)
            if (peers.isNullOrEmpty()) {
                opened.forEach { it.close() }
                h.notify(context.getString(R.string.files_send_failed), context.getString(R.string.not_connected))
                return@launch
            }
            peers.forEachIndexed { i, peer ->
                opened.forEach { item ->
                    // First peer gets the descriptor we opened eagerly; others get a duplicate.
                    // Reads are positional (pread), so duplicates sharing one file offset is fine.
                    val copy = if (i == 0) item else Outgoing(item.name, item.size, item.mime, item.pfd.dup())
                    queueFor(peer).channel.trySend(copy).onFailure { copy.close() }
                }
            }
        }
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
            return Outgoing(displayName, size, mime, pfd)
        }
        // Unknown size or a pipe: spool to cache so we can declare the size and reread for other peers.
        val dir = File(context.cacheDir, "outgoing").apply { mkdirs() }
        val spool = File(dir, UUID.randomUUID().toString())
        ParcelFileDescriptor.AutoCloseInputStream(pfd).use { input -> spool.outputStream().use { input.copyTo(it, CHUNK) } }
        return Outgoing(displayName, spool.length(), mime, ParcelFileDescriptor.open(spool, ParcelFileDescriptor.MODE_READ_ONLY), spool)
    }

    private fun isSeekable(pfd: ParcelFileDescriptor): Boolean =
        runCatching { FileInputStream(pfd.fileDescriptor).channel.position(0); true }.getOrDefault(false)

    private fun fastLane(): FastLanePlugin? = host?.context?.app?.registry?.attached(FastLanePlugin.ID) as? FastLanePlugin

    @OptIn(ExperimentalCoroutinesApi::class)
    @Synchronized
    private fun queueFor(peer: Peer): OutQueue {
        outQueues[peer.id]?.let { return it }
        val channel = Channel<Outgoing>(Channel.UNLIMITED)
        val job = scope!!.launch {
            for (item in channel) {
                try {
                    // Big file: try the direct link first (falls back to the normal link on its own).
                    if (item.size >= FastLanePlugin.THRESHOLD) fastLane()?.ensure(peer, item.size)
                    transfer(peer, item)
                } catch (e: Exception) {
                    if (e is kotlinx.coroutines.CancellationException) throw e
                    Log.w(TAG, "send failed", e)
                } finally {
                    item.close()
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
        while (true) q.channel.tryReceive().getOrNull()?.close() ?: break
        outTransfers.values.filter { it.peerId == peerId }.forEach { t ->
            t.cancelled = true
            t.streamId?.let { replies[it]?.complete(Reply.Cancelled) }
        }
    }

    /**
     * Sends one file, re-offering it (fresh streamId) if the link drops, up to [MAX_ATTEMPTS].
     * The progress notification is always removed when this returns; outcomes get their own.
     */
    private suspend fun transfer(initialPeer: Peer, item: Outgoing) {
        val h = host ?: return
        val context = h.context
        val notificationId = Notifications.newId()
        val t = OutTransfer(UUID.randomUUID(), initialPeer.id, notificationId)
        outTransfers[t.id] = t
        var peer = initialPeer
        try {
            for (attempt in 0 until MAX_ATTEMPTS) {
                if (attempt > 0) {
                    progress(
                        context, notificationId, t.id, context.getString(R.string.files_reconnecting, peer.name),
                        item.name, item.size, 0, outgoing = true, peerName = peer.name, waiting = true,
                    )
                    peer = awaitPeer(context, t) ?: break
                }
                try {
                    attemptOnce(h, peer, item, t, notificationId)
                    return
                } catch (_: PeerGone) {
                    Log.i(TAG, "link lost during transfer, will retry")
                }
                if (t.cancelled) return
            }
            if (!t.cancelled) {
                failed(context, t.id, context.getString(R.string.files_send_failed_named, item.name), explain(context, "connection lost", initialPeer.name))
            }
        } finally {
            Notifications.cancel(context, notificationId)
            outTransfers.remove(t.id)
            Transfers.settle(t.id, cancelled = t.cancelled)
        }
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
    private suspend fun attemptOnce(h: PluginHost, peer: Peer, item: Outgoing, t: OutTransfer, notificationId: Int) {
        val context = h.context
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
            if (!h.send(peer, "offer", offer)) throw PeerGone()
            progress(
                context, notificationId, t.id, context.getString(R.string.files_waiting, peer.name),
                item.name, item.size, 0, outgoing = true, peerName = peer.name, waiting = true,
            )

            when (val r = withTimeoutOrNull(OFFER_TIMEOUT_MS) { reply.await() } ?: Reply.Rejected("no response")) {
                is Reply.Rejected -> {
                    failed(context, t.id, context.getString(R.string.files_send_failed_named, item.name), explain(context, r.reason, peer.name))
                    return
                }
                Reply.Cancelled -> return
                Reply.Disconnected -> throw PeerGone()
                Reply.Accepted -> Unit
            }

            locks?.acquire()
            try {
                val (sha, elapsed) = stream(h, peer, streamId, t, item, notificationId)
                if (!h.send(peer, "done", JSONObject().put("streamId", streamId.toString()).put("sha256", sha))) throw PeerGone()
                recentlyDone[streamId] = item.name
                scope?.launch { delay(60_000); recentlyDone.remove(streamId) }
                Transfers.finish(t.id, Transfers.State.DONE)
                Notifications.event(
                    context,
                    title = context.getString(R.string.files_sent, item.name),
                    text = context.getString(R.string.files_sent_detail, peer.name, formatSize(item.size), formatSpeed(item.size, elapsed)),
                    contentIntent = Transfers.openIntent(context, t.id),
                )
            } finally {
                locks?.release()
            }
        } catch (_: TransferCancelled) {
        } catch (e: PeerGoneException) {
            throw PeerGone()
        } catch (e: IOException) {
            Log.w(TAG, "send failed", e)
            if (h.peers().none { it.id == peer.id }) throw PeerGone()
            failed(context, t.id, context.getString(R.string.files_send_failed_named, item.name), explain(context, e.message.orEmpty(), peer.name))
        } finally {
            replies.remove(streamId)
        }
    }

    private class TransferCancelled : Exception()

    private class Block(val buf: ByteArray, val len: Int)

    /**
     * Streams the file as 64 KB chunks. Pipelined: a reader coroutine pulls 1 MB blocks
     * (large reads matter for FUSE-backed media) and hashes them, while this coroutine
     * encrypts and enqueues; OkHttp's writer thread does the socket writes.
     * Returns (sha256 hex, elapsed ms).
     */
    private suspend fun stream(h: PluginHost, peer: Peer, streamId: UUID, t: OutTransfer, item: Outgoing, notificationId: Int): Pair<String, Long> =
        coroutineScope {
            val context = h.context
            val digest = MessageDigest.getInstance("SHA-256")
            val free = Channel<ByteArray>(BLOCKS_IN_FLIGHT).apply { repeat(BLOCKS_IN_FLIGHT) { trySend(ByteArray(BLOCK)) } }
            val full = Channel<Block>(BLOCKS_IN_FLIGHT)
            val start = SystemClock.elapsedRealtime()

            launch(Dispatchers.IO) {
                val file = FileInputStream(item.pfd.fileDescriptor).channel
                var pos = 0L
                try {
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
                    progress(
                        context, notificationId, t.id,
                        context.getString(R.string.files_sending_to, peer.name),
                        item.name, item.size, sent, outgoing = true, peerName = peer.name,
                    )
                }
            }
            if (sent != item.size) throw IOException("file changed while sending")
            digest.digest().toHex() to (SystemClock.elapsedRealtime() - start)
        }

    /** Fills [buf] from [position] with positional reads; returns bytes read (short only at EOF). */
    private fun readAt(file: FileChannel, buf: ByteArray, position: Long): Int {
        val bb = ByteBuffer.wrap(buf)
        while (bb.hasRemaining()) {
            val r = file.read(bb, position + bb.position())
            if (r < 0) break
        }
        return bb.position()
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
        when (h.context.app.settings.fileAcceptMode.value) {
            FileAcceptMode.AUTO -> scope?.launch { accept(peer, streamId, name, size, mime) }
            FileAcceptMode.ASK -> ask(PendingOffer(peer, streamId, name, size, mime, Notifications.newId()))
        }
    }

    private fun reject(peer: Peer, streamId: UUID, reason: String) {
        host?.send(peer, "reject", JSONObject().put("streamId", streamId.toString()).put("reason", reason))
    }

    private fun accept(
        peer: Peer,
        streamId: UUID,
        name: String,
        size: Long,
        mime: String,
        notificationId: Int = Notifications.newId(),
    ) {
        val h = host ?: return
        val s = scope ?: return
        val writer = try {
            DownloadsWriter.create(h.context, name, mime)
        } catch (e: Exception) {
            Log.w(TAG, "can't create download", e)
            Notifications.cancel(h.context, notificationId)
            return reject(peer, streamId, "storage unavailable")
        }
        val inc = Incoming(peer, streamId, name, size, mime, writer, notificationId)
        inc.writerJob = s.launch {
            try {
                for (data in inc.disk) writer.write(data)
            } catch (e: Exception) {
                inc.writeError = e
            }
        }
        incoming[peer.id] = inc
        locks?.acquire()
        inc.startedAt = SystemClock.elapsedRealtime()
        h.send(peer, "accept", JSONObject().put("streamId", streamId.toString()))
        progress(
            h.context, inc.notificationId, streamId, h.context.getString(R.string.files_receiving_from, peer.name),
            name, size, 0, outgoing = false, peerName = peer.name,
        )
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
        Notifications.post(
            context, offer.notificationId,
            NotificationCompat.Builder(context, Notifications.CHANNEL_EVENTS)
                .setSmallIcon(R.drawable.ic_stat_clipsync)
                .setContentTitle(context.getString(R.string.files_offer_title, offer.peer.name))
                .setContentText("${offer.name} (${formatSize(offer.size)})")
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setContentIntent(Notifications.openAppIntent(context))
                .addAction(0, context.getString(R.string.files_accept), action(true))
                .addAction(0, context.getString(R.string.files_decline), action(false))
                .setTimeoutAfter(OFFER_TIMEOUT_MS)
                .build(),
        )
        scope?.launch {
            delay(OFFER_TIMEOUT_MS)
            if (pendingOffers.remove(offer.streamId) != null) reject(offer.peer, offer.streamId, "timed out")
        }
    }

    /** From the "ask" notification. */
    /**
     * Accept/Decline from the notification. The notification changes first (optimistically), so the
     * tap feels instant; creating the file in Downloads and replying to the Mac happen after.
     */
    fun respondToOffer(streamId: UUID, accept: Boolean) {
        val offer = pendingOffers.remove(streamId) ?: return
        val h = host ?: return
        val s = scope ?: return
        if (accept) {
            // Same notification id: the request turns into the progress notification without flicker.
            progress(
                h.context, offer.notificationId, streamId,
                h.context.getString(R.string.files_receiving_from, offer.peer.name), offer.name, offer.size, 0,
                outgoing = false, peerName = offer.peer.name, waiting = true,
            )
            s.launch { accept(offer.peer, streamId, offer.name, offer.size, offer.mime, offer.notificationId) }
        } else {
            Notifications.cancel(h.context, offer.notificationId)
            s.launch { reject(offer.peer, streamId, "declined") }
        }
    }

    /** From the progress notification's Cancel action. */
    fun cancelTransfer(streamId: UUID) {
        Transfers.finish(streamId, Transfers.State.CANCELLED) // optimistic
        val h = host ?: return
        outTransfers[streamId]?.let { t -> // the outgoing notification carries the transfer id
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
        incoming.values.firstOrNull { it.streamId == streamId }?.let { inc ->
            h.send(inc.peer, "cancel", JSONObject().put("streamId", streamId.toString()).put("reason", "cancelled by user"))
            abortIncoming(inc, notify = false)
        }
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
            abortIncoming(inc, notify = true, reason = problem)
            return
        }
        inc.nextSeq++
        inc.received += data.size
        inc.digest.update(data)
        inc.disk.trySendBlocking(data)
        val now = SystemClock.elapsedRealtime()
        if (now - inc.lastProgressAt > PROGRESS_INTERVAL_MS) {
            inc.lastProgressAt = now
            host?.context?.let { c ->
                progress(
                    c, inc.notificationId, streamId, c.getString(R.string.files_receiving_from, peer.name),
                    inc.name, inc.size, inc.received, outgoing = false, peerName = peer.name,
                )
            }
        }
    }

    private fun onDone(peer: Peer, streamId: UUID, sha256: String) {
        val inc = incoming[peer.id]?.takeIf { it.streamId == streamId } ?: return
        incoming.remove(peer.id)
        val elapsed = SystemClock.elapsedRealtime() - inc.startedAt
        val ok = inc.received == inc.size && inc.digest.digest().toHex().equals(sha256, ignoreCase = true)
        val s = scope ?: return
        s.launch {
            inc.disk.close()
            inc.writerJob?.join()
            val context = inc.writer.context
            Notifications.cancel(context, inc.notificationId)
            try {
                if (!ok || inc.writeError != null) {
                    inc.writer.abort()
                    failed(
                        context, inc.streamId, context.getString(R.string.files_receive_failed_named, inc.name),
                        explain(context, if (inc.writeError != null) "write failed" else "verification failed", peer.name),
                    )
                    return@launch
                }
                inc.writer.commit()
                val open = PendingIntent.getActivity(
                    context, inc.notificationId,
                    Intent(Intent.ACTION_VIEW).setDataAndType(inc.writer.uri, inc.mime)
                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK),
                    PendingIntent.FLAG_IMMUTABLE,
                )
                Transfers.finish(inc.streamId, Transfers.State.DONE, fileUri = inc.writer.uri, mime = inc.mime)
                Notifications.event(
                    context,
                    context.getString(R.string.files_received, inc.name),
                    context.getString(R.string.files_received_detail, peer.name, formatSize(inc.size), formatSpeed(inc.size, elapsed)),
                    contentIntent = open,
                )
            } catch (e: Exception) {
                inc.writer.abort()
                Log.w(TAG, "saving incoming ${inc.streamId} failed", e)
                failed(context, inc.streamId, context.getString(R.string.files_receive_failed_named, inc.name), explain(context, "write failed", peer.name))
            } finally {
                locks?.release()
            }
        }
    }

    private fun onRemoteCancel(peer: Peer, streamId: UUID, reason: String) {
        recentlyDone.remove(streamId)?.let { name ->
            host?.context?.let { c ->
                Transfers.get(streamId)?.let { Transfers.finish(it.id, Transfers.State.FAILED, explain(c, reason, peer.name)) }
                Notifications.event(c, c.getString(R.string.files_send_failed_named, name), explain(c, reason, peer.name))
            }
        }
        outTransfers.values.firstOrNull { it.streamId == streamId && it.peerId == peer.id }?.let { t ->
            t.cancelled = true
            replies[streamId]?.complete(Reply.Cancelled)
        }
        incoming[peer.id]?.takeIf { it.streamId == streamId }?.let { abortIncoming(it, notify = true, reason = reason.ifBlank { "cancelled" }) }
        pendingOffers.remove(streamId)?.let { o -> host?.context?.let { Notifications.cancel(it, o.notificationId) } }
    }

    private fun abortIncoming(inc: Incoming, notify: Boolean, reason: String = "") {
        if (!incoming.remove(inc.peer.id, inc)) return
        inc.disk.close()
        inc.writerJob?.cancel()
        val s = scope
        val cleanup = {
            inc.writer.abort()
            locks?.release()
        }
        if (s != null) s.launch { inc.writerJob?.join(); cleanup() } else cleanup()
        host?.context?.let { c ->
            Notifications.cancel(c, inc.notificationId)
            if (notify) {
                failed(c, inc.streamId, c.getString(R.string.files_receive_failed_named, inc.name), explain(c, reason, inc.peer.name))
            } else {
                Transfers.finish(inc.streamId, Transfers.State.CANCELLED)
            }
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
        streamId: UUID,
        title: String,
        name: String,
        total: Long,
        done: Long,
        outgoing: Boolean,
        peerName: String,
        waiting: Boolean = total <= 0,
    ) {
        val info = Transfers.progress(streamId, name, peerName, outgoing, total, done, waiting = if (waiting) title else null)
        val text = if (info.state == Transfers.State.RUNNING) {
            "$name · ${info.percent}% · ${formatRate(info.bytesPerSecond)}"
        } else {
            name
        }
        val cancel = PendingIntent.getBroadcast(
            context, id,
            Intent(context, FileActionReceiver::class.java).addFlags(Intent.FLAG_RECEIVER_FOREGROUND)
                .setAction(FileActionReceiver.ACTION_CANCEL)
                .putExtra(FileActionReceiver.EXTRA_STREAM, streamId.toString()),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val builder = NotificationCompat.Builder(context, Notifications.CHANNEL_TRANSFERS)
            .setSmallIcon(R.drawable.ic_stat_clipsync)
            .setContentTitle(title)
            .setContentText(text)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            .setContentIntent(Transfers.openIntent(context, streamId))
            .addAction(0, context.getString(R.string.cancel), cancel)
        if (total <= 0) builder.setProgress(0, 0, true)
        else builder.setProgress(1000, ((done * 1000) / total).toInt(), false)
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

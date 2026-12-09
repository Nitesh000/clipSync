package dev.clipsync.plugins.files

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.SystemClock
import dev.clipsync.ui.MainActivity
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import java.util.UUID

/**
 * Live list of recent file transfers, for the Transfers screen and the notifications.
 * In memory only: it's a view of what's happening now, not a history log.
 */
object Transfers {
    enum class State { WAITING, RUNNING, DONE, FAILED, CANCELLED }

    data class Info(
        /** Outgoing: the transfer id; incoming: the stream id. Same key the notifications carry. */
        val id: UUID,
        val name: String,
        val peerName: String,
        val outgoing: Boolean,
        val total: Long,
        val done: Long = 0,
        val bytesPerSecond: Long = 0,
        val state: State,
        val detail: String? = null,
        /** When bytes started moving (speed is measured from here). */
        val startedAt: Long = SystemClock.elapsedRealtime(),
        /** [done] at [startedAt]: a resumed file or a batch after a reconnect doesn't count those bytes as speed. */
        val startDone: Long = 0,
        val fileUri: Uri? = null,
        val mime: String? = null,
        /** Batches only (a folder or several files): file count, and files handled so far. 0 for a single file. */
        val files: Int = 0,
        val filesDone: Int = 0,
        /** Received batches: where they were saved, e.g. "Download/Photos (1)"; "Download" for loose files. */
        val folder: String? = null,
    ) {
        val isBatch get() = files > 0
        val active get() = state == State.WAITING || state == State.RUNNING
        val fraction get() = if (total > 0) (done.toFloat() / total).coerceIn(0f, 1f) else 0f
        val percent get() = (fraction * 100).toInt()
        val secondsLeft get() = if (bytesPerSecond > 0 && state == State.RUNNING) (total - done) / bytesPerSecond else null
    }

    private const val KEEP = 30
    private val _list = MutableStateFlow<List<Info>>(emptyList())
    val list: StateFlow<List<Info>> = _list.asStateFlow()

    fun get(id: UUID) = _list.value.firstOrNull { it.id == id }

    /** Waiting (total ≤ 0 or [waiting] set) or running with [done] of [total] bytes. */
    fun progress(
        id: UUID,
        name: String,
        peerName: String,
        outgoing: Boolean,
        total: Long,
        done: Long,
        waiting: String? = null,
        files: Int = 0,
        filesDone: Int = 0,
    ): Info {
        val now = SystemClock.elapsedRealtime()
        var result: Info? = null
        _list.update { list ->
            val old = list.firstOrNull { it.id == id }
            val running = total > 0 && waiting == null
            val restart = old == null || (old.state != State.RUNNING && running)
            val startedAt = if (restart) now else old!!.startedAt
            val startDone = if (restart) done else old!!.startDone
            val bps = if (running) (done - startDone).coerceAtLeast(0) * 1000 / (now - startedAt).coerceAtLeast(1) else 0
            val info = Info(
                id, name, peerName, outgoing, total, done, bps,
                if (running) State.RUNNING else State.WAITING, waiting, startedAt, startDone, old?.fileUri, old?.mime,
                files, filesDone, old?.folder,
            )
            result = info
            upsert(list, info)
        }
        return result!!
    }

    fun finish(
        id: UUID,
        state: State,
        detail: String? = null,
        fileUri: Uri? = null,
        mime: String? = null,
        filesDone: Int? = null,
        folder: String? = null,
    ) {
        _list.update { list ->
            val old = list.firstOrNull { it.id == id } ?: return@update list
            if (!old.active) return@update list // first outcome wins (e.g. cancelled before a late failure)
            val now = SystemClock.elapsedRealtime()
            val done = if (state == State.DONE) old.total else old.done
            val bps = if (state == State.DONE) (done - old.startDone).coerceAtLeast(0) * 1000 / (now - old.startedAt).coerceAtLeast(1) else old.bytesPerSecond
            upsert(
                list,
                old.copy(
                    state = state, detail = detail, done = done, bytesPerSecond = bps, fileUri = fileUri, mime = mime,
                    filesDone = filesDone ?: old.filesDone, folder = folder ?: old.folder,
                ),
            )
        }
    }

    /**
     * [bytes] that count toward progress but didn't move just now (a resumed file's start, a file
     * skipped because the receiver already has it), so they don't inflate the speed.
     */
    fun discount(id: UUID, bytes: Long) {
        if (bytes <= 0) return
        _list.update { list ->
            val old = list.firstOrNull { it.id == id }?.takeIf { it.state == State.RUNNING } ?: return@update list
            upsert(list, old.copy(startDone = old.startDone + bytes))
        }
    }

    /** Marks anything still active for [id] as failed/cancelled (safety net when a transfer ends). */
    fun settle(id: UUID, cancelled: Boolean) {
        if (get(id)?.active == true) finish(id, if (cancelled) State.CANCELLED else State.FAILED)
    }

    fun clearFinished() = _list.update { list -> list.filter { it.active } }

    private fun upsert(list: List<Info>, info: Info): List<Info> {
        val i = list.indexOfFirst { it.id == info.id }
        val next = if (i >= 0) list.toMutableList().also { it[i] = info } else listOf(info) + list
        if (next.size <= KEEP) return next
        // Too many: drop the oldest finished entries (the list is newest-first).
        val out = next.toMutableList()
        var j = out.lastIndex
        while (out.size > KEEP && j >= 0) {
            if (!out[j].active) out.removeAt(j)
            j--
        }
        return out
    }

    /** Opens the app's Transfers screen, scrolled to [id]. */
    fun openIntent(context: Context, id: UUID): PendingIntent = PendingIntent.getActivity(
        context, id.hashCode(),
        Intent(context, MainActivity::class.java)
            .putExtra(MainActivity.EXTRA_TRANSFER, id.toString())
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )
}

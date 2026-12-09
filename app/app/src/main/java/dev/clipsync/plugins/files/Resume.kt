package dev.clipsync.plugins.files

import dev.clipsync.core.toHex
import org.json.JSONObject
import java.io.File
import java.security.MessageDigest

/** `files` v1 resume ids. See PROTOCOL-NOTES.md → "files v1 additions: resume". */
object ResumeKeys {
    private val VALID = Regex("^[0-9a-z-]{16,128}$")

    /** [key] if it's a well-formed resume key, else null. */
    fun valid(key: String?): String? = key?.takeIf { VALID.matches(it) }

    /**
     * A stable id for these exact bytes: where the file lives, its size and when it last changed.
     * Null without a trustworthy last-modified time, so that file just isn't resumable.
     */
    fun forFile(uri: String, size: Long, lastModified: Long?): String? {
        if (lastModified == null || lastModified <= 0 || size < 0) return null
        return sha32("android\n$uri\n$size\n$lastModified")
    }

    /** The same selection sent again. Null if any file isn't resumable. */
    fun forBatch(keys: List<String?>): String? {
        if (keys.isEmpty() || keys.any { it == null }) return null
        return sha32(keys.joinToString("\n"))
    }

    private fun sha32(text: String) = MessageDigest.getInstance("SHA-256").digest(text.toByteArray()).toHex().take(32)
}

/**
 * What lets an interrupted incoming transfer continue: partial files kept after a dropped
 * connection, and notes on unfinished batches (the folders they made, the files that finished).
 * App-private. Entries untouched for [MAX_AGE_MS] are dropped. Nothing else is kept: no history.
 * Keys are (peer device id, resume key), so another peer can never continue a partial.
 */
class ResumeStore(private val file: File, private val now: () -> Long = System::currentTimeMillis) {
    class Partial(val uri: String, val size: Long, var touched: Long)
    class Finished(val uri: String, val path: String, val size: Long, val sha256: String)
    class BatchNote(
        /** Offered top-level folder → the folder it was saved under ("Photos" → "Photos (1)"). */
        val folders: MutableMap<String, String> = LinkedHashMap(),
        /** Resume key → a file of the batch that was received in full. */
        val files: MutableMap<String, Finished> = LinkedHashMap(),
        var touched: Long = 0,
    )

    private val partials = HashMap<String, Partial>()
    private val batches = HashMap<String, BatchNote>()

    init {
        load()
    }

    @Synchronized fun partial(peerId: String, key: String): Partial? = partials[id(peerId, key)]

    @Synchronized fun putPartial(peerId: String, key: String, uri: String, size: Long) {
        partials[id(peerId, key)] = Partial(uri, size, now())
        save()
    }

    @Synchronized fun touchPartial(peerId: String, key: String) {
        partials[id(peerId, key)]?.let { it.touched = now(); save() }
    }

    @Synchronized fun removePartial(peerId: String, key: String) {
        if (partials.remove(id(peerId, key)) != null) save()
    }

    /** A copy of the note, or null. */
    @Synchronized fun batch(peerId: String, key: String): BatchNote? =
        batches[id(peerId, key)]?.let { BatchNote(LinkedHashMap(it.folders), LinkedHashMap(it.files), it.touched) }

    @Synchronized fun touchBatch(peerId: String, key: String) {
        batches[id(peerId, key)]?.let { it.touched = now(); save() }
    }

    @Synchronized fun putFolder(peerId: String, batchKey: String, offered: String, savedAs: String) {
        note(peerId, batchKey).folders[offered] = savedAs
        save()
    }

    @Synchronized fun putFinished(peerId: String, batchKey: String, resumeKey: String, finished: Finished) {
        note(peerId, batchKey).files[resumeKey] = finished
        save()
    }

    @Synchronized fun forgetFinished(peerId: String, batchKey: String, resumeKey: String) {
        batches[id(peerId, batchKey)]?.let { if (it.files.remove(resumeKey) != null) save() }
    }

    @Synchronized fun removeBatch(peerId: String, batchKey: String) {
        if (batches.remove(id(peerId, batchKey)) != null) save()
    }

    /**
     * Drops everything untouched for [MAX_AGE_MS]. Returns the URIs of the partial files dropped,
     * for the caller to delete. Finished files are never deleted, only forgotten.
     */
    @Synchronized fun expire(): List<String> {
        val cutoff = now() - MAX_AGE_MS
        val gone = partials.filterValues { it.touched < cutoff }
        gone.keys.forEach(partials::remove)
        val oldBatches = batches.filterValues { it.touched < cutoff }.keys
        oldBatches.forEach(batches::remove)
        if (gone.isNotEmpty() || oldBatches.isNotEmpty()) save()
        return gone.values.map { it.uri }
    }

    private fun note(peerId: String, key: String) =
        batches.getOrPut(id(peerId, key)) { BatchNote() }.also { it.touched = now() }

    private fun id(peerId: String, key: String) = "$peerId\n$key"

    private fun load() {
        val json = runCatching { JSONObject(file.readText()) }.getOrNull() ?: return
        json.optJSONObject("partials")?.let { p ->
            p.keys().forEach { k ->
                val o = p.getJSONObject(k)
                partials[k] = Partial(o.getString("uri"), o.getLong("size"), o.getLong("touched"))
            }
        }
        json.optJSONObject("batches")?.let { b ->
            b.keys().forEach { k ->
                val o = b.getJSONObject(k)
                val note = BatchNote(touched = o.getLong("touched"))
                o.optJSONObject("folders")?.let { f -> f.keys().forEach { note.folders[it] = f.getString(it) } }
                o.optJSONObject("files")?.let { f ->
                    f.keys().forEach {
                        val e = f.getJSONObject(it)
                        note.files[it] = Finished(e.getString("uri"), e.getString("path"), e.getLong("size"), e.getString("sha256"))
                    }
                }
                batches[k] = note
            }
        }
    }

    private fun save() {
        val p = JSONObject()
        partials.forEach { (k, v) -> p.put(k, JSONObject().put("uri", v.uri).put("size", v.size).put("touched", v.touched)) }
        val b = JSONObject()
        batches.forEach { (k, v) ->
            val files = JSONObject()
            v.files.forEach { (rk, f) ->
                files.put(rk, JSONObject().put("uri", f.uri).put("path", f.path).put("size", f.size).put("sha256", f.sha256))
            }
            b.put(k, JSONObject().put("touched", v.touched).put("folders", JSONObject(v.folders as Map<*, *>)).put("files", files))
        }
        val text = JSONObject().put("partials", p).put("batches", b).toString()
        runCatching {
            file.parentFile?.mkdirs()
            val tmp = File(file.path + ".tmp")
            tmp.writeText(text)
            if (!tmp.renameTo(file)) file.writeText(text)
        }
    }

    companion object {
        const val MAX_AGE_MS = 24 * 60 * 60 * 1000L
    }
}

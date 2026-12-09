package dev.clipsync.plugins.files

import org.json.JSONObject
import java.util.UUID

/**
 * `files` v1 batch (a shared folder, or several files at once). The same object rides on every
 * offer of the batch. See PROTOCOL-NOTES.md → "files v1 additions: folders and batches".
 */
data class Batch(val id: UUID, val name: String, val files: Int, val bytes: Long, val key: String? = null) {
    fun toJson(): JSONObject = JSONObject()
        .put("id", id.toString())
        .put("name", name)
        .put("files", files)
        .put("bytes", bytes)
        .also { json -> key?.let { json.put("key", it) } }

    companion object {
        const val MAX_FILES = 10_000
        /** A receiver forgets a batch this long after its last offer. */
        const val FORGET_MS = 5 * 60 * 1000L

        fun parse(json: JSONObject?): Batch? {
            json ?: return null
            val id = runCatching { UUID.fromString(json.optString("id")) }.getOrNull() ?: return null
            val files = json.optInt("files", -1)
            val bytes = json.optLong("bytes", -1)
            if (files <= 0 || bytes < 0) return null
            val name = BatchPaths.sanitizeComponent(json.optString("name")).ifEmpty { "Files" }
            return Batch(id, name, files, bytes, ResumeKeys.valid(json.optString("key").takeIf { json.has("key") }))
        }
    }
}

/** Pure helpers for batch paths, shared by sending and receiving (and unit-tested). */
object BatchPaths {
    /** Deepest folder level kept under the download folder; deeper folders are dropped. */
    const val MAX_DEPTH = 16

    /**
     * The folder components of an offered `path` (the last component is the file name, which comes
     * from `name`). Each is sanitized like a file name; empty, "." and ".." are dropped.
     */
    fun folders(path: String?): List<String> {
        if (path.isNullOrBlank()) return emptyList()
        return path.split('/', '\\')
            .dropLast(1)
            .map { it.trim() }
            .filter { it.isNotEmpty() && it != "." && it != ".." }
            .map(::sanitizeComponent)
            .filter { it.isNotEmpty() }
            .take(MAX_DEPTH)
    }

    /** Like [DownloadsWriter.sanitizeName], but returns "" instead of a placeholder. */
    fun sanitizeComponent(raw: String): String =
        raw.filter { it >= ' ' && it !in "<>:\"|?*/\\" }.trim().trimStart('.').take(200)

    /** "Photos" → "Photos (1)", "Photos (2)", … until [exists] says no. */
    fun unique(name: String, exists: (String) -> Boolean): String {
        if (!exists(name)) return name
        var n = 1
        while (n < 10_000) {
            val candidate = "$name ($n)"
            if (!exists(candidate)) return candidate
            n++
        }
        return "$name (${UUID.randomUUID().toString().take(8)})"
    }

    /** True for entries the sender skips: hidden names. */
    fun isHidden(name: String) = name.startsWith(".")

    /** Label for a multi-file batch without a folder. */
    fun itemsLabel(count: Int) = if (count == 1) "1 item" else "$count items"

    /** Where shared files sit, relative to the folder they all share. */
    class SharedTree(val root: String, val subfolders: List<List<String>>) {
        fun path(i: Int, name: String) = (listOf(root) + subfolders[i] + name).joinToString("/")
    }

    /** Last folders of a storage location that are never a folder the user chose ("…/emulated/0"). */
    private val STORAGE_ROOTS = setOf("0", "root", "storage", "emulated", "external", "external_files", "sdcard", "primary")

    /**
     * Shared files come as loose URIs even when a file manager expanded a whole folder. If they
     * sit in more than one folder (a folder with subfolders), keep that tree below the deepest
     * folder they all share. Null, so they travel loose, when they're all in one folder (a
     * Gallery selection), when any file's folder is unknown, or when they only share a storage root.
     * [dirs] are each file's folders from the storage root down.
     */
    fun sharedTree(dirs: List<List<String>?>): SharedTree? {
        if (dirs.size < 2 || dirs.any { it == null }) return null
        val clean = dirs.map { d -> d!!.map(::sanitizeComponent).filter { it.isNotEmpty() } }
        if (clean.distinct().size < 2) return null
        var common = 0
        while (clean.all { it.size > common && it[common] == clean[0][common] }) common++
        if (common == 0) return null
        val root = clean[0][common - 1]
        if (root.lowercase() in STORAGE_ROOTS) return null
        return SharedTree(root, clean.map { it.drop(common) })
    }
}

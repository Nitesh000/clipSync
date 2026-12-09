package dev.clipsync.plugins.files

import android.content.ActivityNotFoundException
import android.app.DownloadManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.provider.MediaStore

/** A file found inside a folder the user picked (Storage Access Framework tree). */
/** [lastModified] is ms since the epoch, or null if the provider doesn't say. */
class FolderEntry(val uri: Uri, val name: String, val path: String, val size: Long, val mime: String, val lastModified: Long?)

class FolderContents(val name: String, val files: List<FolderEntry>) {
    val bytes: Long get() = files.sumOf { it.size }
}

class TooManyFilesException : Exception()

/**
 * Walks a picked folder with DocumentsContract queries (one query per folder; much cheaper than
 * DocumentFile, which queries once per child). Sorted by name, hidden entries skipped, empty
 * folders yield nothing. Symbolic links don't exist in SAF trees.
 */
object FolderWalker {
    private val COLUMNS = arrayOf(
        Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE, Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED,
    )

    /** Throws [TooManyFilesException] past [limit] files. */
    fun walk(context: Context, treeUri: Uri, limit: Int = Batch.MAX_FILES): FolderContents {
        val rootId = DocumentsContract.getTreeDocumentId(treeUri)
        val rootName = displayName(context, DocumentsContract.buildDocumentUriUsingTree(treeUri, rootId))
            ?.let(BatchPaths::sanitizeComponent)?.ifEmpty { null }
            ?: rootId.substringAfterLast(':').substringAfterLast('/').let(BatchPaths::sanitizeComponent).ifEmpty { "Folder" }
        val out = ArrayList<FolderEntry>()
        fun visit(docId: String, prefix: String) {
            val children = ArrayList<Array<Any?>>()
            context.contentResolver.query(DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, docId), COLUMNS, null, null, null)?.use { c ->
                while (c.moveToNext()) {
                    children += arrayOf(c.getString(0), c.getString(1), c.getString(2), if (c.isNull(3)) -1L else c.getLong(3), if (c.isNull(4)) null else c.getLong(4))
                }
            }
            children.sortWith(compareBy(String.CASE_INSENSITIVE_ORDER) { it[1] as String? ?: "" })
            for (child in children) {
                val id = child[0] as String? ?: continue
                val rawName = child[1] as String? ?: continue
                if (BatchPaths.isHidden(rawName)) continue
                val name = BatchPaths.sanitizeComponent(rawName)
                if (name.isEmpty()) continue
                val mime = child[2] as String?
                if (mime == Document.MIME_TYPE_DIR) {
                    visit(id, "$prefix/$name")
                } else {
                    if (out.size >= limit) throw TooManyFilesException()
                    out += FolderEntry(
                        DocumentsContract.buildDocumentUriUsingTree(treeUri, id), name, "$prefix/$name",
                        (child[3] as Long).coerceAtLeast(0), DownloadsWriter.guessMime(name, mime), child[4] as Long?,
                    )
                }
            }
        }
        visit(rootId, rootName)
        return FolderContents(rootName, out)
    }

    private fun displayName(context: Context, uri: Uri): String? = runCatching {
        context.contentResolver.query(uri, arrayOf(Document.COLUMN_DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) c.getString(0) else null
        }
    }.getOrNull()
}

/** Which folder a shared file lives in, when its URI says so. */
object SharedFolders {
    private const val EXTERNAL_STORAGE = "com.android.externalstorage.documents"

    /** Folders from the storage root down, or null when the URI doesn't tell. */
    fun of(context: Context, uri: Uri): List<String>? = runCatching {
        when {
            // "primary:DCIM/Trip/IMG_1.jpg" (Files app, and the in-app picker).
            uri.authority == EXTERNAL_STORAGE && DocumentsContract.isDocumentUri(context, uri) ->
                DocumentsContract.getDocumentId(uri).substringAfter(':').split('/').dropLast(1)
            // Photos and videos shared through MediaStore: RELATIVE_PATH is "DCIM/Trip/".
            uri.authority == MediaStore.AUTHORITY ->
                context.contentResolver.query(uri, arrayOf(MediaStore.MediaColumns.RELATIVE_PATH), null, null, null)?.use { c ->
                    if (c.moveToFirst() && !c.isNull(0)) c.getString(0).split('/').filter { it.isNotEmpty() } else null
                }
            // Other document providers use opaque ids ("msf:42").
            DocumentsContract.isDocumentUri(context, uri) -> null
            // File managers' FileProviders mirror the real path: ".../root/storage/emulated/0/DCIM/Trip/IMG_1.jpg".
            else -> uri.pathSegments.dropLast(1).takeIf { it.size >= 2 }
        }
    }.getOrNull()
}

/** Opening a received folder. Android has no standard "show this folder" intent, so this tries the Files app, then Downloads. */
object FolderOpener {
    private const val EXTERNAL_STORAGE = "com.android.externalstorage.documents"

    /** [relativePath] like "Download/Photos (1)", or null for the Downloads list. */
    fun intent(context: Context, relativePath: String?): Intent {
        if (relativePath != null) {
            val uri = DocumentsContract.buildDocumentUri(EXTERNAL_STORAGE, "primary:$relativePath")
            val view = Intent(Intent.ACTION_VIEW).setDataAndType(uri, Document.MIME_TYPE_DIR)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
            if (view.resolveActivity(context.packageManager) != null) return view
        }
        return Intent(DownloadManager.ACTION_VIEW_DOWNLOADS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }

    fun open(context: Context, relativePath: String?): Boolean = try {
        context.startActivity(intent(context, relativePath))
        true
    } catch (_: ActivityNotFoundException) {
        false
    }
}

package dev.clipsync.plugins.files

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Environment
import android.provider.MediaStore
import android.webkit.MimeTypeMap
import android.os.ParcelFileDescriptor
import java.io.BufferedOutputStream
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.security.MessageDigest
import java.io.IOException
import java.io.OutputStream

/**
 * Writes a received file into Downloads through MediaStore (no storage permission needed).
 * The entry stays IS_PENDING=1, invisible to other apps, until [commit].
 */
class DownloadsWriter private constructor(
    val context: Context,
    val uri: Uri,
    private val out: OutputStream,
    /** Bytes already in the file when this writer opened it (a resumed partial), else 0. */
    val startAt: Long = 0,
) {
    fun write(data: ByteArray) = out.write(data)

    /** Stops writing but keeps the (still pending, invisible) partial file, so it can be resumed. */
    fun keep() {
        runCatching { out.close() }
    }

    fun commit() {
        out.close()
        val values = ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }
        context.contentResolver.update(uri, values, null, null)
    }

    fun abort() {
        runCatching { out.close() }
        runCatching { context.contentResolver.delete(uri, null, null) }
    }

    companion object {
        private const val BUFFER = 1024 * 1024

        @Throws(IOException::class)
        fun create(context: Context, name: String, mime: String, folders: List<String> = emptyList()): DownloadsWriter {
            val values = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, name)
                put(MediaStore.Downloads.MIME_TYPE, mime)
                // MediaStore creates missing folders and renames clashes to "name (1).ext" itself.
                put(MediaStore.Downloads.RELATIVE_PATH, relativePath(folders))
                put(MediaStore.Downloads.IS_PENDING, 1)
            }
            val resolver = context.contentResolver
            val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                ?: throw IOException("Couldn't create file in Downloads")
            val stream = try {
                resolver.openOutputStream(uri, "w") ?: throw IOException("Couldn't open file")
            } catch (e: Exception) {
                resolver.delete(uri, null, null)
                throw e
            }
            // Large buffer: MediaStore files sit behind FUSE, where small writes are expensive.
            return DownloadsWriter(context, uri, BufferedOutputStream(stream, BUFFER))
        }

        /**
         * Reopens a kept partial to continue it: feeds its bytes into [digest] (to restart the running
         * checksum), cuts anything past [size], and positions at the end. Throws if it's gone.
         */
        @Throws(IOException::class)
        fun resume(context: Context, uri: Uri, size: Long, digest: MessageDigest): DownloadsWriter {
            val pfd = context.contentResolver.openFileDescriptor(uri, "rw") ?: throw IOException("Couldn't open partial file")
            try {
                // Same descriptor, two views: one channel can't both read and truncate.
                val reader = FileInputStream(pfd.fileDescriptor).channel
                val channel = FileOutputStream(pfd.fileDescriptor).channel
                val have = channel.size().coerceAtMost(size)
                if (channel.size() > have) channel.truncate(have)
                val buf = ByteBuffer.allocate(BUFFER)
                var pos = 0L
                while (pos < have) {
                    buf.clear().limit(minOf(BUFFER.toLong(), have - pos).toInt())
                    val n = reader.read(buf, pos)
                    if (n <= 0) throw IOException("Partial file is shorter than it says")
                    digest.update(buf.array(), 0, n)
                    pos += n
                }
                channel.position(have)
                // Shares the descriptor's position, so writes continue at the end.
                val stream = ParcelFileDescriptor.AutoCloseOutputStream(pfd)
                return DownloadsWriter(context, uri, BufferedOutputStream(stream, BUFFER), startAt = have)
            } catch (e: Exception) {
                pfd.close()
                throw e
            }
        }

        /** Size of a file we wrote (finished, or still pending), or -1 if it's gone. */
        fun sizeOf(context: Context, uri: Uri): Long = runCatching {
            context.contentResolver.openFileDescriptor(uri, "r")?.use { it.statSize } ?: -1L
        }.getOrDefault(-1L)

        /** Deletes a file we wrote (e.g. an expired partial). */
        fun delete(context: Context, uri: Uri) {
            runCatching { context.contentResolver.delete(uri, null, null) }
        }

        /** "Download" or "Download/Photos (1)/2024" (MediaStore's RELATIVE_PATH form). */
        fun relativePath(folders: List<String>): String =
            (listOf(Environment.DIRECTORY_DOWNLOADS) + folders).joinToString("/")

        /**
         * Whether Downloads already has an entry called [name]. Scoped storage still shows every
         * folder in shared storage, so a plain File check sees folders other apps made too.
         */
        @Suppress("DEPRECATION")
        fun existsInDownloads(name: String): Boolean =
            File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), name).exists()

        fun sanitizeName(raw: String): String {
            val base = raw.substringAfterLast('/').substringAfterLast('\\')
                .filter { it >= ' ' && it !in "<>:\"|?*" }
                .trim().trimStart('.')
            return base.take(200).ifEmpty { "file" }
        }

        fun guessMime(name: String, declared: String?): String {
            if (!declared.isNullOrBlank() && declared.contains('/')) return declared
            val ext = name.substringAfterLast('.', "").lowercase()
            return MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext) ?: "application/octet-stream"
        }
    }
}

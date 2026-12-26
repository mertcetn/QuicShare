package io.github.mertcetn.quicshare

import android.content.ContentResolver
import android.net.Uri
import android.provider.OpenableColumns
import uniffi.quicshare_ffi.AndroidContentSource
import uniffi.quicshare_ffi.FfiException
import java.io.Closeable
import java.io.InputStream
import java.util.Locale

/**
 * Pure helper utilities for formatting sizes and sanitizing display names from content URIs.
 */
object UriFormatters {
    fun sanitizeFileName(raw: String?): String {
        val cleaned = raw
            ?.substringAfterLast('/')
            ?.substringAfterLast('\\')
            ?.trim()
            ?.filter { it.code >= 0x20 && it != '\u007f' }
            ?.take(200)
            .orEmpty()
        return if (cleaned.isEmpty() || cleaned == "." || cleaned == "..") {
            "shared-file"
        } else {
            cleaned
        }
    }

    fun formatBytes(bytes: Long): String {
        val b = bytes.coerceAtLeast(0).toDouble()
        return when {
            b >= 1024.0 * 1024.0 * 1024.0 -> String.format(Locale.US, "%.2f GiB", b / (1024.0 * 1024.0 * 1024.0))
            b >= 1024.0 * 1024.0 -> String.format(Locale.US, "%.2f MiB", b / (1024.0 * 1024.0))
            b >= 1024.0 -> String.format(Locale.US, "%.1f KiB", b / 1024.0)
            else -> "$bytes B"
        }
    }
}

data class ResolvedContentMeta(
    val uri: Uri,
    val displayName: String,
    val sizeBytes: Long,
)

/**
 * Streams an Android `content://` URI to Rust over UniFFI in bounded chunks without ever
 * copying the entire file into memory.
 */
class ContentUriStreamSource(
    private val resolver: ContentResolver,
    private val uri: Uri,
) : AndroidContentSource, Closeable {

    private var stream: InputStream? = null

    @Synchronized
    override fun reset() {
        close()
        stream = resolver.openInputStream(uri)
            ?: throw FfiException.Storage("Could not open input stream for $uri")
    }

    @Synchronized
    override fun readChunk(maxBytes: UInt): ByteArray {
        val active = stream ?: run {
            reset()
            stream!!
        }
        val cap = maxBytes.toInt().coerceIn(1, 1024 * 1024)
        val buf = ByteArray(cap)
        val read = try {
            active.read(buf)
        } catch (e: Exception) {
            throw FfiException.Storage(e.message ?: "stream read failed")
        }
        if (read <= 0) {
            return ByteArray(0)
        }
        return if (read == buf.size) buf else buf.copyOf(read)
    }

    @Synchronized
    override fun close() {
        try {
            stream?.close()
        } catch (_: Exception) {
        }
        stream = null
    }

    companion object {
        fun resolveMeta(resolver: ContentResolver, uri: Uri): ResolvedContentMeta? {
            var name: String? = null
            var size: Long = -1L
            resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)
                ?.use { cursor ->
                    if (cursor.moveToFirst()) {
                        val nameIdx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                        val sizeIdx = cursor.getColumnIndex(OpenableColumns.SIZE)
                        if (nameIdx >= 0 && !cursor.isNull(nameIdx)) {
                            name = cursor.getString(nameIdx)
                        }
                        if (sizeIdx >= 0 && !cursor.isNull(sizeIdx)) {
                            size = cursor.getLong(sizeIdx)
                        }
                    }
                }
            if (size < 0L) {
                // Fall back to AssetFileDescriptor length when OpenableColumns.SIZE is null.
                size = resolver.openAssetFileDescriptor(uri, "r")?.use { it.length } ?: -1L
            }
            if (size < 0L) return null
            return ResolvedContentMeta(
                uri = uri,
                displayName = UriFormatters.sanitizeFileName(name),
                sizeBytes = size,
            )
        }
    }
}

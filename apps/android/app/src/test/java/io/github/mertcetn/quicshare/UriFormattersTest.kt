package io.github.mertcetn.quicshare

import org.junit.Assert.assertEquals
import org.junit.Test

class UriFormattersTest {

    @Test
    fun sanitizeFileNameStripsPathsAndControlChars() {
        assertEquals("photo.jpg", UriFormatters.sanitizeFileName("../dir/photo.jpg"))
        assertEquals("doc.pdf", UriFormatters.sanitizeFileName("C:\\temp\\doc.pdf"))
        assertEquals("shared-file", UriFormatters.sanitizeFileName(".."))
        assertEquals("shared-file", UriFormatters.sanitizeFileName(""))
        assertEquals("ab.txt", UriFormatters.sanitizeFileName("a\nb.txt"))
    }

    @Test
    fun formatBytesScalesUnits() {
        assertEquals("512 B", UriFormatters.formatBytes(512))
        assertEquals("2.0 KiB", UriFormatters.formatBytes(2048))
        assertEquals("5.00 MiB", UriFormatters.formatBytes(5L * 1024 * 1024))
    }
}

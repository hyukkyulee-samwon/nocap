package com.nocap.mobile

import com.nocap.mobile.ui.PairedHttp
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.util.zip.GZIPInputStream
import java.util.zip.GZIPOutputStream
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class PairedHttpTest {
    private val direct = "http://100.64.1.2:4748"
    private val domain = "https://mac.example.com"
    private val tunnel = "https://new-one.trycloudflare.com"
    private val deadTunnel = "https://old-one.trycloudflare.com"
    /** What the network security config allows. */
    private val tlsOnly = { url: String -> url.startsWith("https://") }

    @Test fun theLiveConnectionsAddressComesBeforeEveryOther() {
        assertEquals(domain, PairedHttp.endpoint(domain, listOf(tunnel, domain), listOf(deadTunnel, domain), tlsOnly))
        assertEquals(tunnel, PairedHttp.endpoint(tunnel, emptyList(), listOf(domain), tlsOnly))
        assertEquals(direct, PairedHttp.endpoint(direct, listOf(tunnel), listOf(deadTunnel)) { true })
    }

    @Test fun aLiveAddressAndroidBlocksFallsBackToOneTheMacAdvertises() {
        assertEquals(tunnel, PairedHttp.endpoint(direct, listOf(direct, tunnel), listOf(deadTunnel, direct), tlsOnly))
    }

    @Test fun aQuickTunnelTheMacNoLongerAdvertisesIsNotWaitedFor() {
        assertNull(PairedHttp.endpoint(direct, listOf(direct), listOf(deadTunnel, direct), tlsOnly))
        assertEquals(domain, PairedHttp.endpoint(direct, listOf(direct), listOf(deadTunnel, domain), tlsOnly))
    }

    @Test fun withoutWordFromTheMacTheStoredAddressesAreTriedInOrder() {
        assertEquals(deadTunnel, PairedHttp.endpoint(null, emptyList(), listOf(direct, deadTunnel, domain), tlsOnly))
        assertNull(PairedHttp.endpoint(null, emptyList(), listOf(direct), tlsOnly))
        assertNull(PairedHttp.endpoint("https://user@host/path?x", listOf("nonsense"), emptyList(), tlsOnly))
    }

    @Test fun aBodyIsReadWholeUpToTheLimitAndRefusedPastIt() {
        assertEquals("", PairedHttp.readBody(null))
        assertEquals("", PairedHttp.readBody(ByteArrayInputStream(ByteArray(0))))
        val limit = 40_000
        assertEquals(limit, PairedHttp.readBody(ByteArrayInputStream(ByteArray(limit) { 'a'.code.toByte() }), limit).length)
        assertThrows(IOException::class.java) {
            PairedHttp.readBody(ByteArrayInputStream(ByteArray(limit + 1) { 'a'.code.toByte() }), limit)
        }
    }

    @Test fun aCharacterSplitBetweenTwoReadsStaysWhole() {
        val text = "한국어 🙂 ".repeat(200)
        val oneByteAtATime = object : InputStream() {
            private val source = ByteArrayInputStream(text.toByteArray())
            override fun read() = source.read()
            override fun read(buffer: ByteArray, offset: Int, length: Int) = source.read(buffer, offset, minOf(length, 1))
        }
        assertEquals(text, PairedHttp.readBody(oneByteAtATime))
    }

    @Test fun aSmallGzipBodyThatUnpacksToALotStopsAtTheLimit() {
        val packed = ByteArrayOutputStream().also { out ->
            GZIPOutputStream(out).use { zip -> repeat(64) { zip.write(ByteArray(1024 * 1024)) } }
        }.toByteArray()
        assertTrue(packed.size < 100_000)
        var unpacked = 0L
        var closed = false
        val counting = object : GZIPInputStream(ByteArrayInputStream(packed)) {
            override fun read(buffer: ByteArray, offset: Int, length: Int) =
                super.read(buffer, offset, length).also { if (it > 0) unpacked += it }

            override fun close() {
                closed = true
                super.close()
            }
        }
        assertThrows(IOException::class.java) { PairedHttp.readBody(counting) }
        assertTrue("read $unpacked", unpacked <= PairedHttp.MAX_BODY_BYTES + 16 * 1024)
        assertTrue(closed)
    }
}

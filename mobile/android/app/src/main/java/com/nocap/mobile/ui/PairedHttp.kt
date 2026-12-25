package com.nocap.mobile.ui

import com.nocap.mobile.core.PairingUriParser
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream

/** Where the requests this app sends itself (rather than through the native core) go, and how much of an answer they read. */
internal object PairedHttp {
    /** The same limit as the native core's. It counts decompressed bytes, so a small gzip body cannot fill the memory. */
    const val MAX_BODY_BYTES = 4 * 1024 * 1024

    /**
     * The address to use for the Mac, or null when none of them is [reachable] for this app. The one the live
     * connection runs over is known to answer, so it comes first. Then those the Mac advertises on that connection,
     * then the stored ones, leaving out quick tunnels it no longer advertises: their hosts are gone for good.
     */
    fun endpoint(live: String?, advertised: List<String>, stored: List<String>, reachable: (String) -> Boolean): String? {
        val offered = advertised.mapNotNull(PairingUriParser::validEndpointOrNull)
        val older = stored.mapNotNull(PairingUriParser::validEndpointOrNull)
            .filter { offered.isEmpty() || !PairingUriParser.isQuickTunnel(it) }
        return (listOfNotNull(PairingUriParser.validEndpointOrNull(live)) + offered + older).firstOrNull(reachable)
    }

    /** Reads [stream] as UTF-8 text. Fails instead of returning a part when it holds more than [maxBytes]. */
    fun readBody(stream: InputStream?, maxBytes: Int = MAX_BODY_BYTES): String {
        if (stream == null) return ""
        return stream.use {
            val out = ByteArrayOutputStream()
            val buffer = ByteArray(16 * 1024)
            while (true) {
                val read = it.read(buffer)
                if (read < 0) break
                if (read > maxBytes - out.size()) throw IOException("Response larger than $maxBytes bytes")
                out.write(buffer, 0, read)
            }
            out.toString(Charsets.UTF_8.name())
        }
    }
}

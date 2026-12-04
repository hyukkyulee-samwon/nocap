package com.nocap.mobile.core

import java.net.InetAddress
import java.net.URI
import java.net.URLDecoder

class PairingInvite(val endpoint: String, val code: String)

object PairingUriParser {
    fun parse(value: String): PairingInvite {
        val uri = parseUri(value, "Malformed pairing link")
        require(uri.scheme.equals("nocap", true) && uri.rawAuthority.equals("pair", true) &&
            uri.rawPath.orEmpty() in setOf("", "/") && uri.rawFragment == null
        ) { "Expected a nocap://pair link" }
        val fields = mutableMapOf<String, String>()
        for (pair in uri.rawQuery.orEmpty().split('&')) {
            val parts = pair.split('=', limit = 2)
            require(parts.size == 2) { "Pairing link is missing parameters" }
            val key = decode(parts[0])
            require(fields.put(key, decode(parts[1])) == null) { "Duplicate pairing parameter" }
        }
        require(fields["v"] == "1") { "Unsupported pairing link version" }
        val endpoint = validateEndpoint(fields["endpoint"].orEmpty())
        val code = fields["code"].orEmpty()
        require(code.isNotBlank()) { "Pairing link is missing its code" }
        return PairingInvite(endpoint, code)
    }

    fun validateEndpoint(value: String): String {
        val clean = value.trim()
        val uri = parseUri(clean, "Invalid Mac endpoint")
        val host = uri.host?.lowercase()
        require(!host.isNullOrBlank() && uri.rawUserInfo == null && uri.rawQuery == null &&
            uri.rawFragment == null && uri.port <= 65535
        ) { "Enter an endpoint with a host and no account information, query or fragment" }
        when (uri.scheme?.lowercase()) {
            "https" -> Unit
            "http" -> require(isPrivateTransportHost(host)) {
                "HTTP requires a Tailscale IP, loopback or the Android emulator host"
            }
            else -> throw IllegalArgumentException("The endpoint must start with https:// or http://")
        }
        return clean.trimEnd('/')
    }

    private fun isPrivateTransportHost(host: String): Boolean {
        if (host == "localhost" || host == "10.0.2.2") return true
        if (host.startsWith('[') && '%' !in host) {
            // A bracketed IPv6 literal can be parsed without a DNS lookup.
            return runCatching { InetAddress.getByName(host).isLoopbackAddress }.getOrDefault(false)
        }
        val octets = host.split('.').map { part ->
            val n = part.toIntOrNull() ?: return false
            if (n !in 0..255 || part != n.toString()) return false
            n
        }
        return octets.size == 4 && (octets[0] == 127 || (octets[0] == 100 && octets[1] in 64..127))
    }

    private fun decode(value: String) = URLDecoder.decode(value, Charsets.UTF_8.name())

    private fun parseUri(value: String, error: String): URI =
        try { URI(value.trim()) } catch (_: java.net.URISyntaxException) {
            throw IllegalArgumentException(error)
        }
}

package com.nocap.mobile.core

import java.net.InetAddress
import java.net.URI
import java.net.URLDecoder
import java.security.MessageDigest

class PairingInvite(
    val endpoint: String,
    val code: String,
    val alternateEndpoints: List<String> = emptyList(),
    val uriHash: String? = null,
)

/** Why a link or endpoint was rejected, so the UI can explain it in the user's language. */
enum class PairingProblem {
    MalformedLink, NotPairingLink, MissingParameters, DuplicateParameter, UnsupportedVersion,
    MissingCode, InvalidEndpoint, EndpointShape, InsecureEndpoint, EndpointScheme,
}

class PairingFormatException(val problem: PairingProblem, message: String) : IllegalArgumentException(message)

private inline fun demand(condition: Boolean, problem: PairingProblem, message: () -> String) {
    if (!condition) throw PairingFormatException(problem, message())
}

object PairingUriParser {
    internal fun digest(value: String) = MessageDigest.getInstance("SHA-256")
        .digest(value.trim().toByteArray(Charsets.UTF_8))
        .joinToString("") { "%02x".format(it) }

    fun parse(value: String): PairingInvite {
        val uri = parseUri(value, PairingProblem.MalformedLink, "Malformed pairing link")
        demand(uri.scheme.equals("nocap", true) && uri.rawAuthority.equals("pair", true) &&
            uri.rawPath.orEmpty() in setOf("", "/") && uri.rawFragment == null, PairingProblem.NotPairingLink
        ) { "Expected a nocap://pair link" }
        val fields = mutableMapOf<String, String>()
        for (pair in uri.rawQuery.orEmpty().split('&')) {
            val parts = pair.split('=', limit = 2)
            demand(parts.size == 2, PairingProblem.MissingParameters) { "Pairing link is missing parameters" }
            val key = decode(parts[0])
            demand(fields.put(key, decode(parts[1])) == null, PairingProblem.DuplicateParameter) { "Duplicate pairing parameter" }
        }
        demand(fields["v"] == "1", PairingProblem.UnsupportedVersion) { "Unsupported pairing link version" }
        val endpoint = validateEndpoint(fields["endpoint"].orEmpty())
        val code = fields["code"].orEmpty()
        demand(code.isNotBlank(), PairingProblem.MissingCode) { "Pairing link is missing its code" }
        val alternates = fields["alt"].orEmpty().split(',')
            .filterNot(String::isBlank)
            .mapNotNull(::validEndpointOrNull)
            .filterNot { it == endpoint }
            .distinct()
        return PairingInvite(endpoint, code, alternates, digest(value))
    }

    fun validateEndpoint(value: String): String {
        val clean = value.trim()
        val uri = parseUri(clean, PairingProblem.InvalidEndpoint, "Invalid Mac endpoint")
        val host = uri.host?.lowercase()
        demand(!host.isNullOrBlank() && uri.rawUserInfo == null && uri.rawQuery == null &&
            uri.rawFragment == null && uri.port <= 65535, PairingProblem.EndpointShape
        ) { "Enter an endpoint with a host and no account information, query or fragment" }
        when (uri.scheme?.lowercase()) {
            "https" -> Unit
            "http" -> demand(isPrivateTransportHost(host!!), PairingProblem.InsecureEndpoint) {
                "HTTP requires a Tailscale IP, loopback or the Android emulator host"
            }
            else -> throw PairingFormatException(PairingProblem.EndpointScheme, "The endpoint must start with https:// or http://")
        }
        return clean.trimEnd('/')
    }

    internal fun validEndpointOrNull(value: String?): String? = try {
        value?.let(::validateEndpoint)
    } catch (_: PairingFormatException) {
        null
    }

    internal fun isTailscaleEndpoint(endpoint: String): Boolean {
        val host = validEndpointOrNull(endpoint)?.let { URI(it).host.lowercase().trimEnd('.') } ?: return false
        return host.endsWith(".ts.net") || isPrivateIpv4(host, allowLoopback = false)
    }

    /** A temporary Cloudflare address. The Mac gets another one every time it opens a tunnel. */
    internal fun isQuickTunnel(endpoint: String): Boolean =
        validEndpointOrNull(endpoint)?.let { URI(it).host.endsWith(".trycloudflare.com", ignoreCase = true) } == true

    private fun isPrivateTransportHost(host: String): Boolean {
        if (host == "localhost" || host == "10.0.2.2") return true
        if (host.startsWith('[') && '%' !in host) {
            // A bracketed IPv6 literal can be parsed without a DNS lookup.
            return runCatching { InetAddress.getByName(host).isLoopbackAddress }.getOrDefault(false)
        }
        return isPrivateIpv4(host, allowLoopback = true)
    }

    private fun isPrivateIpv4(host: String, allowLoopback: Boolean): Boolean {
        val octets = host.split('.').map { part ->
            val n = part.toIntOrNull() ?: return false
            if (n !in 0..255 || part != n.toString()) return false
            n
        }
        return octets.size == 4 && ((allowLoopback && octets[0] == 127) || (octets[0] == 100 && octets[1] in 64..127))
    }

    private fun decode(value: String) = try {
        URLDecoder.decode(value, Charsets.UTF_8.name())
    } catch (_: IllegalArgumentException) {
        throw PairingFormatException(PairingProblem.MalformedLink, "Malformed pairing link")
    }

    private fun parseUri(value: String, problem: PairingProblem, error: String): URI =
        try { URI(value.trim()) } catch (_: java.net.URISyntaxException) {
            throw PairingFormatException(problem, error)
        }
}

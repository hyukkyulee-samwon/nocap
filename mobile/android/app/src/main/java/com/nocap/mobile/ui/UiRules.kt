package com.nocap.mobile.ui

import com.nocap.mobile.core.Provider

/** Presentation rules with no Android dependencies, kept apart so they can be unit tested. */
internal object SettingsRules {
    // Values that remove a safety check. They are tinted as dangerous and need a confirmation to enter.
    private val dangerous = setOf("danger-full-access", "never", "bypassPermissions", "dontAsk")

    fun isDangerous(value: String?, provider: Provider? = null): Boolean =
        value in dangerous || (provider == Provider.Antigravity && value == "auto")

    /** Last-resort label for a value the app has no name for: "some-new_mode" becomes "Some new mode". */
    fun prettify(slug: String): String {
        val words = slug.replace(Regex("([a-z0-9])([A-Z])"), "$1 $2").replace('-', ' ').replace('_', ' ').trim()
        return words.lowercase().replaceFirstChar { it.uppercase() }.ifEmpty { slug }
    }

    private val claudeModels = mapOf(
        "claude-fable-5-2" to "Fable 5.2", "claude-opus-5-5" to "Opus 5.5", "claude-sonnet-5-5" to "Sonnet 5.5",
        "claude-haiku-5-5" to "Haiku 5.5", "fable" to "Fable", "opus" to "Opus", "sonnet" to "Sonnet", "haiku" to "Haiku",
    )

    fun modelName(id: String, advertised: Map<String, String>): String = advertised[id] ?: claudeModels[id] ?: id
}

internal object IdentityMask {
    /** Hides most of an e-mail address. Labels that are not addresses are returned unchanged. */
    fun mask(label: String): String {
        val at = label.lastIndexOf('@')
        if (at <= 0 || at == label.lastIndex || label.any { it.isWhitespace() }) return label
        val local = label.substring(0, at)
        val domain = label.substring(at + 1)
        val dot = domain.lastIndexOf('.')
        val host = if (dot > 0) domain.substring(0, dot) else domain
        val suffix = if (dot > 0) domain.substring(dot) else ""
        return local.take(2) + "•••@" + host.take(1) + "•••" + suffix
    }
}

internal enum class DiffLine { Header, Hunk, Added, Removed, Context }

internal class DiffSummary(val kinds: List<DiffLine>, val files: List<String>, val added: Int, val removed: Int) {
    val changed get() = added + removed
}

internal object DiffRules {
    private val gitHeader = Regex("^diff --git a/(.+) b/(.+)$")

    private fun path(line: String): String? = line.drop(4).substringBefore('\t').trim()
        .removePrefix("a/").removePrefix("b/").takeIf { it.isNotEmpty() && it != "/dev/null" && it != "dev/null" }

    /**
     * Classifies each line of a unified diff. `---`/`+++` only count as file
     * headers outside a hunk's line budget, so a removed line whose content
     * starts with "-- " is still a removal.
     */
    fun summarize(diff: String): DiffSummary {
        val lines = diff.split('\n')
        val kinds = ArrayList<DiffLine>(lines.size)
        val files = LinkedHashSet<String>()
        var added = 0
        var removed = 0
        var oldLeft = 0
        var newLeft = 0
        var sawHunk = false
        for ((index, line) in lines.withIndex()) {
            val inHunk = oldLeft > 0 || newLeft > 0
            kinds += when {
                line.startsWith("@@") -> {
                    val counts = Regex("^@@ -\\d+(?:,(\\d+))? \\+\\d+(?:,(\\d+))? @@").find(line)
                    oldLeft = counts?.groupValues?.get(1)?.toIntOrNull() ?: if (counts != null) 1 else 0
                    newLeft = counts?.groupValues?.get(2)?.toIntOrNull() ?: if (counts != null) 1 else 0
                    sawHunk = true
                    DiffLine.Hunk
                }
                !inHunk && line.startsWith("diff --git") -> {
                    gitHeader.find(line)?.let { files += it.groupValues[2] }
                    DiffLine.Header
                }
                !inHunk && (line.startsWith("--- ") || line == "---") &&
                    (lines.getOrNull(index + 1)?.startsWith("+++") == true || !sawHunk) -> {
                    DiffLine.Header
                }
                !inHunk && (line.startsWith("+++ ") || line == "+++") -> {
                    (path(line) ?: lines.getOrNull(index - 1)?.takeIf { it.startsWith("--- ") }?.let(::path))?.let { files += it }
                    DiffLine.Header
                }
                !inHunk && HEADER_PREFIXES.any { line.startsWith(it) } -> DiffLine.Header
                line.startsWith("+") -> {
                    added++
                    if (newLeft > 0) newLeft--
                    DiffLine.Added
                }
                line.startsWith("-") -> {
                    removed++
                    if (oldLeft > 0) oldLeft--
                    DiffLine.Removed
                }
                else -> {
                    if (!line.startsWith("\\")) {
                        if (oldLeft > 0) oldLeft--
                        if (newLeft > 0) newLeft--
                    }
                    DiffLine.Context
                }
            }
        }
        return DiffSummary(kinds, files.toList(), added, removed)
    }

    private val HEADER_PREFIXES = listOf(
        "index ", "new file mode", "deleted file mode", "old mode", "new mode", "similarity index",
        "rename from", "rename to", "Binary files", "*** Begin Patch", "*** End Patch", "*** Update File:",
        "*** Add File:", "*** Delete File:",
    )
}

internal object DeviceNames {
    private const val MAX = 40

    /**
     * A name a person would recognise in the Mac's device list. Prefers the name
     * the user gave the phone, then "Maker Model", and never returns a raw
     * emulator build string such as `sdk_gphone64_arm64`.
     */
    fun friendly(userName: String?, manufacturer: String?, model: String?): String {
        val named = userName?.trim().orEmpty()
        if (named.isNotEmpty() && !isBuildString(named)) return named.take(MAX)
        val device = model?.trim().orEmpty()
        if (device.isEmpty()) return "Android"
        if (isBuildString(device)) return "Android Emulator"
        val maker = manufacturer?.trim().orEmpty().takeUnless { it.isEmpty() || it.equals("unknown", true) }
            ?.replaceFirstChar { it.uppercase() }
        val full = if (maker == null || device.startsWith(maker, ignoreCase = true)) device else "$maker $device"
        return full.take(MAX).trim()
    }

    private fun isBuildString(value: String) =
        value.startsWith("sdk_", true) || value.contains("gphone", true) || value.contains("emulator", true) ||
            value.startsWith("Android SDK built for", true)
}

package com.nocap.mobile.ui

import com.nocap.mobile.core.AttachmentRules
import com.nocap.mobile.core.ChatItem
import java.net.URLDecoder
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** Contains only what the UI needs. The source path must never become a URL or a filesystem lookup on the phone. */
internal data class ViewedImage(val name: String, val attachmentId: String)

internal object ViewedImageRules {
    private val tools = setOf("view_image", "image_view", "viewImage", "imageView")
    private val extensions = setOf("png", "jpg", "jpeg", "gif", "webp")
    private val chatScope = Regex("""(live|codex)\.[A-Za-z0-9][A-Za-z0-9_.-]*""")
    private val preview = Regex("""preview1\.[0-9a-f]{64}\.(live|codex|claude|antigravity)\.[A-Za-z0-9][A-Za-z0-9_.-]*""")

    fun validId(id: String) = AttachmentRules.validId(id) && ".." !in id && preview.matches(id)

    private fun JsonObject?.field(key: String) = (this?.get(key) as? JsonPrimitive)?.takeIf { it.isString }?.content

    fun matches(item: ChatItem): Boolean {
        if (item.role != "assistant" && item.role != "tool") return false
        return when (item.kind) {
            "artifact" -> (item.metadata as? JsonObject).field("type") == "imageView" ||
                (item.toolName == "image_view" && item.title == "Viewed image")
            "tool_call" -> item.toolName in tools
            else -> false
        }
    }

    private fun source(item: ChatItem): String? {
        val metadata = item.metadata as? JsonObject
        if (item.kind == "artifact") return metadata.field("path") ?: item.text
        val args = metadata?.get("arguments") as? JsonObject
        return args.field("path") ?: args.field("file_path")
    }

    /** File URLs are decoded once for the caption only. Literal percentages in native filenames stay literal. */
    private fun name(src: String): String? {
        if (src.length > 4096 || src.toByteArray().size > 4096) return null
        val path = if (src.startsWith("file:///")) {
            if ('?' in src || '#' in src) return null
            try {
                URLDecoder.decode(src.removePrefix("file://").replace("+", "%2B"), "UTF-8")
            } catch (_: IllegalArgumentException) {
                return null
            }
        } else src
        if (!path.startsWith('/') || path.startsWith("//") || path.startsWith("/api/") || path.startsWith("/assets/") ||
            path.any(Char::isISOControl) || '\\' in path || path.split('/').any { it == "." || it == ".." } ||
            path.substringAfterLast('.').lowercase() !in extensions) return null
        return path.substringAfterLast('/')
    }

    fun resolve(item: ChatItem, scope: String?, privateMode: Boolean = false): ViewedImage? {
        if (privateMode || !matches(item) || scope == null || !chatScope.matches(scope)) return null
        if (item.status != null && item.status != "completed" && item.status != "success") return null
        val src = source(item) ?: return null
        val name = name(src) ?: return null
        val event = (item.metadata as? JsonObject).field(if (item.kind == "artifact") "id" else "call_id")
        val key = if (event.isNullOrBlank() || event.length > 512 || event.toByteArray().size > 512 || event.any(Char::isISOControl)) src else event + '\u0000' + src
        val id = MarkdownImageRules.digestId(key, scope)?.takeIf(::validId) ?: return null
        return ViewedImage(name, id)
    }
}

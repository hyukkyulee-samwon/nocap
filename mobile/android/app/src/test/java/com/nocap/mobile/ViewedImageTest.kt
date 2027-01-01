package com.nocap.mobile

import com.nocap.mobile.core.ChatItem
import com.nocap.mobile.ui.MobileTranscript
import com.nocap.mobile.ui.TranscriptRules
import com.nocap.mobile.ui.ViewedImageRules
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject
import org.junit.Assert.*
import org.junit.Test

class ViewedImageTest {
    private val path = "/tmp/폴더 이름/.capture/first.jpg"
    private val digest = "5e7a4236f479acb8c34b54c3f9fa83249e66f5691b7a3f86d43cbfdc3e428cba"
    private fun live(src: String = path) = ChatItem("image", "turn", "assistant", "artifact", text = "/wrong.png",
        status = "completed", metadata = buildJsonObject { put("type", "imageView"); put("path", src) }, timestamp = "")
    private fun saved(src: String = path, field: String = "path") = ChatItem("call", "turn", "tool", "tool_call",
        text = "result", toolName = "view_image", metadata = buildJsonObject { putJsonObject("arguments") { put(field, src) } }, timestamp = "")

    @Test fun exactUtf8DigestIsScopedToLiveOrArchivedConversation() {
        val fallback = live().copy(metadata = null, text = path, title = "Viewed image", toolName = "image_view")
        for (item in listOf(live(), fallback, saved(), saved(field = "file_path").copy(status = "success"))) {
            for (scope in listOf("live.thread-1", "codex.session_01")) {
                val image = requireNotNull(ViewedImageRules.resolve(item, scope))
                assertEquals("first.jpg", image.name)
                assertEquals("preview1.$digest.$scope", image.attachmentId)
                assertFalse(image.toString().contains("폴더"))
            }
        }
    }

    @Test fun repeatedPathsUseTheRecordedEventIdAndNullSeparator() {
        val artifact = live().copy(metadata = buildJsonObject { put("type", "imageView"); put("path", path); put("id", "one") })
        val call = saved().copy(metadata = buildJsonObject { putJsonObject("arguments") { put("path", path) }; put("call_id", "two") })
        assertEquals("preview1.7b18df40c6235e9a0a6b6b6d362b569e7920a278f64e9c3bec9a6fdd30add9c4.live.a", ViewedImageRules.resolve(artifact, "live.a")?.attachmentId)
        assertEquals("preview1.ca6374efbb939a0a0ca128d1b481107a8173d2a8e84a6e3cd11032a52a2cfd57.live.a", ViewedImageRules.resolve(call, "live.a")?.attachmentId)
    }

    @Test fun fileUrlsAreDecodedOnlyForDisplayAndNativePercentIsLiteral() {
        val url = "file:///tmp/%ED%95%9C%20%EA%B8%80%2520+x.png"
        val raw = "/tmp/한 글%20+x.png"
        val a = requireNotNull(ViewedImageRules.resolve(live(url), "live.t"))
        val b = requireNotNull(ViewedImageRules.resolve(live(raw), "live.t"))
        assertEquals("한 글%20+x.png", a.name)
        assertEquals(a.name, b.name)
        assertEquals("preview1.58b78f14965e46c797ad337aa0334f7afe236dd46900304be88651715bba400e.live.t", a.attachmentId)
        assertEquals("preview1.7377e1e7fb3d873bd67db560c427da357f2c8cf28ab5f5cff8fc05baf548e262.live.t", b.attachmentId)
    }

    @Test fun collapsedRowsNeverBuryAnImageAndPrivacyHidesItBeforeRendering() {
        val step = ChatItem("cmd", "turn", "assistant", "command", timestamp = "")
        for (image in listOf(live().copy(text = ""), saved())) {
            assertTrue(TranscriptRules.visible(image))
            val transcript = listOf(step, image, step.copy(id = "after"))
            val rows = MobileTranscript.rows(transcript)
            assertEquals(listOf(true, false, true), rows.map(MobileTranscript::isGroup))
            assertEquals(listOf("cmd", "after"), MobileTranscript.rows(transcript, true).single().map { it.id })
            assertNull(ViewedImageRules.resolve(image, "live.a", privateMode = true))
        }
    }

    @Test fun toolTextIsNotAPathAndOtherItemsCannotRequestImages() {
        for (item in listOf(saved().copy(text = path, metadata = null), saved().copy(toolName = "read"),
            live().copy(role = "user"), saved().copy(role = "system"), live().copy(kind = "message"),
            live().copy(metadata = null, title = "Report"), saved().copy(metadata = buildJsonObject {
                putJsonObject("arguments") { put("path", 123) }
            }))) assertNull(ViewedImageRules.resolve(item, "live.a"))
        for (status in listOf("pending", "failed", "in_progress", "inProgress", "declined", "cancelled", "unknown"))
            assertNull(ViewedImageRules.resolve(live().copy(status = status), "live.a"))
    }

    @Test fun scopesAndPathsRejectRawUrlsUnsafeFileUrlsAndUnexpectedTypes() {
        for (scope in listOf(null, "", "live.", "codex../id", "other.chat", "live.abc..def", "live.t?path=a", "live." + "x".repeat(120)))
            assertNull(ViewedImageRules.resolve(saved(), scope))
        for (src in listOf("https://example.test/a.png", "content://files/a.png", "//host/a.png", "file://host/a.png",
            "/tmp/../a.png", "file:///tmp/%2e%2e/a.png", "file:///tmp/%00a.png", "file:///tmp/bad%xy.png",
            "/tmp/test.svg", "/api/file.png", "/assets/test.png", "a.jpg", "/a\\b.png", "/" + "한".repeat(1400) + ".png")) {
            assertNull(ViewedImageRules.resolve(saved(src), "live.a"))
            assertNull(ViewedImageRules.resolve(live(src), "codex.test"))
        }
    }
}

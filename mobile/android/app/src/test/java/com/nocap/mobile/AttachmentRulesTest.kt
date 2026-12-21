package com.nocap.mobile

import com.nocap.mobile.core.AttachmentRef
import com.nocap.mobile.core.AttachmentRules
import com.nocap.mobile.core.ChatAttachment
import com.nocap.mobile.core.ChatItem
import com.nocap.mobile.core.WireJson
import com.nocap.mobile.core.WsClientMsg
import com.nocap.mobile.core.toWireJson
import com.nocap.mobile.ui.ComposerRules
import com.nocap.mobile.ui.TranscriptRules
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AttachmentRulesTest {
    @Test
    fun validIdChecksBoundsAndCharacters() {
        assertTrue(AttachmentRules.validId("att_123-abc.png"))
        assertTrue(AttachmentRules.validId("a".repeat(AttachmentRules.MAX_ID_LENGTH)))
        assertFalse(AttachmentRules.validId(""))
        assertFalse(AttachmentRules.validId(".hidden"))
        assertFalse(AttachmentRules.validId("../evil"))
        assertFalse(AttachmentRules.validId("a/b"))
        assertFalse(AttachmentRules.validId("a\\b"))
        assertFalse(AttachmentRules.validId("a b"))
        assertFalse(AttachmentRules.validId("사진.png"))
        assertFalse(AttachmentRules.validId("a".repeat(AttachmentRules.MAX_ID_LENGTH + 1)))
    }

    @Test
    fun inferKindMatchesMimeAndExtensionFallback() {
        assertEquals("image", AttachmentRules.inferKind("image/png; charset=binary"))
        assertEquals("video", AttachmentRules.inferKind("VIDEO/MP4"))
        assertEquals("audio", AttachmentRules.inferKind("audio/mpeg"))
        assertEquals("pdf", AttachmentRules.inferKind("application/pdf"))
        assertEquals("image", AttachmentRules.inferKind("application/octet-stream", "shot.WEBP"))
        assertEquals("video", AttachmentRules.inferKind("", "clip.mov"))
        assertEquals("audio", AttachmentRules.inferKind("application/octet-stream", "memo.m4a"))
        assertEquals("pdf", AttachmentRules.inferKind("application/octet-stream", "report.pdf"))
        assertEquals("file", AttachmentRules.inferKind("text/plain", "notes.txt"))
    }

    @Test
    fun formatBytesScalesUnits() {
        assertEquals("0 B", AttachmentRules.formatBytes(0))
        assertEquals("0 B", AttachmentRules.formatBytes(-50))
        assertEquals("512 B", AttachmentRules.formatBytes(512))
        assertEquals("1.5 KB", AttachmentRules.formatBytes(1536))
        assertEquals("250 KB", AttachmentRules.formatBytes(250 * 1024L))
        assertEquals("2.5 MB", AttachmentRules.formatBytes((2.5 * 1024 * 1024).toLong()))
        assertEquals("1.25 GB", AttachmentRules.formatBytes((1.25 * 1024 * 1024 * 1024).toLong()))
    }

    @Test
    fun parseAttachmentsHandlesValidInvalidAndInferredEntries() {
        assertTrue(AttachmentRules.parseAttachments(null).isEmpty())
        val metadata = buildJsonObject {
            put("attachments", buildJsonArray {
                add(buildJsonObject {
                    put("id", "att_1.png")
                    put("name", "photo.png")
                    put("mime", "image/png")
                    put("size", 2048)
                    put("kind", "image")
                })
                add(buildJsonObject {
                    put("id", "../bad")
                    put("name", "evil")
                })
                add(buildJsonObject {
                    put("id", "memo_2.m4a")
                    put("mime", "audio/mp4")
                    put("size", -10)
                })
            })
        }
        val parsed = AttachmentRules.parseAttachments(metadata)
        assertEquals(
            listOf(
                ChatAttachment("att_1.png", "photo.png", "image/png", 2048L, "image"),
                ChatAttachment("memo_2.m4a", "memo_2.m4a", "audio/mp4", 0L, "audio"),
            ),
            parsed,
        )
    }

    @Test
    fun composerCanSubmitSupportsAttachmentsAndBackwardCompat() {
        assertFalse(ComposerRules.canSubmit(""))
        assertFalse(ComposerRules.canSubmit("   "))
        assertTrue(ComposerRules.canSubmit("hello"))
        assertTrue(ComposerRules.canSubmit("", hasReadyAttachments = true, hasUploading = false))
        assertFalse(ComposerRules.canSubmit("hello", hasReadyAttachments = true, hasUploading = true))
        assertFalse(ComposerRules.canSubmit("", hasReadyAttachments = true, hasUploading = true))
        assertFalse(ComposerRules.canSubmit("", hasReadyAttachments = false, hasUploading = false))
    }

    @Test
    fun transcriptVisibleKeepsAttachmentOnlyUserMessages() {
        val metadata = buildJsonObject {
            put("attachments", buildJsonArray {
                add(buildJsonObject {
                    put("id", "att_9.pdf")
                    put("name", "spec.pdf")
                    put("mime", "application/pdf")
                    put("size", 4096)
                    put("kind", "pdf")
                })
            })
        }
        val item = ChatItem(
            id = "u1",
            role = "user",
            kind = "message",
            text = "",
            metadata = metadata,
            timestamp = "2026-12-21T00:00:00Z",
        )
        assertTrue(TranscriptRules.visible(item))
    }

    @Test
    fun sendTurnWireJsonIncludesAttachments() {
        val withAtts = WsClientMsg.SendTurn(
            commandId = "c1",
            threadId = "t1",
            prompt = "",
            attachments = listOf(AttachmentRef(path = "att_1.png", mime = "image/png")),
        )
        val obj = WireJson.parseToJsonElement(withAtts.toWireJson()).jsonObject
        assertEquals("send_turn", obj["op"]?.jsonPrimitive?.content)
        val arr = obj["attachments"]!!.jsonArray
        assertEquals(1, arr.size)
        assertEquals("att_1.png", arr[0].jsonObject["path"]?.jsonPrimitive?.content)
        assertEquals("image/png", arr[0].jsonObject["mime"]?.jsonPrimitive?.content)

        val textOnly = WsClientMsg.SendTurn(commandId = "c2", threadId = "t1", prompt = "hi")
        val textObj = WireJson.parseToJsonElement(textOnly.toWireJson()).jsonObject
        assertNull(textObj["attachments"])
    }
}

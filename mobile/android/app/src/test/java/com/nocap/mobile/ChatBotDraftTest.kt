package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.bots.*
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test

class ChatBotDraftTest {
    private val thread = HarnessThreadSummary(threadId = "live", provider = Provider.Codex, title = "Private title",
        status = "idle", settings = Provider.Codex.defaultSettings(), cwd = "/work/chat", remoteShared = true,
        epoch = "e", lastSeq = 2uL, updatedAt = "2026-12-25T12:00:00Z")
    private fun user(id: String) = ChatItem(id, "t", "user", "message", id, timestamp = thread.updatedAt)

    @Test fun onlyReviewedPromptGoesToMacWithoutHistoryOrPermissionOverrides() {
        val items = listOf(user("earlier"), user("latest").copy(text = "[Attached file: /private]\nlatest"),
            user("This chat continues an earlier Codex conversation."), user("local:1"), user("assistant").copy(role = "assistant"),
            user("child").copy(parentToolUseId = "parent"), user("command").copy(text = "/status"))
        val draft = chatBotForm(thread, items, 2L)
        assertEquals("latest", draft.prompt)
        val payload = WireJson.parseToJsonElement(draft.copy(name = "job", prompt = "reviewed").wire()).jsonObject
        assertEquals(setOf("epoch", "provider", "name", "prompt"), payload.keys)
        assertEquals("reviewed", payload.getValue("prompt").jsonPrimitive.content)
        assertEquals("codex", payload.getValue("provider").jsonPrimitive.content)
        assertEquals(15, WireJson.parseToJsonElement(draft.copy(minutes = "15").wire()).jsonObject["every_mins"]!!.jsonPrimitive.int)
        assertEquals(96, draft.copy(minutes = "15").slots)
        assertTrue(draft.copy(minutes = "15", matchDailyLimit = true).wire().contains("match_daily_limit"))
        assertFalse(draft.copy(minutes = "1", matchDailyLimit = true).valid)
        assertFalse(draft.copy(minutes = "0").valid)
        assertFalse(draft.copy(minutes = "43201").valid)
        assertFalse(draft.copy(prompt = " ").valid)
        assertFalse(chatBotForm(thread, emptyList(), 2L).valid)
    }

    @Test fun requiresBothScopesAndLiveConnection() {
        val full = BotPermissions(online = true, allowWrite = true, allowApprovals = true)
        assertTrue(full.canCreateChatBot)
        assertFalse(full.copy(allowWrite = false).canCreateChatBot)
        assertFalse(full.copy(allowApprovals = false).canCreateChatBot)
        assertFalse(full.copy(online = false).canCreateChatBot)
    }
}

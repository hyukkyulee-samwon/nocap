package com.nocap.mobile.ui

import com.nocap.mobile.R
import com.nocap.mobile.core.ChatItem
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** Only the phone folds these rows. The original items still drive approvals, speech and diffs. */
internal object MobileTranscript {
    fun isGroup(row: List<ChatItem>): Boolean = row.size > 1 || detail(row.first())

    fun detail(item: ChatItem, next: ChatItem? = null): Boolean {
        if (item.isFromUser || item.isLocal || item.kind == "error" || item.isCliSwitch) return false
        if (ViewedImageRules.matches(item)) return false
        if (item.kind in stepKinds || item.kind == "diff" || item.kind == "plan") return true
        val meta = item.metadata as? JsonObject
        if (item.kind == "artifact" && (item.title == "Viewed image" || (meta?.get("type") as? JsonPrimitive)?.content == "imageView")) return true
        if (item.kind != "message" || item.role != "assistant" || "![" in item.text || meta?.containsKey("attachments") == true) return false
        if (!item.parentToolUseId.isNullOrBlank() || (meta?.get("agent_id") as? JsonPrimitive)?.isString == true) return true
        val phase = (meta?.get("phase") as? JsonPrimitive)?.content
        // Some providers emit an unlabelled update before starting a tool. Leave
        // standalone replies and explicitly marked final answers in the transcript.
        return phase == "commentary" || (phase == null && item.turnId != null &&
            next?.turnId == item.turnId && next.kind in stepKinds && next.parentToolUseId.isNullOrBlank() &&
            !next.isLocal && !next.isCliSwitch)
    }

    fun rows(source: List<ChatItem>, privateMode: Boolean = false): List<List<ChatItem>> = buildList {
        val items = if (privateMode) source.filterNot(ViewedImageRules::matches) else source
        var start = 0
        while (start < items.size) {
            val first = items[start]
            var end = start + 1
            if (detail(first, items.getOrNull(end))) {
                while (end < items.size && items[end].turnId == first.turnId && detail(items[end], items.getOrNull(end + 1))) end++
            }
            add(items.subList(start, end))
            start = end
        }
    }

    // Keep raw arguments, file paths and snippets inside the disclosure.
    fun activity(steps: List<ChatItem>): Int {
        val item = steps.lastOrNull { it.kind != "reasoning" && it.kind != "message" } ?: return R.string.status_working
        if (item.kind == "plan") return R.string.doing_plan
        return when (val work = StepRules.workOf(item)) {
            StepWork.Command, StepWork.Tool -> R.string.status_working
            else -> work.doing
        }
    }

    fun briefGoal(text: String?): String? = text?.trim()?.takeIf {
        it.isNotEmpty() && !it.startsWith("/") && !it.startsWith("$ ") && !it.contains("```") &&
            !it.contains("diff --git") && !it.contains("/Users/") && !it.contains("/tmp/")
    }

    fun foldCode(text: String): Boolean = text.length > 120 || text.count { it == '\n' } >= 2
}

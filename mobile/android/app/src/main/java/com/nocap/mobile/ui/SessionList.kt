package com.nocap.mobile.ui

import com.nocap.mobile.core.HarnessThreadSummary
import com.nocap.mobile.core.RemoteRecentSession

internal enum class SessionView {
    Projects, Status, Recent;

    companion object {
        fun restore(name: String?) = entries.firstOrNull { it.name == name } ?: Status
    }
}

internal sealed class SessionEntry(val key: String, val status: AgentInboxStatus, updatedAt: String?, val rank: Int) {
    val time = GroupingText.millis(updatedAt)

    class Live(val thread: HarnessThreadSummary, status: AgentInboxStatus, rank: Int) :
        SessionEntry("live:" + thread.threadId, status, thread.updatedAt, rank)

    class Mac(val session: RemoteRecentSession, status: AgentInboxStatus, rank: Int) :
        SessionEntry("recent:" + session.rowKey, status, session.updatedAt, rank)
}

internal data class SessionSection(val status: AgentInboxStatus?, val entries: List<SessionEntry>)

/** Work from the filtered, deduplicated rows so the same chat cannot occupy two places. */
internal fun SessionGroups.sections(view: SessionView): List<SessionSection> {
    require(view != SessionView.Projects)
    val entries = buildList<SessionEntry> {
        fun threads(rows: List<HarnessThreadSummary>, status: AgentInboxStatus) {
            for (row in rows) add(SessionEntry.Live(row, status, rankByThread[row.threadId] ?: Int.MAX_VALUE))
        }
        fun mac(rows: List<RemoteRecentSession>, status: AgentInboxStatus) {
            for (row in rows) add(SessionEntry.Mac(row, status, rankBySession[row.rowKey] ?: Int.MAX_VALUE))
        }
        threads(live.needsYou, AgentInboxStatus.NeedsYou)
        threads(live.working, AgentInboxStatus.Working)
        mac(active, AgentInboxStatus.Working)
        threads(live.doneUnread, AgentInboxStatus.DoneUnread)
        threads(live.idleLive, AgentInboxStatus.Idle)
        mac(recent, AgentInboxStatus.Idle)
    }
    if (entries.isEmpty()) return emptyList()
    if (view == SessionView.Recent) return listOf(SessionSection(null, entries.sortedByDescending { it.time }))
    val byStatus = entries.groupBy { it.status }
    val order = compareBy<SessionEntry> { it.rank }.thenByDescending { it.time }
    return AgentInboxStatus.entries.mapNotNull { status ->
        byStatus[status]?.let { SessionSection(status, it.sortedWith(order)) }
    }
}

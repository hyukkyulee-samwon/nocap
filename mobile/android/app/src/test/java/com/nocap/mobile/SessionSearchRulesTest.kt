package com.nocap.mobile

import com.nocap.mobile.core.HarnessThreadSummary
import com.nocap.mobile.core.MobileUiState
import com.nocap.mobile.core.Provider
import com.nocap.mobile.core.RemoteRecentSession
import com.nocap.mobile.core.RemoteSessionSearchHit
import com.nocap.mobile.core.defaultSettings
import com.nocap.mobile.ui.GroupingText
import com.nocap.mobile.ui.ProjectGroupRules
import com.nocap.mobile.ui.SearchFieldScope
import com.nocap.mobile.ui.SearchHighlightRules
import com.nocap.mobile.ui.SearchQueryRules
import com.nocap.mobile.ui.SessionGroups
import com.nocap.mobile.ui.SessionSearchUiState
import com.nocap.mobile.ui.rowKey
import java.text.Normalizer
import org.junit.Assert.*
import org.junit.Test

class SessionSearchRulesTest {
    @Test fun deepSearchWaitsForACompleteSyllable() {
        for (query in listOf("", " ", "a", " a ", "ㅋ", "ㅏ", "\u1100", "\u11FF", "\u318E")) {
            assertFalse(query, SearchQueryRules.isDeepSearchable(query))
        }
        for (query in listOf("봇", "바", "앱", "ab", "쿼터", "한", " 쿼 ", "漢", "あ", "ア")) {
            assertTrue(query, SearchQueryRules.isDeepSearchable(query))
        }
    }

    @Test fun localSearchIgnoresUnicodeSpacingAndMacDecomposition() {
        val decomposed = Normalizer.normalize("샘플", Normalizer.Form.NFD)
        assertEquals("ab샘플폴더", SearchQueryRules.compactFold("A\u0085B\u2003$decomposed\u00A0폴더\n"))
        assertTrue(GroupingText.matches("세로바", "세로 바"))
        assertTrue(GroupingText.matches("무선디버깅", "무선 디버깅"))
        assertTrue(GroupingText.matches("샘플폴더", "샘플 폴더"))
        assertTrue(GroupingText.matches("샘플폴더", "$decomposed\u3000폴더"))
        assertTrue(GroupingText.matches("세로 바", "세로바"))
        assertFalse(GroupingText.matches("세로바", "세로", "바"))
    }

    @Test fun allTermsMustMatchButMayBeInDifferentFieldsOrOrder() {
        assertTrue(GroupingText.matches("", null))
        assertTrue(GroupingText.matches("mobile", null, "Mobile app"))
        assertTrue(GroupingText.matches("모바일 쿼터", "모바일 앱", null, "쿼터 관리"))
        assertTrue(GroupingText.matches("모바일\u00A0쿼터", "쿼터 관리 모바일 앱"))
        assertFalse(GroupingText.matches("모바일 쿼터", "모바일 앱", null, "기록"))
    }

    private fun highlights(text: String, query: String): List<String> {
        val normalized = GroupingText.nfc(text)
        val ranges = SearchHighlightRules.ranges(text, query)
        var end = 0
        return ranges.map { range ->
            assertTrue(range.first >= end && !range.isEmpty() && range.last < normalized.length)
            assertFalse(normalized[range.first].isLowSurrogate())
            assertFalse(normalized[range.last].isHighSurrogate())
            end = range.last + 1
            normalized.substring(range)
        }
    }

    @Test fun highlightKeepsDirectTermsSeparateAndSpansCompactWords() {
        assertEquals(listOf("Chat", "CHAT"), highlights("Chat and CHAT", "chat"))
        assertEquals(listOf("무선", "디버깅"), highlights("…무선 디버깅 설정", "무선 디버깅"))
        assertEquals(listOf("쿼터", "모바일"), highlights("쿼터 관리 모바일 앱", "모바일 쿼터"))
        assertEquals(listOf("세로 바"), highlights("가로가 아니라 세로 바를 보고 싶어", "세로바"))
        assertEquals(listOf("세로바"), highlights("세로바", "세로 바"))
        assertEquals(listOf("세로바", "세로 바"), highlights("세로바 또는 세로 바", "세로바"))
        assertEquals(listOf("무선\u3000디버깅", "앱"), highlights("무선\u3000디버깅 설정 앱", "앱 무선디버깅"))
        assertTrue(highlights("바", "  ").isEmpty())
    }

    @Test fun expandedLowercaseCombiningMarksAndEmojiKeepTheirUtf16Bounds() {
        assertEquals(listOf(1..2), SearchHighlightRules.ranges("İ😀Z", "😀"))
        assertEquals(listOf("İ", "😀"), highlights("İ 😀", "i 😀"))
        assertEquals(listOf("😀  바", "😀\t바"), highlights("İ😀  바와 😀\t바", "😀바"))
        assertEquals(listOf("İ\u2003😀"), highlights("İ\u2003😀Z", "İ😀"))
        assertEquals(listOf("é 😀"), highlights("İe\u0301 😀", "é😀"))
        assertEquals(listOf("x\u0301 😀"), highlights("x\u0301 😀!", "x\u0301😀"))
    }

    private fun hit(provider: Provider, id: String) =
        RemoteSessionSearchHit("session", provider, sessionId = id, title = "Fixture $id")

    @Test fun switchingPillsRetainsGlobalHitsAndFallsBackUntilScopedResultsArrive() {
        val codex = hit(Provider.Codex, "one")
        val claude = hit(Provider.Claude, "one")
        val agy = hit(Provider.Antigravity, "three")
        val extra = hit(Provider.Codex, "four")
        val all = listOf(claude, codex, agy)
        val loading = SessionSearchUiState(query = "모바일", allHits = all, truncated = true,
            scopedProvider = Provider.Codex, scopedLoading = true)
        assertTrue(loading.isLoadingFor("모바일", Provider.Codex))
        assertFalse(loading.isLoadingFor("모바일"))
        assertEquals(listOf(codex), loading.hitsForQuery("모바일", Provider.Codex))
        assertEquals(all, loading.allHitsForQuery("모바일"))

        val ready = loading.copy(scopedLoading = false, scopedHits = listOf(extra, codex.copy(matchCount = 3)))
        assertEquals(ready.scopedHits, ready.hitsForQuery("모바일", Provider.Codex))
        assertEquals(all, ready.hitsForQuery("모바일"))
        assertEquals(all + extra, ready.allHitsForQuery("모바일"))
        assertEquals(listOf(claude), ready.hitsForQuery("모바일", Provider.Claude))
        val next = ready.copy(scopedProvider = Provider.Claude, scopedLoading = true, scopedHits = emptyList())
        assertEquals(all, next.allHitsForQuery("모바일"))
        assertEquals(listOf(claude), next.hitsForQuery("모바일", Provider.Claude))
        assertTrue(next.copy(scopedLoading = false).hitsForQuery("모바일", Provider.Claude).isEmpty())
    }

    @Test fun staleQueriesAndUnselectedErrorsStayHiddenWhileHangulIsSearchable() {
        val row = hit(Provider.Codex, "fixture")
        val state = SessionSearchUiState(query = "봇", allHits = listOf(row), scopedProvider = Provider.Codex,
            scopedError = "timeout")
        assertEquals(listOf(row), state.hitsForQuery(" 봇 "))
        assertEquals(listOf(row), state.hitsForQuery("봇", Provider.Codex))
        assertEquals("timeout", state.errorFor("봇", Provider.Codex))
        assertNull(state.errorFor("봇"))
        assertNull(state.errorFor("봇", Provider.Claude))
        assertEquals("offline", state.copy(error = "offline").errorFor("봇"))
        assertNull(state.errorFor("바", Provider.Codex))
        assertTrue(state.allHitsForQuery("바").isEmpty())
        assertTrue(state.hitsForQuery("바", Provider.Codex).isEmpty())
        assertFalse(state.copy(loading = true).isLoadingFor("바"))
        assertTrue(state.copy(query = "ㅋ").hitsForQuery("ㅋ").isEmpty())
    }

    private fun recent(id: String, provider: String, project: String) = RemoteRecentSession(
        id = id, provider = provider, title = "Fixture", cwd = "/fixture/$project", resumeId = id,
        updatedAt = "2026-01-01T00:00:00Z",
    )

    @Test fun searchFieldAppliesToBothProjectAndRecentViewsWithoutLeakingPreviews() {
        val title = recent("title", "codex", "other").copy(title = "메모 제목")
        val project = recent("project", "codex", "메모")
        val message = recent("message", "codex", "other").copy(preview = "메모 본문")
        val state = MobileUiState(recentSessions = listOf(title, project, message))
        fun check(field: SearchFieldScope, vararg ids: String) {
            val groups = SessionGroups(state, emptySet(), "메모", field = field)
            assertEquals(ids.toSet(), groups.archived.map { it.id }.toSet())
            assertEquals(ids.toSet(), groups.projects(emptyList()).flatMap { it.recentSessions }.map { it.id }.toSet())
        }
        check(SearchFieldScope.restore(null), "project", "title")
        check(SearchFieldScope.restore("project"), "project")
        check(SearchFieldScope.Title, "title")
        check(SearchFieldScope.Prompt)
        check(SearchFieldScope.Reply)
        check(SearchFieldScope.All, "title", "project", "message")
        assertFalse(SearchFieldScope.Prompt.accepts("assistant"))
        assertTrue(SearchFieldScope.Prompt.accepts("user"))
        assertFalse(SearchFieldScope.Overview.accepts("user"))
        val prompt = hit(Provider.Codex, message.id).copy(session = message)
        val matched = SessionGroups(state, emptySet(), "메모", listOf(prompt), field = SearchFieldScope.Prompt)
        assertEquals(listOf(message), matched.archived)
        assertEquals(listOf(message), matched.projects(emptyList()).flatMap { it.recentSessions })
    }

    @Test fun homeAndSwitcherFindTheBranchByPrefixOrOriginalTitle() {
        val original = recent("original", "codex", "demo").copy(title = "작업 동작 수정")
        val fork = HarnessThreadSummary(threadId = "fork", nativeResumeId = "new-native", provider = Provider.Codex,
            title = "[브랜치] ${original.title}", status = "idle", settings = Provider.Codex.defaultSettings(),
            epoch = "fixture", lastSeq = 1uL, updatedAt = "2026-01-01T00:00:00Z")
        val state = MobileUiState(threads = listOf(fork), recentSessions = listOf(
            original, recent("new-native", "codex", "demo").copy(title = fork.title),
        ))
        for (switcher in listOf(false, true)) {
            fun search(query: String) = SessionGroups(state, emptySet(), query,
                knownProvidersOnly = switcher, field = SearchFieldScope.Title)
            val byPrefix = search("브랜치")
            assertEquals(listOf(fork.title), byPrefix.live.idleLive.map { it.title })
            assertTrue(byPrefix.archived.isEmpty())
            val byTitle = search(original.title)
            assertEquals(listOf(fork.title), byTitle.live.idleLive.map { it.title })
            assertEquals(listOf(original), byTitle.archived)
        }
    }

    @Test fun switcherRanksBothArchiveSectionsAndDeduplicatesResumedSessions() {
        val active = recent("working", "agy", "demo").copy(status = "active")
        val idle = recent("older", "claude", "demo")
        val local = recent("new", "codex", "demo").copy(title = "봇", updatedAt = "2026-02-01T00:00:00Z")
        val resumed = recent("resumed", "codex", "demo")
        val thread = HarnessThreadSummary(threadId = "live", nativeResumeId = resumed.id, provider = Provider.Codex,
            title = "Fixture", status = "idle", settings = Provider.Codex.defaultSettings(),
            epoch = "fixture", lastSeq = 1uL, updatedAt = "2026-01-01T00:00:00Z")
        val state = MobileUiState(threads = listOf(thread), recentSessions = listOf(
            local, local.copy(id = "busy", status = "active"), active, resumed,
        ))
        val hits = listOf(
            hit(Provider.Claude, idle.id).copy(session = idle),
            hit(Provider.Codex, resumed.id).copy(session = resumed),
            hit(Provider.Antigravity, active.id).copy(session = active.copy(provider = "antigravity")),
        )
        val groups = SessionGroups(state, emptySet(), "봇", hits, knownProvidersOnly = true)
        assertEquals(listOf("working", "busy"), groups.active.map { it.id })
        assertEquals(listOf("older", "new"), groups.recent.map { it.id })
        assertEquals(listOf(thread), groups.live.idleLive)
        assertEquals(1, groups.rankByThread[thread.threadId])
        assertEquals(hits.last(), groups.hitsBySession[active.rowKey])
        val filtered = SessionGroups(state, emptySet(), "봇", hits, providerFilter = Provider.Claude)
        assertEquals(listOf(idle), filtered.archived)
        assertTrue(filtered.live.isEmpty)
    }

    @Test fun promptRankOrdersProjectsAndSessionsUsingCanonicalProviderKeys() {
        val top = recent("top", "agy", "older")
        val busy = recent("busy", "codex", "older").copy(status = "active")
        val newer = recent("new", "claude", "newer").copy(status = "active", updatedAt = "2026-02-01T00:00:00Z")
        val ranks = mapOf("antigravity:top" to 0, "claude:new" to 1, "codex:busy" to 2)
        assertEquals("antigravity:top", top.rowKey)
        val groups = ProjectGroupRules.build(emptyList(), listOf(newer, busy, top), emptyList(), emptySet(),
            query = "프롬프트", extraMatchedSessionKeys = ranks.keys, searchRankBySessionKey = ranks)
        assertEquals(listOf("older", "newer"), groups.map { it.name })
        assertEquals(listOf(top, busy), groups.first().recentSessions)
        val alias = ProjectGroupRules.build(emptyList(), listOf(top), emptyList(), emptySet(),
            query = "봇", extraMatchedSessionKeys = setOf("antigravity:top"))
        assertEquals(listOf(top), alias.single().recentSessions)
    }

    @Test fun liveRankBeatsUrgencyOnlyWhileSearchingAndProjectTermsCanSpanFields() {
        val top = HarnessThreadSummary(threadId = "top", provider = Provider.Codex, title = "모바일 앱",
            cwd = "/fixture/쿼터", status = "idle", settings = Provider.Codex.defaultSettings(),
            epoch = "fixture", lastSeq = 1uL, updatedAt = "2026-01-01T00:00:00Z")
        val urgent = top.copy(threadId = "urgent", status = "needs_approval")
        val other = urgent.copy(threadId = "other", cwd = "/fixture/other")
        val threads = listOf(other, urgent, top)
        val ranks = mapOf("top" to 0, "other" to 1, "urgent" to 2)
        fun groups(query: String) = ProjectGroupRules.build(threads, emptyList(), emptyList(), emptySet(),
            query = query, searchRankByThreadId = ranks)
        assertEquals(listOf(top, urgent), groups("프롬프트").first().liveThreads)
        assertEquals(listOf(urgent, top), groups("").single { it.name == "쿼터" }.liveThreads)
        assertEquals(listOf(top), ProjectGroupRules.build(listOf(top), emptyList(), emptyList(), emptySet(),
            query = "모바일 쿼터").single().liveThreads)
    }
}

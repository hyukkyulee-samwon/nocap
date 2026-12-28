package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ChatViewRulesTest {
    private val time = "2026-12-27T00:00:00Z"
    private val thread = HarnessThreadSummary(threadId = "chat", provider = Provider.Codex, title = "Chat", status = "idle",
        settings = Provider.Codex.defaultSettings(), epoch = "restored", lastSeq = 220uL, updatedAt = time)

    private fun turn(n: Int, answer: String) = listOf(
        ChatItem("u$n", "t$n", "user", "message", text = "Question $n", timestamp = time),
        ChatItem("a$n", "t$n", "assistant", "message", text = answer, timestamp = time),
    )

    @Test fun `a native attachment note cannot replay the second exchange in a complete chat`() {
        val local = (1..2).flatMap { n ->
            val (prompt, reply) = turn(n, "OK")
            listOf(prompt.copy(text = "Reply only OK"), reply)
        }
        val chat = thread.copy(provider = Provider.Claude, settings = Provider.Claude.defaultSettings())
        val snapshot = ThreadSnapshot(chat, items = local, epoch = chat.epoch, seq = chat.lastSeq)
        val note = "[Attached file: /tmp/notes.txt (notes.txt, text/plain, 4 bytes)]\n"
        val macItems = local.map { item ->
            item.copy(id = "native:${item.id}", text = if (item.id == "u2") note + item.text else item.text)
        }
        val mac = RemoteSessionTranscript("native", Provider.Claude, "Chat", items = macItems, updatedAt = time)
        assertEquals(local, snapshot.withMacHistory(mac).items)

        val later = turn(3, "OK")
        assertEquals(local + later.map { it.copy(id = "macsync:${it.id}") },
            snapshot.withMacHistory(mac.copy(items = macItems + later)).items)

        // If the Mac also has an earlier exchange, the longer matching sequence ends later.
        val extended = turn(0, "OK") + local.map { it.copy(id = "native:${it.id}") }
        assertEquals(local, snapshot.withMacHistory(mac.copy(items = extended)).items)
    }

    @Test fun `restored history aligns a repeated reply across different windows and appends only later turns`() {
        val items = (1..110).flatMap { n -> turn(n, if (n == 5 || n == 110) "OK" else "Answer $n") }
        val mac = RemoteSessionTranscript("native", Provider.Codex, "Chat", items = items, updatedAt = time)
        val local = items.takeLast(200).map { it.copy(id = "local:${it.id}") }
        val snapshot = ThreadSnapshot(thread, items = local, epoch = thread.epoch, seq = thread.lastSeq)
        assertEquals(local, snapshot.withMacHistory(mac).items)

        val later = turn(111, "OK")
        val updated = mac.copy(items = items + later)
        val merged = snapshot.withMacHistory(updated)
        assertEquals(local + later.map { it.copy(id = "macsync:${it.id}") }, merged.items)
        assertEquals(merged.items, merged.withMacHistory(updated).items)
    }

    @Test fun `a restored window of identical exchanges keeps only genuinely later Mac messages`() {
        fun exchange(n: Int, tools: Int): List<ChatItem> {
            val (prompt, reply) = turn(n, "OK")
            return listOf(prompt.copy(text = "Continue")) + List(tools) {
                ChatItem("tool$n-$it", "t$n", "tool", "tool_call", timestamp = time)
            } + reply
        }
        val history = exchange(1, 0) + (2..10).flatMap { turn(it, "Answer $it") } + exchange(11, 198)
        val dated = (history + exchange(12, 0)).mapIndexed { index, item ->
            item.copy(timestamp = java.time.Instant.parse(time).plusSeconds(index.toLong()).toString())
        }
        val local = dated.take(220).takeLast(200).map { it.copy(id = "local:${it.id}") }
        val snapshot = ThreadSnapshot(thread, items = local, epoch = thread.epoch, seq = thread.lastSeq)
        val mac = RemoteSessionTranscript("native", Provider.Codex, "Chat", items = dated.take(220), updatedAt = time)
        assertEquals(local, snapshot.withMacHistory(mac).items)
        assertEquals(local + dated.takeLast(2).map { it.copy(id = "macsync:${it.id}") },
            snapshot.withMacHistory(mac.copy(items = dated)).items)

        val repeated = (1..3).flatMap { exchange(it, 98) }
        val restored = repeated.takeLast(200).map { it.copy(id = "local:${it.id}") }
        assertEquals(restored, snapshot.copy(items = restored).withMacHistory(mac.copy(items = repeated)).items)
    }

    @Test fun `native plans stay with their turn while missing plan rows still get a fallback`() {
        val plan = listOf(PlanStep("Review", "completed"))
        val card = ChatItem("p", "t1", "assistant", "plan", planSteps = plan, timestamp = time)
        val items = turn(1, "Done") + turn(2, "Answer")
        val rows = ToolCallRules.groupSteps(items.take(1) + card + items.drop(1))
        val latest = rows.last().single()
        assertEquals("Answer", latest.text)
        assertTrue(fallbackPlanSteps(plan, rows, latest.turnId, nativePreview = true).isEmpty())
        assertEquals(plan, fallbackPlanSteps(plan, ToolCallRules.groupSteps(items), latest.turnId, nativePreview = true))
        val other = listOf(PlanStep("Verify", "pending"))
        assertEquals(other, fallbackPlanSteps(other, rows, latest.turnId, nativePreview = true))
        for (preview in listOf(true, false)) {
            assertTrue(fallbackPlanSteps(other, rows, card.turnId, nativePreview = preview).isEmpty())
        }
    }

    @Test fun `an earlier equal plan cannot hide a synced live plan after a provider switch`() {
        val plan = listOf(PlanStep("Review", "completed"))
        val old = ChatItem("p1", "t1", "assistant", "plan", planSteps = plan, timestamp = time)
        val current = old.copy(id = "p2", turnId = "t2")
        val (prompt, answer) = turn(2, "Done")
        val todo = ChatItem("todo", "t2", "assistant", "tool_call", toolName = "TodoWrite", timestamp = time)
        val mac = RemoteSessionTranscript("native", Provider.Claude, "Chat", items = listOf(prompt, current, answer),
            latestPlan = plan, updatedAt = time)
        val live = ThreadSnapshot(thread.copy(provider = Provider.Claude, settings = Provider.Claude.defaultSettings()),
            items = listOf(old, prompt, todo, answer), epoch = thread.epoch, seq = thread.lastSeq).withMacHistory(mac)
        val rows = ToolCallRules.groupSteps(live.items)
        assertEquals(plan, fallbackPlanSteps(live.latestPlan, rows, answer.turnId, nativePreview = false))
        val withCard = ToolCallRules.groupSteps(listOf(old, prompt, current, answer))
        for (preview in listOf(true, false)) {
            assertTrue(fallbackPlanSteps(plan, withCard, answer.turnId, nativePreview = preview).isEmpty())
        }
    }

    @Test fun `stopped patches remain inspectable but only completed edits count in a restored turn`() {
        val done = ChatItem("done", "t1", "tool", "file_change", status = "completed",
            diff = "--- a/done.kt\n+++ b/done.kt\n@@ -1 +1 @@\n-old\n+new", timestamp = time)
        for (status in listOf("interrupted", "stopped", "cancelled", "canceled", "INTERRUPTED")) {
            val proposed = done.copy(id = "proposal", status = status, diff = "--- a/skip.kt\n+++ b/skip.kt\n+proposal")
            val rows = ToolCallRules.groupSteps(listOf(proposed, done))
            val ends = TurnChangedFilesRules.byCompletedTurnEndRow(rows, isWorking = false, activeTurnId = null)
            val file = ends.getValue(0).files.single()
            assertEquals("done.kt", file.path)
            assertEquals(1, file.additions)
            assertEquals(1, file.deletions)
            assertEquals(proposed.diff, ToolCallRules.itemDiff(proposed))
            assertEquals(R.string.status_stopped, unsuccessfulStatusRes(status))
        }
        assertNull(unsuccessfulStatusRes(done.status))
    }

    @Test fun `a completed Claude request needs a result before its preview counts as an edit`() {
        fun edit(path: String, result: String) = ChatItem(path, "t1", "assistant", "tool_call", toolName = "Edit",
            status = "completed", timestamp = time, metadata = Json.parseToJsonElement("""{
                "block":{"type":"tool_use","name":"Edit","input":{"file_path":"$path","old_string":"old","new_string":"new"}}$result
            }"""))
        val proposed = edit("waiting.kt", "")
        val legacy = ChatItem("old", "t1", "assistant", "tool_call", toolName = "Edit", timestamp = time,
            metadata = Json.parseToJsonElement("""{"input":{"file_path":"old.kt","new_string":"legacy"}}"""))
        for (result in listOf(""","tool_result":{"type":"tool_result"}""", ""","tool_use_result":{"filePath":"done.kt"}""")) {
            val items = listOf(edit("done.kt", result), proposed, legacy)
            val files = TurnChangedFilesRules.extractFromItems(items)
            assertEquals(listOf(Triple("done.kt", 1, 1), Triple("old.kt", 1, 0)),
                files.map { Triple(it.path, it.additions, it.deletions) })
            assertEquals(2, ChangeRules.latestTurn(items).size)
        }
        assertTrue(requireNotNull(ToolCallRules.itemDiff(proposed)).contains("-old\n+new"))
    }

    @Test fun `stopped changes from each provider stay out of the drawer and badge`() {
        val done = ChatItem("done", "t1", "tool", "file_change", status = "completed",
            diff = "--- done.kt\n+++ done.kt\n+done", timestamp = time)
        for ((style, kind) in listOf(StepStyle.Inline to "file_change", StepStyle.Card to "diff", StepStyle.Tree to "tool_call")) {
            assertEquals(if (style == StepStyle.Inline) R.string.history_edited else null, changeLabelRes(style, done.status))
            for (status in listOf("interrupted", "stopped", "cancelled", "canceled")) {
                val stopped = done.copy(id = "stopped", kind = kind, status = status, toolName = "Edit",
                    diff = "--- skip.kt\n+++ skip.kt\n+skip")
                val drawer = ChangeRules.latestTurn(listOf(done, stopped))
                assertEquals(done.diff, drawer.single().second)
                assertEquals(1, drawer.sumOf { DiffRules.summarize(it.second).changed })
                assertTrue(ChangeRules.latestTurn(listOf(stopped)).isEmpty())
                assertTrue(TurnChangedFilesRules.extractFromItems(listOf(stopped)).isEmpty())
                assertEquals(stopped.diff, ToolCallRules.itemDiff(stopped))
                assertEquals(R.string.status_stopped, changeLabelRes(style, stopped.status))
                assertEquals("not made before it is allowed", R.string.status_pending, changeLabelRes(style, "pending"))
            }
        }
    }

    @Test fun `joined Codex changes use file kinds to mark bare contents and preserve hunks`() {
        val metadata = Json.parseToJsonElement("""{"changes":[
            {"path":"new.md","kind":{"type":"add"},"diff":"# Title\n- bullet\n"},
            {"path":"old.md","kind":"delete","diff":"one\ntwo\n"},
            {"path":"marked.md","kind":"add","diff":"@@ -0,0 +1 @@\n+only"}]}""")
        val joined = "--- new.md\n+++ new.md\n# Title\n- bullet\n--- old.md\n+++ old.md\none\ntwo\n" +
            "--- marked.md\n+++ marked.md\n@@ -0,0 +1 @@\n+only"
        val item = ChatItem("patch", "t1", "tool", "file_change", status = "completed", diff = joined,
            metadata = metadata, timestamp = time)
        val files = TurnChangedFilesRules.extractFromItems(listOf(item))
        assertEquals(listOf(Triple("new.md", 2, 0), Triple("old.md", 0, 2), Triple("marked.md", 1, 0)),
            files.map { Triple(it.path, it.additions, it.deletions) })
        assertEquals(listOf("+# Title\n+- bullet", "-one\n-two", "@@ -0,0 +1 @@\n+only"), files.map { it.diff })

        // Codex skips files without a body when joining the patch.
        val mixed = Json.parseToJsonElement("""{"changes":[
            {"path":"new.md","kind":"add","diff":"# Title\n- bullet\n"},
            {"path":"old.md","kind":"delete","diff":"one\ntwo\n"},
            {"path":"empty.md","kind":"delete"}]}""")
        val partial = item.copy(metadata = mixed, diff = joined.substringBefore("--- marked.md"))
        assertEquals(files.take(2) + TurnChangedFile("empty.md", "empty.md", 0, 0, ""),
            TurnChangedFilesRules.extractFromItems(listOf(partial)))
        for (change in listOf(item, partial)) {
            val inline = requireNotNull(ToolCallRules.itemDiff(change))
            val drawer = ChangeRules.latestTurn(listOf(change)).single().second
            assertEquals(inline, drawer)
            val expected = if (change === item) files else files.take(2)
            assertEquals(expected.sumOf { it.additions + it.deletions }, DiffRules.summarize(drawer).changed)
            val parts = DiffRules.files(inline)
            assertEquals(expected.map { it.path }, parts.map { it.first })
            for ((file, part) in expected.zip(parts)) {
                assertTrue(part.second.endsWith(file.diff))
                val summary = DiffRules.summarize(part.second)
                assertEquals(file.additions to file.deletions, summary.added to summary.removed)
            }
        }
    }

    @Test fun `a change is headed by its file once`() {
        val metadata = Json.parseToJsonElement("""{"changes":[{"path":"/w/shop/src/a.ts","kind":{"type":"update"},"diff":"@@ -1 +1 @@\n-a\n+b"}]}""")
        val inline = ToolCallRules.itemDiff(ChatItem("patch", "t1", "tool", "file_change", status = "completed", metadata = metadata, timestamp = time))
        assertEquals("--- /w/shop/src/a.ts\n+++ /w/shop/src/a.ts\n@@ -1 +1 @@\n-a\n+b", inline)
        val (path, patch) = DiffRules.files(inline!!).single()
        assertEquals("src/a.ts" to "@@ -1 +1 @@\n-a\n+b", ToolCallRules.within("/w/shop", path!!) to DiffRules.withoutFileNames(patch))
        assertEquals("new file mode 100644\n@@ -0,0 +1 @@\n+x", DiffRules.withoutFileNames(
            "diff --git a/n b/n\nnew file mode 100644\nindex 0..1\n--- /dev/null\n+++ b/n\n@@ -0,0 +1 @@\n+x"))
        assertEquals("rename from a\nrename to b\n@@ -1 +1 @@\n-x\n+y", DiffRules.withoutFileNames(
            "diff --git a/a b/b\nrename from a\nrename to b\n--- a/a\n+++ b/b\n@@ -1 +1 @@\n-x\n+y"))
        // Nothing else says what happened to the file, or it is a removed `-- comment`.
        for (whole in listOf("diff --git a/a b/b\nrename from a\nrename to b", "--- a\n+++ a", "--- old.ts\n+++ new.ts\n@@\n-a\n+b",
            "--- comment\n-select 1;", "+++ i;\n+x", "-a\n--- b\n+++ c", ""))
            assertEquals(whole, DiffRules.withoutFileNames(whole))
    }

    @Test fun `mixed Codex metadata keeps named hunks without paths or bodies and unmatched files once`() {
        val two = "--- a/two.kt\n+++ b/two.kt\n@@ -1 +1 @@\n-old\n+new"
        val patch = "--- one.kt\n+++ one.kt\n+one\n$two"
        val first = """{"path":"one.kt","diff":"+one"}"""
        val second = """{"diff":"--- a/two.kt\n+++ b/two.kt\n@@ -1 +1 @@\n-old\n+new"}"""
        val item = ChatItem("patch", "t1", "tool", "file_change", status = "completed", diff = patch,
            metadata = Json.parseToJsonElement("""{"changes":[$first,$second]}"""), timestamp = time)
        val pair = TurnChangedFilesRules.extractFromItems(listOf(item))
        assertEquals(listOf(Triple("one.kt", 1, 0), Triple("two.kt", 1, 1)),
            pair.map { Triple(it.path, it.additions, it.deletions) })
        assertEquals(listOf("+one", two), pair.map { it.diff })

        val joined = "$patch\n--- three.kt\n+++ three.kt\n+three\n--- four.kt\n+++ four.kt\n-four"
        val mixed = item.copy(diff = joined, metadata = Json.parseToJsonElement(
            """{"changes":[$first,$second,{"path":"three.kt"}]}"""))
        val whole = mixed.copy(id = "all", kind = "diff", metadata = null)
        val expected = listOf(Triple("one.kt", 1, 0), Triple("two.kt", 1, 1), Triple("three.kt", 1, 0), Triple("four.kt", 0, 1))
        for (items in listOf(listOf(mixed), listOf(mixed, whole))) {
            assertEquals(expected, TurnChangedFilesRules.extractFromItems(items).map { Triple(it.path, it.additions, it.deletions) })
        }
        val inline = requireNotNull(ToolCallRules.itemDiff(mixed))
        assertEquals(inline, ChangeRules.latestTurn(listOf(mixed)).single().second)
        assertEquals(expected.map { it.first }, DiffRules.files(inline).map { it.first })
        assertTrue(inline.contains(two))
    }

    @Test fun `path-only metadata keeps the joined patch`() {
        val paths = Json.parseToJsonElement("""{"changes":[{"path":"one.kt"},{"path":"two.kt"}]}""")
        val patch = "--- one.kt\n+++ one.kt\n+one\n--- two.kt\n+++ two.kt\n-two"
        val item = ChatItem("patch", "t1", "tool", "file_change", status = "completed", diff = patch,
            metadata = paths, timestamp = time)
        val fallback = TurnChangedFilesRules.extractFromItems(listOf(item))
        assertEquals(listOf(Triple("one.kt", 1, 0), Triple("two.kt", 0, 1)),
            fallback.map { Triple(it.path, it.additions, it.deletions) })
    }
}

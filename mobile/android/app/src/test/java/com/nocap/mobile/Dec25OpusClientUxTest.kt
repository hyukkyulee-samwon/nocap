package com.nocap.mobile

import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.unit.IntSize
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import com.nocap.mobile.ui.bots.BotsSearchRules
import com.nocap.mobile.ui.bots.formatNeedsYouItemContext
import java.text.Normalizer
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** The turn's changed files, diff end markers, images in replies, multi-question approvals, and search on the Bots tab. */
class Dec25OpusClientUxTest {

    // region Changed files

    private fun item(
        id: String, kind: String, turn: String? = "t1", role: String = "assistant", text: String = "", title: String? = null,
        status: String? = "completed", toolName: String? = null, diff: String? = null, metadata: String? = null,
    ) = ChatItem(id = id, turnId = turn, role = role, kind = kind, text = text, title = title, status = status, toolName = toolName,
        diff = diff, metadata = metadata?.let(Json::parseToJsonElement), timestamp = "2026-12-25T00:00:00Z")

    private fun user(id: String, turn: String? = "t1") = item(id, "message", turn, role = "user", text = "Please")
    private fun reply(id: String, turn: String? = "t1") = item(id, "message", turn, text = "Done")
    private fun change(id: String, path: String, turn: String? = "t1", status: String? = "completed", lines: String = "-old $id\n+new $id") =
        item(id, "file_change", turn, status = status, diff = patch(path, lines))

    private fun patch(path: String, lines: String) = "--- a/$path\n+++ b/$path\n@@ -1 +1 @@\n$lines"

    private fun changed(vararg items: ChatItem) = TurnChangedFilesRules.extractFromItems(items.toList())
    private fun List<TurnChangedFile>.counts() = map { Triple(it.path, it.additions, it.deletions) }
    private fun Map<Int, List<TurnChangedFile>>.paths() = mapValues { (_, files) -> files.map { it.path } }

    @Test fun `one file diff gives its path and line counts`() {
        val diff = """
            diff --git a/src/Main.kt b/src/Main.kt
            index 1111111..2222222 100644
            --- a/src/Main.kt
            +++ b/src/Main.kt
            @@ -1,3 +1,4 @@
             fun main() {
            -    println("old")
            +    println("new")
            +    println("more")
             }
        """.trimIndent()
        val file = changed(item("1", "file_change", diff = diff)).single()
        assertEquals("src/Main.kt", file.path)
        assertEquals(ToolCallRules.shortPath("src/Main.kt"), file.shortPath)
        assertEquals(2, file.additions)
        assertEquals(1, file.deletions)
        assertTrue("+    println(\"more\")" in file.diff)
    }

    @Test fun `a diff of several files gives each of them, added and deleted ones too`() {
        val diff = """
            diff --git a/src/A.kt b/src/A.kt
            --- a/src/A.kt
            +++ b/src/A.kt
            @@ -1 +1 @@
            -a
            +b
            diff --git a/src/New.kt b/src/New.kt
            new file mode 100644
            --- /dev/null
            +++ b/src/New.kt
            @@ -0,0 +1,2 @@
            +one
            +two
            diff --git a/src/Gone.kt b/src/Gone.kt
            deleted file mode 100644
            --- a/src/Gone.kt
            +++ /dev/null
            @@ -1 +0,0 @@
            -gone
        """.trimIndent()
        assertEquals(listOf(Triple("src/A.kt", 1, 1), Triple("src/New.kt", 2, 0), Triple("src/Gone.kt", 0, 1)),
            changed(item("1", "diff", diff = diff)).counts())
    }

    @Test fun `metadata changes name the files when the item has no diff`() {
        val files = changed(item("1", "file_change", title = "File change", metadata = """{"changes":[
            {"path":"src/A.kt","diff":"@@ -1 +1,2 @@\n-a\n+b\n+c"},
            {"path":"src/B.kt","diff":"@@ -3 +3 @@\n-x\n+y"}]}"""))
        assertEquals(listOf(Triple("src/A.kt", 2, 1), Triple("src/B.kt", 1, 1)), files.counts())
        assertTrue("+c" in files[0].diff)
    }

    @Test fun `an added or deleted file sent as bare text counts every line`() {
        val files = changed(item("1", "file_change", metadata = """{"changes":[
            {"path":"docs/new.md","kind":{"type":"add"},"diff":"# Title\n- a bullet, not a removed line\n"},
            {"path":"docs/old.md","kind":"delete","diff":"one\n+ two\n"},
            {"path":"docs/marked.md","kind":"add","diff":"@@ -0,0 +1 @@\n+only"}]}"""))
        assertEquals(listOf(Triple("docs/new.md", 2, 0), Triple("docs/old.md", 0, 2), Triple("docs/marked.md", 1, 0)), files.counts())
        assertEquals("+# Title\n+- a bullet, not a removed line", files[0].diff)
    }

    @Test fun `a change without a diff is still listed by the path it names`() {
        val byMetadata = changed(item("1", "file_change", title = "File change", metadata = """{"path":"src/A.kt"}""")).single()
        assertEquals(TurnChangedFile("src/A.kt", ToolCallRules.shortPath("src/A.kt"), 0, 0, ""), byMetadata)
        assertEquals("src/B.kt", changed(item("1", "file_change", title = "src/B.kt")).single().path)
        assertEquals("src/B.kt", changed(item("1", "file_change", title = "Edited src/B.kt")).single().path)
        assertEquals("Makefile", changed(item("1", "file_change", title = "Makefile")).single().path)
        for (title in listOf("File change", "Edit", "Edited 3 files", "파일 변경", "")) {
            assertEquals(title, emptyList<TurnChangedFile>(), changed(item("1", "file_change", title = title)))
        }
    }

    @Test fun `Claude edits and writes count as changes, and reads and commands do not`() {
        val files = changed(
            item("1", "tool_call", toolName = "Edit",
                metadata = """{"input":{"file_path":"/repo/src/Main.kt","old_string":"old line","new_string":"new line\nsecond line"}}"""),
            item("2", "tool_call", toolName = "Write", metadata = """{"input":{"file_path":"/repo/src/New.kt","content":"one\ntwo\nthree"}}"""),
            item("3", "tool_call", toolName = "Read", metadata = """{"input":{"file_path":"/repo/src/Read.kt"}}"""),
            item("4", "command", diff = null, text = "-a\n+b"),
        )
        assertEquals(listOf(Triple("/repo/src/Main.kt", 2, 1), Triple("/repo/src/New.kt", 3, 0)), files.counts())
    }

    @Test fun `edits to one file add up under one path, in the order they were first made`() {
        val first = patch("src/A.kt", "-a\n+b\n+c")
        val second = "@@ -9 +9 @@\n-d\n+e"
        val files = changed(
            item("1", "file_change", diff = first),
            change("2", "src/B.kt"),
            item("3", "file_change", metadata = """{"changes":[{"path":"./src//A.kt","diff":"@@ -9 +9 @@\n-d\n+e"}]}"""),
            item("4", "file_change", metadata = """{"path":"src/A.kt"}"""),
        )
        assertEquals(listOf(Triple("src/A.kt", 3, 2), Triple("src/B.kt", 1, 1)), files.counts())
        assertEquals("$first\n$second", files[0].diff)
    }

    @Test fun `a change that was not applied is left out`() {
        val refused = listOf("failed", "error", "declined", "denied", "rejected", "FAILED")
        assertEquals(emptyList<TurnChangedFile>(), changed(*refused.map { change(it, "src/$it.kt", status = it) }.toTypedArray()))
        assertEquals(listOf("src/A.kt"), changed(change("1", "src/No.kt", status = "Declined"), change("2", "src/A.kt", status = null)).map { it.path })
    }

    @Test fun `a diff of the whole turn does not count its edits twice`() {
        val edits = arrayOf(
            item("1", "file_change", metadata = """{"changes":[{"path":"/repo/src/A.kt","diff":"@@ -1 +1 @@\n-alpha\n+beta"}]}"""),
            item("2", "file_change", metadata = """{"changes":[{"path":"/repo/src/A.kt","diff":"@@ -1 +1 @@\n-beta\n+gamma"}]}"""),
            item("3", "file_change", metadata = """{"changes":[{"path":"/tmp/notes.txt","diff":"@@ -1 +1 @@\n-one\n+two"}]}"""),
        )
        val whole = item("4", "diff", title = "Diff", diff = patch("src/A.kt", "-alpha\n+gamma"))
        assertEquals(setOf(Triple("src/A.kt", 1, 1), Triple("/tmp/notes.txt", 1, 1)), changed(*edits, whole).counts().toSet())
        // One that says something new is an edit of its own.
        val another = item("5", "diff", diff = patch("src/A.kt", "+delta\n+epsilon"))
        assertEquals(listOf(Triple("src/A.kt", 3, 1)), changed(change("6", "src/A.kt"), another).counts())
    }

    @Test fun `each finished turn is keyed by its last row`() {
        val rows = listOf(
            listOf(user("u1")), listOf(change("a", "src/A.kt")), listOf(reply("m1")),
            listOf(user("u2", "t2")), listOf(reply("m2", "t2")),
            listOf(user("u3", "t3")), listOf(item("c", "command", "t3"), change("b", "src/B.kt", "t3")), listOf(reply("m3", "t3")),
        )
        val all = mapOf(2 to listOf("src/A.kt"), 7 to listOf("src/B.kt"))
        val finished = mapOf(2 to listOf("src/A.kt"))
        assertEquals(all, TurnChangedFilesRules.byCompletedTurnEndRow(rows, isWorking = false, activeTurnId = null).paths())
        assertEquals(all, TurnChangedFilesRules.byCompletedTurnEndRow(rows, isWorking = false, activeTurnId = "t3").paths())
        assertEquals(finished, TurnChangedFilesRules.byCompletedTurnEndRow(rows, isWorking = true, activeTurnId = "t3").paths())
        assertEquals(finished, TurnChangedFilesRules.byCompletedTurnEndRow(rows, isWorking = true, activeTurnId = null).paths())
        assertEquals(emptyMap<Int, List<TurnChangedFile>>(), TurnChangedFilesRules.byCompletedTurnEndRow(emptyList(), true, null))
    }

    @Test fun `a switch to another CLI leaves the files with the turn above it`() {
        val switched = item("s", "artifact", turn = null, text = "Codex → Claude", title = "cli_switch")
        val rows = listOf(listOf(user("u1")), listOf(change("a", "src/A.kt")), listOf(reply("m1")), listOf(switched))
        val after = rows + listOf(listOf(user("u2", "t2")), listOf(change("b", "src/B.kt", "t2")))
        assertEquals(mapOf(2 to listOf("src/A.kt")), TurnChangedFilesRules.byCompletedTurnEndRow(rows, false, null).paths())
        assertEquals(mapOf(2 to listOf("src/A.kt"), 5 to listOf("src/B.kt")), TurnChangedFilesRules.byCompletedTurnEndRow(after, false, null).paths())
    }

    @Test fun `rows without a turn id are told apart by the messages between them`() {
        val rows = listOf(
            listOf(user("u1", null)), listOf(change("a", "src/A.kt", null)), listOf(change("b", "src/B.kt", null)), listOf(reply("m1", null)),
            listOf(user("u2", null)), listOf(change("c", "src/C.kt", null)),
        )
        val first = 3 to listOf("src/A.kt", "src/B.kt")
        assertEquals(mapOf(first, 5 to listOf("src/C.kt")), TurnChangedFilesRules.byCompletedTurnEndRow(rows, false, null).paths())
        assertEquals(mapOf(first), TurnChangedFilesRules.byCompletedTurnEndRow(rows, true, null).paths())
        // The thread knows the turn, its rows do not yet.
        assertEquals(mapOf(first), TurnChangedFilesRules.byCompletedTurnEndRow(rows, true, "t9").paths())
    }

    @Test fun `a message sent into a turn does not split it, and one that opens the next turn does not reopen it`() {
        val steered = listOf(listOf(user("u1")), listOf(change("a", "src/A.kt")), listOf(user("u2")), listOf(change("b", "src/B.kt")))
        assertEquals(mapOf(3 to listOf("src/A.kt", "src/B.kt")), TurnChangedFilesRules.byCompletedTurnEndRow(steered, false, null).paths())

        val asked = steered.take(2) + listOf(listOf(user("u2", null)))
        val done = mapOf(1 to listOf("src/A.kt"))
        assertEquals(done, TurnChangedFilesRules.byCompletedTurnEndRow(asked, true, null).paths())
        assertEquals(done, TurnChangedFilesRules.byCompletedTurnEndRow(asked, true, "t2").paths())
        assertEquals(emptyMap<Int, List<String>>(), TurnChangedFilesRules.byCompletedTurnEndRow(asked, true, "t1").paths())
        assertEquals(emptyMap<Int, List<String>>(), TurnChangedFilesRules.byCompletedTurnEndRow(steered.take(3), true, null).paths())
    }

    // endregion
    // region End-of-file marker

    @Test fun `the marker is recognised only where a diff writes it`() {
        for (line in listOf("\\ No newline at end of file", "\\ NO NEWLINE AT END OF FILE", "\\ No newline at end of file\r",
            "\\ 파일 끝에 개행 문자가 없음")) assertTrue(line, isNoNewlineAtEofDiffLine(line))
        for (line in listOf("+\\ No newline at end of file", " \\ No newline at end of file", "No newline at end of file",
            "\\ something else", "\\", "")) assertFalse(line, isNoNewlineAtEofDiffLine(line))
    }

    @Test fun `the marker is neither an addition nor a deletion`() {
        val diff = patch("VERSION", "-1.9.3\n\\ No newline at end of file\n+1.9.31\n\\ No newline at end of file\r")
        val kinds = classifyExtendedDiffLines(diff)
        assertEquals(listOf(ExtendedDiffLineKind.Header, ExtendedDiffLineKind.Header, ExtendedDiffLineKind.Hunk,
            ExtendedDiffLineKind.Removed, ExtendedDiffLineKind.NoNewlineAtEof,
            ExtendedDiffLineKind.Added, ExtendedDiffLineKind.NoNewlineAtEof), kinds)
        assertEquals(listOf(Triple("VERSION", 1, 1)), changed(item("1", "file_change", diff = diff)).counts())
    }

    @Test fun `every other line keeps the kind it had`() {
        val diff = patch("src/A.kt", " same\n-old\n+\\ No newline at end of file\n+new")
        val summary = DiffRules.summarize(diff)
        val kinds = classifyExtendedDiffLines(diff)
        assertEquals(summary.kinds.map { it.name }, kinds.map { it.name })
        assertEquals(summary.added, kinds.count { it == ExtendedDiffLineKind.Added })
        assertEquals(summary.removed, kinds.count { it == ExtendedDiffLineKind.Removed })
        assertEquals(2, summary.added)
    }

    // endregion
    // region Images in Markdown

    private fun sources(markdown: String) = MarkdownImageRules.extractImages(markdown).map { it.src }

    @Test fun `images are found in paragraphs, lists, quotes and table cells`() {
        val markdown = """
            Before ![one](https://x.dev/1.png) and ![two](https://x.dev/2.png "Second") after.

            - item ![three](https://x.dev/3.png)
              1. nested ![four](https://x.dev/4.png)

            > quoted ![five](https://x.dev/5.png)

            | Before | After |
            |---|---|
            | ![six](https://x.dev/6.png) | text ![seven](https://x.dev/7.png) |
        """.trimIndent()
        assertEquals((1..7).map { "https://x.dev/$it.png" }, sources(markdown))
        assertEquals(listOf("one", "two", "three", "four", "five", "six", "seven"), MarkdownImageRules.extractImages(markdown).map { it.alt })
        assertEquals(MarkdownImageRef("two", "https://x.dev/2.png", "Second"), MarkdownImageRules.extractImages(markdown)[1])
    }

    @Test fun `addresses may be in angle brackets, hold brackets of their own, or be escaped`() {
        assertEquals(listOf(MarkdownImageRef("a", "https://x.dev/a b.png")), MarkdownImageRules.extractImages("![a](<https://x.dev/a b.png>)"))
        assertEquals(listOf("https://x.dev/a_(1)_(b).png"), sources("![a](https://x.dev/a_(1)_(b).png)"))
        assertEquals(listOf(MarkdownImageRef("a [b] c", "https://x.dev/a.png", "it's")),
            MarkdownImageRules.extractImages("![a [b] c]( https://x.dev/a.png  \"it's\" )"))
        assertEquals(listOf(MarkdownImageRef("a|b", "https://x.dev/?q=1|2")), MarkdownImageRules.extractImages("| ![a\\|b](https://x.dev/?q=1\\|2) |"))
        assertEquals(listOf("https://ci.dev/badge.svg"), sources("[![Build](https://ci.dev/badge.svg)](https://ci.dev)"))
        for (text in listOf("![a](https://x.dev/a.png", "![a]", "![a]()", "![a](https://x.dev/a b.png)", "[a](https://x.dev/a.png)",
            "\\![a](https://x.dev/a.png)", "![a\n\nb](https://x.dev/a.png)")) assertEquals(text, emptyList<String>(), sources(text))
    }

    @Test fun `nothing in a code block or between backticks is an image`() {
        val image = "![no](https://x.dev/no.png)"
        for (code in listOf(
            "```\n$image\n```", "```markdown\n$image\n```", "~~~\n$image\n~~~", "~~~~\n~~~\n$image\n~~~~", "````\n```\n$image\n```\n````",
            "- step\n\n  ```\n  $image\n  ```", "> ```\n> $image\n> ```", "```\n$image", "`$image`", "`` a ` $image ``", "`a\n$image`", "| `$image` |",
        )) assertEquals(code, emptyList<String>(), sources(code))
        for (closed in listOf("```\n$image\n```", "~~~~\n~~~\n$image\n~~~~", "> ```\n> $image\n> ```", "`$image`")) {
            assertEquals(closed, listOf("https://x.dev/yes.png"), sources("$closed\n\n![yes](https://x.dev/yes.png)"))
        }
    }

    @Test fun `text that only looks like code does not hide an image`() {
        val image = "![yes](https://x.dev/yes.png)"
        for (text in listOf("a ` stray $image", "```inline``` $image", "`` a ` $image", "| ` | $image | ` |", "> ```\n> code\n\n$image", "\\`$image\\`")) {
            assertEquals(text, listOf("https://x.dev/yes.png"), sources(text))
        }
    }

    @Test fun `unfinished images do not make the scan slow`() {
        val started = System.nanoTime()
        assertEquals(emptyList<String>(), sources("![".repeat(20_000)) + sources("![a](".repeat(20_000)) + sources("![a](x \"".repeat(10_000)))
        assertTrue("took ${(System.nanoTime() - started) / 1_000_000} ms", System.nanoTime() - started < 5_000_000_000L)
    }

    private val attachment = "6f1c2a34-9b7d-4e21-8c55-0a1b2c3d4e5f"

    @Test fun `only web, inline and attachment sources are safe`() {
        for (src in listOf("https://x.dev/a.png", "http://x.dev/a.png", "HTTPS://x.dev/a..b.png?next=../c", "data:image/png;base64,iVBORw0KGgo=",
            "data:image/svg+xml;base64,PHN2Zz4=", "attachment:$attachment", "/api/chat/attachments/$attachment",
            "/api/remote/chat/attachments/$attachment")) assertTrue(src, MarkdownImageRules.isSafeImageSource(src))
        for (src in listOf("", "  ", "file:///etc/hosts", "javascript:alert(1)", "content://media/1", "intent://x#Intent;end", "x.png", "/etc/hosts",
            "../a.png", "//x.dev/a.png", "https://", "https:///a.png", "https://x.dev/../a.png", "https://x.dev/%2E%2e/a.png", "https://x.dev/\u0000a.png",
            "data:text/html;base64,PGI+", "data:image/png,raw", "data:image/png;base64,", "attachment:", "attachment:../$attachment",
            "/api/chat/attachments/../$attachment", "/api/chat/attachments/$attachment/../x", "/api/remote/chat/attachments/%2e%2e",
            "/api/chat/other/$attachment")) assertFalse(src, MarkdownImageRules.isSafeImageSource(src))
    }

    @Test fun `an attachment source gives its id`() {
        for (prefix in listOf("attachment:", "/api/chat/attachments/", "/api/remote/chat/attachments/")) {
            assertEquals(attachment, MarkdownImageRules.attachmentIdOrNull("$prefix$attachment"))
            assertNull(MarkdownImageRules.attachmentIdOrNull("${prefix}a/$attachment"))
        }
        assertNull(MarkdownImageRules.attachmentIdOrNull("https://x.dev/api/chat/attachments/$attachment"))
        assertNull(MarkdownImageRules.attachmentIdOrNull("https://x.dev/a.png"))
    }

    private fun parts(markdown: String) = MarkdownImageRules.parts(markdown, "Image").map { part -> part.text to part.images.map { it.alt } }

    @Test fun `images show below the block they were written in`() {
        assertEquals(listOf("Intro" to listOf("a"), "Outro" to emptyList()), parts("Intro\n\n![a](https://x.dev/a.png)\n\nOutro"))
        assertEquals(listOf("" to listOf("a", "b"), "*Caption*" to emptyList()),
            parts("![a](https://x.dev/a.png)\n![b](https://x.dev/b.png)\n*Caption*"))
        assertEquals(listOf("Intro" to listOf("a", "b"), "Outro" to emptyList()),
            parts("Intro\n\n![a](https://x.dev/a.png)\n\n![b](https://x.dev/b.png)\n\nOutro"))
        assertEquals(listOf("See ▣ a here" to listOf("a"), "```\ncode\n```\n\nEnd" to emptyList()),
            parts("See ![a](https://x.dev/a.png) here\n```\ncode\n```\n\nEnd"))
        assertEquals(listOf("| Before | After |\n|---|---|\n| ▣ x\\|y | ▣ Image |" to listOf("x|y", ""), "Next" to emptyList()),
            parts("| Before | After |\n|---|---|\n| ![x\\|y](https://x.dev/1.png) | ![](https://x.dev/2.png) |\n\nNext"))
    }

    @Test fun `a list is not cut in two, and an unsafe image is left as written`() {
        assertEquals(listOf("1. one\n\n   ▣ a\n\n2. two ▣ b" to listOf("a", "b"), "After" to emptyList()),
            parts("1. one\n\n   ![a](https://x.dev/a.png)\n\n2. two ![b](https://x.dev/b.png)\n\nAfter"))
        val unsafe = "A ![x](file:///x.png) and ![y](images/y.png)"
        assertEquals(listOf(unsafe to emptyList<String>()), parts(unsafe))
    }

    @Test fun `zooming stays within its limits and keeps the picture on screen`() {
        val screen = IntSize(1000, 2000)
        val middle = Offset(500f, 1000f)
        assertEquals(5f, ImageZoom().moved(9f, Offset.Zero, middle, screen).scale, 0f)
        assertEquals(ImageZoom(), ImageZoom(2f, Offset(40f, 0f)).moved(0.1f, Offset(9f, 9f), middle, screen))
        assertEquals(ImageZoom(2.5f), ImageZoom().toggled(middle, screen))
        assertEquals(ImageZoom(), ImageZoom(1.2f, Offset(3f, 4f)).toggled(middle, screen))
        // A point under the fingers stays there, and no drag pulls the edge past the screen's.
        assertEquals(Offset(-100f, 0f), ImageZoom().moved(2f, Offset.Zero, middle + Offset(100f, 0f), screen).offset)
        assertEquals(Offset(500f, -1000f), ImageZoom(2f).moved(1f, Offset(9000f, -9000f), middle, screen).offset)
    }

    // endregion
    // region Questions

    private fun question(id: String = "q", many: Boolean = false, vararg labels: String) = UserInputQuestion(
        id = id, header = "", question = "Which?", isSecret = false, multiSelect = many, options = labels.map { UserInputOption(it, null) })

    @Test fun `progress counts the questions that have an answer`() {
        val questions = listOf(question("a", false, "x"), question("b", true, "x", "y"), question("c"))
        fun progress(vararg answers: Pair<String, List<String>>) = ApprovalQuestionRules.progress(questions, mapOf(*answers))
        assertEquals("0 of 3 answered", progress().formatLabel(korean = false))
        assertEquals("3개 중 0개 응답됨", progress().formatLabel(korean = true))
        assertEquals("1 of 3 answered", progress("a" to listOf("x"), "c" to listOf("   ")).formatLabel(korean = false))
        val two = progress("a" to listOf("x"), "b" to listOf("x", "y"), "gone" to listOf("x"))
        assertEquals(QuestionAnswerProgress(2, 3), two)
        assertEquals("3개 중 2개 응답됨", two.formatLabel(korean = true))
        assertFalse(two.allAnswered)
        val all = progress("a" to listOf("x"), "b" to listOf("y"), "c" to listOf("typed"))
        assertEquals("3 of 3 answered", all.formatLabel(korean = false))
        assertTrue(all.allAnswered)
        assertTrue(all.isMultiQuestion)
        assertFalse(ApprovalQuestionRules.progress(questions.take(1), emptyMap()).isMultiQuestion)
        assertTrue(ApprovalQuestionRules.progress(emptyList(), emptyMap()).allAnswered)
    }

    @Test fun `offered labels go back as they came and typed answers are trimmed`() {
        val options = question("q", true, " 가 ", "나")
        assertEquals(listOf(" 가 ", "나", "다른 답"), options.wireAnswers(listOf(" 가 ", "나", "  다른 답 ", "   ")))
        assertEquals(listOf("typed"), question().wireAnswers(listOf(" typed ", " ")))
    }

    @Test fun `one choice is either an offered label or the typed one`() {
        val one = question("q", false, " 가 ", "나")
        assertEquals(listOf(" 가 "), ApprovalQuestionRules.composeAnswers(one, listOf(" 가 ", "나"), otherSelected = false, otherText = "ignored"))
        assertEquals(listOf("직접 쓴 답"), ApprovalQuestionRules.composeAnswers(one, listOf(" 가 "), otherSelected = true, otherText = "  직접 쓴 답 "))
        assertEquals(emptyList<String>(), ApprovalQuestionRules.composeAnswers(one, listOf(" 가 "), otherSelected = true, otherText = "  "))
        assertEquals(emptyList<String>(), ApprovalQuestionRules.composeAnswers(one, emptyList(), otherSelected = false, otherText = ""))
    }

    @Test fun `several choices keep the offered labels beside the typed one`() {
        val many = question("q", true, " 가 ", "나")
        assertEquals(listOf(" 가 ", "나", "custom"), ApprovalQuestionRules.composeAnswers(many, listOf(" 가 ", "나"), true, " custom "))
        assertEquals(listOf(" 가 ", "나"), ApprovalQuestionRules.composeAnswers(many, listOf(" 가 ", "나"), false, " custom "))
        assertEquals(listOf("나"), ApprovalQuestionRules.composeAnswers(many, listOf("나"), true, "나"))
        // Unanswered until the field has text or "Other" is unchecked again.
        val waiting = ApprovalQuestionRules.composeAnswers(many, listOf("나"), otherSelected = true, otherText = " ")
        assertEquals(emptyList<String>(), waiting)
        assertFalse(ApprovalQuestionRules.progress(listOf(many), mapOf("q" to waiting)).allAnswered)
    }

    @Test fun `a question without options takes the typed text`() {
        assertEquals(listOf("typed"), ApprovalQuestionRules.composeAnswers(question(), emptyList(), false, " typed "))
        assertEquals(listOf("typed"), ApprovalQuestionRules.composeAnswers(question(), listOf(" typed "), false, ""))
        assertEquals(emptyList<String>(), ApprovalQuestionRules.composeAnswers(question(), emptyList(), true, "  "))
    }

    // endregion
    // region Bots

    private fun bot(id: String, name: String, project: String = "", model: String? = null, description: String? = null) = RemoteBotSummary(
        id = id, name = name, description = description, provider = Provider.Claude, model = model, wireProject = project)

    private fun decision(
        id: String, botName: String = "Nightly Audit", project: String? = "nocap", title: String = "Apply this patch?",
        summary: String = "", diff: String? = null, branch: String? = null,
    ) = RemoteNeedsYouItem(id = id, botId = "bot-$id", botName = botName, provider = Provider.Codex, status = "pending", title = title,
        summary = summary, diffPreview = diff, worktreeBranch = branch, wireProject = project, createdAt = "2026-12-25T00:00:00Z")

    private val bots = listOf(
        bot("b1", "Nightly Audit", "nocap", "opus-5.6"),
        bot("b2", "문서 정리", "handbook", "sonnet-5.6", description = "Rewrites stale pages"),
    )

    private fun findBots(query: String, privacy: Boolean = false) = BotsSearchRules.filterBots(bots, query, privacy).map { it.id }

    @Test fun `bots are found by name, workspace, model and provider`() {
        assertEquals(listOf("b1", "b2"), findBots("  "))
        assertEquals(listOf("b1"), findBots("nightly"))
        assertEquals(listOf("b1"), findBots(" NOCAP "))
        assertEquals(listOf("b2"), findBots("sonnet"))
        assertEquals(listOf("b2"), findBots("stale"))
        assertEquals(listOf("b1", "b2"), findBots("claude"))
        assertEquals(emptyList<String>(), findBots("nothing like it"))
    }

    @Test fun `Hangul is found however it was typed`() {
        val decomposed = Normalizer.normalize("정리", Normalizer.Form.NFD)
        assertNotEquals("정리", decomposed)
        assertEquals(listOf("b2"), findBots("정리"))
        assertEquals(listOf("b2"), findBots(decomposed))
        val stored = listOf(decision("n1", botName = Normalizer.normalize("문서 정리", Normalizer.Form.NFD)))
        assertEquals(1, BotsSearchRules.filterNeedsYou(stored, "문서").size)
    }

    private val decisions = listOf(
        decision("n1", summary = "Bumps the version", diff = "--- a/src/advisor.rs\n+++ b/src/advisor.rs\n@@ -1 +1 @@\n-a\n+b", branch = "bot/audit"),
        decision("n2", botName = "Release Bot", project = "handbook", title = "Publish the draft?"),
    )

    private fun findDecisions(query: String, privacy: Boolean = false) =
        BotsSearchRules.filterNeedsYou(decisions, query, privacy).map { it.id }

    @Test fun `decisions are found by bot, workspace, wording, branch and changed file`() {
        assertEquals(listOf("n1", "n2"), findDecisions(""))
        assertEquals(listOf("n1"), findDecisions("nightly"))
        assertEquals(listOf("n2"), findDecisions("handbook"))
        assertEquals(listOf("n2"), findDecisions("publish"))
        assertEquals(listOf("n1"), findDecisions("version"))
        assertEquals(listOf("n1"), findDecisions("bot/audit"))
        assertEquals(listOf("n1"), findDecisions("src/advisor.rs"))
        assertEquals(listOf("n1", "n2"), findDecisions("codex"))
    }

    @Test fun `privacy mode does not match what it hides`() {
        for (hidden in listOf("nocap", "handbook", "stale")) assertEquals(hidden, emptyList<String>(), findBots(hidden, privacy = true))
        for (hidden in listOf("nocap", "handbook", "publish", "version", "bot/audit", "src/advisor.rs")) {
            assertEquals(hidden, emptyList<String>(), findDecisions(hidden, privacy = true))
        }
        assertEquals(listOf("b1"), findBots("nightly", privacy = true))
        assertEquals(listOf("b2"), findBots("sonnet", privacy = true))
        assertEquals(listOf("n2"), findDecisions("release", privacy = true))
    }

    @Test fun `a decision says which bot asks and where`() {
        assertEquals("Nightly Audit · nocap", formatNeedsYouItemContext(decision("n1")))
        assertNotEquals(formatNeedsYouItemContext(decision("n1")), formatNeedsYouItemContext(decision("n1", project = "handbook")))
        assertEquals("Nightly Audit", formatNeedsYouItemContext(decision("n1", project = null)))
        assertEquals("Nightly Audit", formatNeedsYouItemContext(decision("n1", project = "  ")))
        assertEquals("bot-n1 · nocap", formatNeedsYouItemContext(decision("n1", botName = " ")))
        assertEquals("nocap", formatNeedsYouItemContext(decision("n1", botName = "").copy(botId = "")))
        val masked = formatNeedsYouItemContext(decision("n1"), privacy = true)
        assertEquals("Nightly Audit · ${QuotasFormatting.maskLabel("nocap", true)}", masked)
        assertFalse(masked, "nocap" in masked)
        assertEquals("Nightly Audit", formatNeedsYouItemContext(decision("n1", project = null), privacy = true))
    }

    // endregion
}

package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import java.io.File
import java.time.Instant
import javax.xml.parsers.DocumentBuilderFactory
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** The same cases as the Mac page's liveDirection.test.tsx, and the ones only a phone has. */
class LiveDirectionTest {
    private val start = Instant.parse("2026-01-01T00:00:00Z")
    private val open = "in_progress"
    private var clock = 0L

    private fun millis(second: Long) = start.plusSeconds(second).toEpochMilli()

    private fun make(
        id: String, kind: String = "command", text: String = "", status: String? = "completed", title: String? = null,
        tool: String? = null, command: String? = null, turn: String? = "t", role: String = "assistant", parent: String? = null,
        metadata: String? = null, second: Long = clock++,
    ) = ChatItem(id, turn, role, kind, text, title, status, tool, command, parentToolUseId = parent,
        metadata = metadata?.let(Json::parseToJsonElement), timestamp = start.plusSeconds(second).toString())

    private fun user(id: String, turn: String? = "t", second: Long = clock++) = make(id, "message", "ask", turn = turn, role = "user", second = second)
    private fun say(id: String, text: String, status: String? = "completed", metadata: String? = null) =
        make(id, "message", text, status, metadata = metadata)
    private fun think(id: String, text: String, status: String? = "completed") = make(id, "reasoning", text, status)

    /** `/usage` is answered by nocap. The agent never sees it. */
    private fun asksNocap(second: Long = clock++) = arrayOf(
        make("local:x:user", "message", "/usage", turn = null, role = "user", second = second),
        make("local:x:reply", "message", "## Usage", turn = null, second = second))

    /** A live Claude call: "completed" as soon as it is sent. */
    private fun claude(id: String, name: String, input: String = "{}", done: Boolean = true) = make(id,
        if (name == "Agent") "subagent" else "tool_call", tool = name,
        metadata = """{"block":{"type":"tool_use","name":"$name","input":$input}${if (done) ""","tool_result":{"type":"tool_result"}""" else ""}}""")

    private fun look(
        vararg items: ChatItem, provider: Provider = Provider.Antigravity, turn: String? = "t", plan: List<PlanStep> = emptyList(),
        approvals: List<ApprovalRequest> = emptyList(), stopping: Boolean = false, activity: String? = null,
        unread: Boolean = false, still: Boolean = false,
    ) = LiveDirectionRules.direction(items.toList(), provider, turn, plan, approvals, stopping = stopping, activity = activity,
        unread = unread, still = still)

    private fun approval(kind: String) = ApprovalRequest("a", "chat", provider = Provider.Codex, kind = kind, title = "", revision = 0uL, createdAt = "")

    // region Sentences and short forms

    @Test fun `the closing sentence says what comes next, without markup`() {
        for ((given, wanted) in listOf(
            "**Finding the file**\n\nIt is in two places. Reading the theme next." to "Reading the theme next.",
            "버튼이 두 곳에 있습니다. 먼저 여백 값을 한 곳으로 모으겠습니다." to "먼저 여백 값을 한 곳으로 모으겠습니다.",
            "Checked `a.ts` and [the docs](https://example.com). Now running **all** tests." to "Now running all tests.",
            "Tests pass on 3.12. Committing." to "Committing.",
            "I will check these:\n- one\n- two\n\n```sh\nmake. Test\n```" to "I will check these:",
            "1. First one\n2. Second one" to "Second one",
            "| a | b |\n|---|---|\n## Title" to null,
            "See v1.2.3 e.g. here" to "See v1.2.3 e.g. here",
            "Now I check the page.\n::browser-complete{title=\"Checked the page\"}" to "Now I check the page.",
            "*(Nothing is committed yet.)*" to "(Nothing is committed yet.)",
            "Copying *all* of src/*.rs and *.md, 2 * 3 * 4 files." to "Copying all of src/*.rs and *.md, 2 * 3 * 4 files.",
            "" to null,
        )) assertEquals(wanted, StepRules.closingSentence(given))
        assertEquals("Now the tests run.", StepRules.closingSentence("Look:\n```\n" + "run(this);\n".repeat(900) + "```\nNow the tests run."))
    }

    @Test fun `a sentence still being written does not count`() {
        assertEquals("Read the file.", StepRules.closingSentence("Read the file. Now I am loo", open = true))
        assertNull(StepRules.closingSentence("Still in the first sent", open = true))
        assertEquals("Now I look around.", StepRules.closingSentence("Read the file. Now I look around.", open = true))
    }

    @Test fun `a short sentence brings the one before it along while there is room`() {
        val cause = "원인은 주문마다 고객을 따로 읽는 부분입니다."
        val next = "한 번에 읽도록 바꾸겠습니다."
        assertEquals("$cause $next", StepRules.closingSentence("$cause $next", room = 120))
        // Hangul needs twice the room.
        assertEquals(next, StepRules.closingSentence("$cause $next", room = 60))
        assertEquals("Tests pass on 3.12. Committing.", StepRules.closingSentence("Zero. Tests pass on 3.12. Committing.", room = 120))
        val long = "Now I read the shared theme file to see its value."
        assertEquals(long, StepRules.closingSentence("Tests pass on 3.12. $long", room = 120))
    }

    @Test fun `cutting a long text never leaves half an emoji`() {
        assertEquals("a".repeat(299), StepRules.closingSentence("a".repeat(299) + "🚀 and on"))
        assertEquals("a".repeat(298) + "🚀", StepRules.closingSentence("a".repeat(298) + "🚀 and on"))
        assertEquals("a".repeat(159), StepRules.brief("a".repeat(159) + "🚀"))
        assertEquals("one two", StepRules.brief("  one\n\n two "))
        assertNull(StepRules.brief(" \n"))
        // Nor do the cuts that only spare work on a very long text.
        assertEquals("one two", StepRules.brief("one" + " ".repeat(393) + "two🚀"))
        assertEquals("a".repeat(300), StepRules.closingSentence("x🚀" + "a".repeat(5_999)))
    }

    @Test fun `the login shell around a Codex command is left out`() {
        assertEquals("rg \$a src", StepRules.bareCommand("/bin/zsh -lc \"rg \\\$a src\""))
        assertEquals("echo 'hi'", StepRules.bareCommand("bash -lc 'echo '\\''hi'\\'''"))
        assertEquals("ls -a", StepRules.bareCommand("sh -c ls -a"))
        assertEquals("git push", StepRules.bareCommand("git push"))
    }

    @Test fun `durations have words of their own in each language`() {
        assertEquals(R.string.duration_seconds to listOf(59L), durationParts(59))
        assertEquals(R.string.duration_minutes to listOf(3L, 20L), durationParts(200))
        assertEquals(R.string.duration_hours to listOf(1L, 2L), durationParts(3_725))
        assertEquals("8분 20초 동안 작업함", text("ko", "chat_worked_for", text("ko", "duration_minutes", 8, 20)))
        assertEquals("Worked for 8m 20s", text("", "chat_worked_for", text("", "duration_minutes", 8, 20)))
        assertEquals("계획 2/4" to "Plan 2/4", text("ko", "live_plan", 2, 4) to text("", "live_plan", 2, 4))
        // A phone clock that runs a little behind the Mac's does not count backwards.
        assertEquals(listOf(0L, 0L, 59L), listOf(1_500L, 1_000L, -58_999L).map { LiveDirectionRules.elapsedSeconds(it, 1_000) })
    }

    @Test fun `in large type the step has its line to itself`() {
        assertEquals(listOf(false, false, true, true), listOf(.85f, 1f, 1.15f, 2f).map(LiveDirectionRules::progressBelow))
    }

    private fun text(language: String, name: String, vararg numbers: Any): String {
        val file = File("src/main/res/values${if (language.isEmpty()) "" else "-$language"}/strings.xml")
        val strings = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(file).getElementsByTagName("string")
        val raw = (0 until strings.length).map(strings::item).single { it.attributes.getNamedItem("name").nodeValue == name }.textContent
        return raw.format(*numbers)
    }

    // endregion
    // region Where the agent is heading

    @Test fun `the goal is what the agent said last, and holds still while it thinks on`() {
        val ask = user("u")
        val next = "Searching the layouts next to see which of the two values counts."
        val early = look(ask, think("a", "Two places draw it. Searching the layouts next.", open))
        assertEquals(listOf(null, LiveState.Thinking, "Searching the layouts next."), listOf(early.goal, early.state, early.about))

        val thought = think("a", "It is drawn in two places, with a different padding in each of them. $next")
        val step = make("c", command = "grep x", title = "Search the layouts", status = open)
        val runs = look(ask, thought, step)
        assertEquals(listOf(next, LiveState.Step, R.string.doing_command, "Search the layouts", null),
            listOf(runs.goal, runs.state, runs.now, runs.about, runs.code))

        val ran = step.copy(status = "completed")
        val between = look(ask, thought, ran)
        assertEquals(listOf(next, LiveState.Thinking, null, "Search the layouts"), listOf(between.goal, between.state, between.about, between.did?.say))
        val on = look(ask, thought, ran, think("b", "Found it. Fixing the pad", open))
        assertEquals(next to "Found it.", on.goal to on.about)
        assertEquals("Found it. Fixing it.", look(ask, thought, ran, think("b", "Found it. Fixing it.")).goal)

        val told = look(ask, thought, ran, say("m", "여백을 한 곳으로 모으겠습니다."), make("d", command = "make", status = open))
        assertEquals(listOf("여백을 한 곳으로 모으겠습니다.", null, "make"), listOf(told.goal, told.about, told.code))
    }

    @Test fun `a reply under way keeps the goal while it is short, and drops it when it is long or final`() {
        val ask = user("u")
        val thought = think("a", "Everything is known now. Writing the summary.", open)
        val short = look(ask, thought, say("m", "Short", open))
        assertEquals(listOf(LiveState.Writing, R.string.live_writing, "Everything is known now. Writing the summary."),
            listOf(short.state, short.now, short.goal))
        assertNull(look(ask, thought, say("m", "x".repeat(700), open)).goal)
        val said = say("c", "Looking first.")
        assertNull(look(ask, said, say("m", "Short", "inProgress", """{"phase":"final_answer"}"""), provider = Provider.Codex).goal)
        // The thought is not over until the next tool, but the reply changed later.
        val later = thought.copy(timestamp = start.plusSeconds(90_000).toString())
        assertEquals(LiveState.Thinking, look(ask, later, say("m", "Short", open)).state)
    }

    @Test fun `a reply counts as said when a step follows it or nothing is added any more`() {
        val turn = arrayOf(user("u"), think("a", "Looking at the server first."),
            make("c", command = "make all", title = "Build everything", status = open))
        val waiting = say("m", "The build runs in the background. When it is done I deploy it to the test server. Af", open)
        // Antigravity waits for the command and never says that its message is complete.
        val busy = look(*turn, waiting)
        assertEquals(listOf("Looking at the server first.", LiveState.Step, "Build everything"), listOf(busy.goal, busy.state, busy.about))
        val still = look(*turn, waiting, still = true)
        assertEquals(listOf("When it is done I deploy it to the test server.", LiveState.Step, "Build everything"),
            listOf(still.goal, still.state, still.about))
        val long = waiting.copy(text = "Long. ".repeat(200) + "When it is done I deploy it to the test server.")
        assertEquals("When it is done I deploy it to the test server.", look(*turn, long, still = true).goal)
        // On API credits and in the older Antigravity mode a reply stays open until the turn ends.
        val over = say("m", "Found it. Now I delete the old table", open)
        val next = make("d", command = "psql", title = "Drop the old table", status = open)
        val on = look(user("u"), say("k", "First the list.", open), over, next)
        assertEquals("Found it. Now I delete the old table" to LiveState.Step, on.goal to on.state)
        val ran = look(user("u"), over, next.copy(status = "completed"))
        assertEquals(LiveState.Thinking to "Drop the old table", ran.state to ran.did?.say)
    }

    @Test fun `a final answer of Codex is not where it is heading when it goes on after it`() {
        val plan = say("a", "I compare both hotels next.", metadata = """{"phase":"commentary"}""")
        val final = say("f", "Shall I book it?", metadata = """{"phase":"final_answer"}""")
        assertEquals("I compare both hotels next.",
            look(user("u"), plan, final, make("c", command = "curl", status = "inProgress"), provider = Provider.Codex).goal)
    }

    @Test fun `Antigravity's own focus line wins over its thoughts, not over what it tells the user later`() {
        val ask = user("u")
        val focus = make("f", "artifact", "Fixing the button\nmore", title = "focus")
        val thought = think("b", "Some detail. Reading a file.")
        assertEquals("Fixing the button", look(ask, focus, thought).goal)
        assertEquals("Hm. More.", look(ask, focus, thought, say("m", "Now the tests."), think("c", "Hm. More.")).goal)
        // Updated in place, so its row can stand above the user's newer message. That one is over.
        val steered = look(ask, focus, user("v"))
        assertEquals(null to R.string.live_message_now, steered.goal to steered.notice)
    }

    @Test fun `without words the current plan step is the goal`() {
        val plan = listOf(PlanStep("Read", "completed"), PlanStep(" Fix\nit ", "inProgress"), PlanStep("Test", "pending"))
        val going = look(user("u"), plan = plan, provider = Provider.Codex)
        assertEquals("Fix it" to PlanProgress(1, 3, "Fix it"), going.goal to going.plan)
        // Between two steps it is the next one.
        assertEquals("Test", look(user("u"), plan = plan.map { if (it.status == "inProgress") it.copy(status = "completed") else it }).goal)
        val done = look(user("u"), plan = plan.map { it.copy(status = "completed") })
        assertEquals(null to PlanProgress(3, 3, null), done.goal to done.plan)
        assertNull(look(user("u")).plan)
    }

    @Test fun `a message sent during the turn is acknowledged, and older words no longer count`() {
        val before = arrayOf(user("u"), say("m", "Deleting the folder now."), make("c", command = "sleep 60", status = "inProgress"))
        val steer = user("v")
        // Codex adds the message when it reads it. Until then only the phone knows about it.
        val sent = look(*before, provider = Provider.Codex, unread = true)
        assertEquals(listOf(null, R.string.live_message_next, LiveState.Step, "sleep 60"), listOf(sent.goal, sent.notice, sent.state, sent.code))
        val read = look(*before, steer, provider = Provider.Codex)
        assertEquals(listOf(null, R.string.live_message_now, LiveState.Step, "sleep 60"), listOf(read.goal, read.notice, read.state, read.code))
        // A reply that it cuts off stays open for good.
        val half = arrayOf(user("u"), say("f", "It is fine as it", "inProgress", """{"phase":"final_answer"}"""), steer)
        val after = look(*half, provider = Provider.Codex)
        assertEquals(R.string.live_message_now to LiveState.Thinking, after.notice to after.state)
        val on = look(*half, say("n", "I look for the total."), make("d"), provider = Provider.Codex)
        assertEquals("I look for the total." to LiveState.Thinking, on.goal to on.state)
        // Antigravity stops that step, whatever its row still says.
        val cut = look(*before, steer)
        assertEquals(listOf(null, R.string.live_message_now, LiveState.Thinking), listOf(cut.goal, cut.notice, cut.state))
        val heard = look(*before, steer, think("t", "Hm", open))
        assertEquals(null to R.string.live_message_now, heard.goal to heard.notice)
        val answered = look(*before, steer, think("t", "Only explaining it then."), make("d", status = open))
        assertEquals("Only explaining it then." to null, answered.goal to answered.notice)
    }

    @Test fun `Claude has read a message once it answers to results that came after it`() {
        fun by(id: String, item: ChatItem, done: Boolean = true) = item.copy(metadata = Json.parseToJsonElement(
            """{"message":{"id":"$id"},"block":{"type":"${if (item.kind == "tool_call") "tool_use" else "text"}"}""" +
                (if (item.kind == "tool_call" && done) ""","tool_result":{}}""" else "}")))
        fun call(id: String, second: Long) = make(id, "tool_call", tool = "Bash", second = second)
        fun words(id: String, text: String) = make(id, "message", text, second = 12)
        fun said(vararg items: ChatItem) = look(*items, provider = Provider.Claude).let { it.goal ?: it.notice }
        val waits = R.string.live_message_next
        val reads = R.string.live_message_now
        val ask = user("u", second = 0)
        val steer = user("v", second = 10)
        // Sent while the first response was written: the rest of it, and the step it starts, know nothing of the message.
        val first = by("r1", make("t", "reasoning", second = 5))
        val late = by("r1", words("w", "Deploying it now."))
        val early = look(ask, first.copy(status = null, metadata = null), steer, provider = Provider.Claude)
        assertEquals(waits to LiveState.Thinking, early.notice to early.state)
        assertEquals(waits, said(ask, first, steer, late, by("r1", call("c", 12), done = false)))
        assertEquals(waits, said(ask, first, steer, late, by("r1", call("c", 250)), by("r1", call("d", 12), done = false)))
        // A call runs as soon as it is written. When it is done, the same response can still go on.
        assertEquals(waits, said(ask, first, steer, late, by("r1", call("c", 250))))
        // With the last result of a response that has ended Claude has the message, also before its next word.
        fun ended(item: ChatItem) = item.copy(metadata = JsonObject(item.metadata as JsonObject + ("response_ended" to JsonPrimitive(true))))
        val had = look(ask, first, steer, late, ended(by("r1", call("c", 250))), provider = Provider.Claude)
        assertEquals(reads to LiveState.Thinking, had.notice to had.state)
        assertEquals(waits, said(ask, first, steer, late, by("r1", call("c", 12), done = false), ended(by("r1", call("d", 250)))))
        assertEquals(reads, said(ask, first, steer, late, by("r1", call("c", 250)), by("r2", call("d", 260), done = false)))
        assertEquals("Taking it back.", said(ask, first, steer, late, by("r1", call("c", 250)), by("r2", words("x", "Taking it back."))))
        // Sent while a step ran: the next response has the message.
        assertEquals(waits, said(ask, by("r1", call("c", 5), done = false), steer))
        assertEquals(reads, said(ask, by("r1", call("c", 20)), steer, by("r2", call("d", 30), done = false)))
        // Its answer counts from its first word on.
        val word = by("r2", make("x", "message", "Taking it", second = 30)).copy(status = null)
        val answer = look(ask, by("r1", call("c", 20)), steer, word, provider = Provider.Claude)
        assertEquals(reads to LiveState.Writing, answer.notice to answer.state)
        // Sent when the results were on their way already: the response to them does not.
        assertEquals(waits, said(ask, by("r1", call("c", 5)), steer))
        assertEquals(waits, said(ask, by("r1", call("c", 5)), steer, by("r2", call("d", 30), done = false)))
        assertEquals(waits, said(ask, by("r1", call("c", 5)), steer, by("r2", call("d", 30))))
        assertEquals(reads, said(ask, by("r1", call("c", 5)), steer, ended(by("r2", call("d", 30)))))
        assertEquals(reads, said(ask, by("r1", call("c", 5)), steer, by("r2", call("d", 30)), by("r3", call("e", 40), done = false)))
    }

    @Test fun `only this phone knows of a message that Codex has not read`() {
        val sent = TrackedCommand("k", WsClientMsg.SteerTurn("k", "chat", "t", "Stop"), CommandAckState("k", true), knownItemIds = setOf("u"))
        val before = listOf(user("u"), say("m", "Deleting it."))
        assertTrue(SentTurnRules.awaitsReading(sent, "t", before))
        assertFalse(SentTurnRules.awaitsReading(sent, "t", before + user("v")))
        assertFalse("not acknowledged", SentTurnRules.awaitsReading(sent.copy(ack = null), "t", before))
        assertFalse("another turn", SentTurnRules.awaitsReading(sent, "next", before))
        assertFalse("read long ago, and no longer loaded", SentTurnRules.awaitsReading(sent, "t", before.drop(1)))
        assertFalse(SentTurnRules.awaitsReading(sent.copy(message = WsClientMsg.InterruptTurn("k", "chat", "t")), "t", before))
        assertFalse(SentTurnRules.awaitsReading(null, "t", before))
        // A command that nocap answers does not say that Codex has read the message, and is none itself.
        val usage = sent.copy(message = WsClientMsg.SteerTurn("k", "chat", "t", " /usage"))
        assertTrue(SentTurnRules.awaitsReading(sent, "t", before + asksNocap()))
        assertFalse(SentTurnRules.awaitsReading(usage, "t", before + asksNocap()))
    }

    @Test fun `a message is not forgotten when the Mac confirms it, but when Codex has read it`() {
        val steer = WsClientMsg.SteerTurn("k", "chat", "t", "Stop")
        val before = listOf(user("u"), say("m", "Deleting it."))
        fun answered(ok: Boolean) = Draft(SavedDraft()) {}.apply {
            send(SentDraft("Stop", steer, knownItemIds = setOf("u")))
            settleTurn(TrackedCommand("k", steer, CommandAckState("k", ok), knownItemIds = setOf("u")), emptyList()) { "" }
        }
        val taken = answered(ok = true)
        assertNull("nothing is on its way any more", taken.sent)
        assertTrue(SentTurnRules.awaitsReading(taken.steered, "t", before))
        assertFalse(SentTurnRules.awaitsReading(taken.steered, "t", before + user("v")))
        assertNull("refused, and back in the field", answered(ok = false).steered)
    }

    @Test fun `a plan from before the message may be what it corrected`() {
        val ask = user("u")
        val card = make("plan", "plan")
        val plan = listOf(PlanStep("Delete it", open))
        val next = user("w")
        val busy = make("e", status = open)
        val older = look(ask, card, next, busy, plan = plan)
        assertEquals(null to R.string.live_message_now, older.goal to older.notice)
        // One updated since counts, although its card stands above the message.
        assertEquals("Delete it", look(ask, card.copy(timestamp = start.plusSeconds(900_000).toString()), next, busy, plan = plan).goal)
    }

    @Test fun `a Mac session's plan counts while its running turn has a card of its own`() {
        val plan = listOf(PlanStep("Fix", open))
        val card = make("plan", "plan", turn = "old").copy(planSteps = plan)
        assertEquals(plan, LiveDirectionRules.planOf("old", plan, listOf(card)))
        assertTrue(LiveDirectionRules.planOf("t", plan, listOf(card, user("u"), make("empty", "plan"))).isEmpty())
    }

    // endregion
    // region What happens now

    @Test fun `a live Claude call runs until its result arrives, except one on its own servers`() {
        fun run(vararg items: ChatItem) = look(user("u"), *items, provider = Provider.Claude)
        val bash = """{"command":"make test","description":"Run the tests"}"""
        val runs = run(claude("b", "Bash", bash, done = false))
        assertEquals(listOf(LiveState.Step, R.string.doing_command, "Run the tests"), listOf(runs.state, runs.now, runs.about))
        val ran = run(claude("b", "Bash", bash))
        assertEquals(LiveState.Thinking to "Run the tests", ran.state to ran.did?.say)
        val two = run(claude("r", "Read", """{"file_path":"/a.ts"}""", done = false), claude("g", "Grep", """{"pattern":"x"}""", done = false))
        assertEquals(listOf(R.string.doing_search, "x", null, 1), listOf(two.now, two.code, two.about, two.more))
        assertEquals(LiveState.Thinking, run(make("w", "tool_call", tool = "WebSearch", metadata = """{"block":{"type":"server_tool_use"}}""")).state)
        assertEquals("order_list · server/api", run(claude("g", "Grep", """{"pattern":"order_list","path":"/tmp/shop/server/api"}""", done = false)).code)
        assertEquals("api/orders.py", run(claude("r", "Read", """{"file_path":"/tmp/shop/server/api/orders.py"}""", done = false)).code)
        val unknown = run(claude("m", "mcp__shop__orders", done = false))
        assertEquals(R.string.doing_tool to "mcp__shop__orders", unknown.now to unknown.code)
        // While it is written an item has no status, and its input is still empty.
        val written = run(make("e", "tool_call", tool = "Edit", status = null, metadata = """{"type":"tool_use"}"""))
        assertEquals(LiveState.Step to R.string.doing_edit, written.state to written.now)
        // In a session that runs outside nocap the title of an edit is its file.
        val edit = run(make("f", "file_change", title = "api/orders.py", status = open))
        assertEquals(R.string.doing_edit to "api/orders.py", edit.now to edit.code)
        val thought = run(think("t", "", status = null))
        assertEquals(LiveState.Thinking to null, thought.state to thought.about)
        // In a restored chat a finished item has no status either. Something came after it.
        assertEquals(LiveState.Thinking, run(make("e", status = null), think("t", "Hm", status = null)).state)
    }

    @Test fun `subagents are counted, and their own steps are not the main agent's`() {
        val agents = arrayOf(claude("x", "Agent", """{"description":"Measure"}""", done = false),
            claude("y", "Agent", """{"description":"Compare"}""", done = false))
        val child = make("c", command = "curl", parent = "x", status = open)
        val mate = say("h", "From a teammate.", metadata = """{"agent_id":"a1"}""")
        val two = look(user("u"), *agents, child, mate, provider = Provider.Claude)
        assertEquals(listOf(R.string.live_agents, 2, "Measure · Compare", null, 0), listOf(two.now, two.agents, two.about, two.goal, two.more))
        val inside = make("r", "message", "From inside an agent.", parent = "x", status = open)
        val replies = listOf(say("l", "First."), say("m", "Then."), mate, inside, child) + asksNocap()
        assertEquals("m", LiveDirectionRules.newestReply(replies)?.id)
        val one = look(user("u"), agents[0], child, provider = Provider.Claude)
        assertEquals(R.string.doing_agent to "Measure", one.now to one.about)
        val wait = look(user("u"), make("w", "subagent", tool = "wait", status = "inProgress"), provider = Provider.Codex)
        assertEquals(listOf(R.string.doing_agent, null, null), listOf(wait.now, wait.about, wait.code))
        // The main agent's own step comes first, and says how much runs beside it.
        val own = look(user("u"), *agents, make("d", command = "make", status = open), provider = Provider.Claude)
        assertEquals(listOf(R.string.doing_command, "make", 2), listOf(own.now, own.code, own.more))
    }

    @Test fun `waiting and stopping come before any step, and keep the goal`() {
        val items = arrayOf(user("u"), say("m", "Removing the old build."), make("c", command = "rm x", status = open))
        val waits = look(*items, approvals = listOf(approval("command_execution")))
        assertEquals(listOf(LiveState.Approval, R.string.live_waiting_approval, "Removing the old build.", null),
            listOf(waits.state, waits.now, waits.goal, waits.code))
        assertEquals(R.string.live_waiting_answer, look(*items, approvals = listOf(approval("user_input"), approval("mcp_elicitation"))).now)
        assertEquals(R.string.live_waiting_approval, look(*items, approvals = listOf(approval("user_input"), approval("command_execution"))).now)
        assertEquals(LiveState.Stopping, look(*items, approvals = listOf(approval("command_execution")), stopping = true).state)
        // The thread can say that it waits before its requests have arrived.
        val early = LiveDirectionRules.direction(items.toList(), Provider.Codex, "t", waiting = true)
        assertEquals(LiveState.Approval to R.string.live_waiting_approval, early.state to early.now)
    }

    @Test fun `the Mac's own line on a session stands in until something is known`() {
        assertEquals("Editing a.ts", look(user("u"), activity = " \n Editing a.ts\nmore").about)
        assertEquals("Hm.", look(user("u"), think("t", "Hm.", open), activity = "Editing a.ts").about)
        assertNull(look(user("u"), activity = " ").about)
    }

    @Test fun `a step has been running since the CLI started it`() {
        val item = make("c", command = "make", status = open, second = 40)
        assertEquals(RunningStep("c", millis(40)), look(user("u"), item).step)
        val native = item.copy(metadata = Json.parseToJsonElement("""{"startedAtMs":${millis(12)}}"""))
        assertEquals(RunningStep("c", millis(12)), look(user("u"), native, provider = Provider.Codex).step)
        assertNull(look(user("u"), item.copy(timestamp = "")).step)
        assertNull(look(user("u"), item.copy(status = "completed")).step)
    }

    @Test fun `the time a step waited for the user is not its own`() {
        val clock = StepClock()
        fun runs(step: String?, since: Long, now: Long, waiting: Long? = null) =
            clock.at(step?.let { RunningStep(it, millis(since)) }, waiting?.let(::millis), millis(now))
                ?.let { it.id to (millis(now) - it.since) / 1_000 }
        assertEquals("build" to 200L, runs("build", 0, 200))
        // Its output moves the time of the item.
        assertEquals("build" to 260L, runs("build", 250, 260))
        // Something beside it asks. Afterwards it goes on where it stood, also a second time.
        assertNull(runs("test", 300, 301, waiting = 300))
        assertEquals("build" to 300L, runs("build", 250, 400))
        assertNull(runs("build", 250, 410, waiting = 410))
        assertEquals("build" to 310L, runs("build", 250, 470))
        // The step that asked begins with the answer, however late the chat was opened, or the request arrived in it.
        assertNull(runs("test", 500, 900, waiting = 900))
        assertNull(runs("test", 500, 901, waiting = 500))
        assertEquals("test" to 0L, runs("test", 500, 1_000))
        // So does one that starts a moment later.
        assertNull(runs(null, 0, 1_010, waiting = 1_005))
        assertNull(runs(null, 0, 1_020))
        assertEquals("next" to 0L, runs("next", 1_050, 1_050))
        assertEquals("next" to 10L, runs("next", 1_050, 1_060))
    }

    // endregion
    // region Which items count

    @Test fun `only the running turn counts, and its time starts with the user's message`() {
        val old = arrayOf(user("o", "old"), make("p", "message", "Old plan.", turn = "old"), make("q", turn = "old", status = open))
        val ask = user("u")
        val now = look(*old, ask)
        assertEquals(listOf(null, LiveState.Thinking, null, null, GroupingText.millis(ask.timestamp)),
            listOf(now.goal, now.state, now.about, now.did, now.since))
        val none = look(*old)
        assertEquals(null to null, none.goal to none.since)
        assertEquals(GroupingText.millis(ask.timestamp), look(*old, ask, turn = null).since)
        // The beginning of a long turn is not loaded.
        assertNull(look(make("a"), make("b")).since)
        assertNotNull(look(*old, make("a"), make("b")).since)
        // What another CLI said before it handed over is not this one's goal.
        val moved = make("s", "artifact", title = "cli_switch", metadata = """{"type":"cli_switch","from":"claude","to":"antigravity"}""")
        assertNull(look(ask, say("m", "From the other CLI."), moved).goal)
        assertEquals(LiveState.Thinking, look().state)
    }

    @Test fun `what nocap answers by itself says nothing about the agent`() {
        val before = arrayOf(user("u"), say("m", "Deleting the folder now."), make("c", command = "sleep 60", status = open))
        for (provider in Provider.entries) for (turn in listOf("t", null)) {
            val busy = look(*before, *asksNocap(), provider = provider, turn = turn)
            assertEquals("$provider $turn", listOf("Deleting the folder now.", LiveState.Step, "sleep 60"),
                listOf(busy.goal, busy.state, busy.code))
        }
    }

    // endregion
    // region Steps in one line

    @Test fun `a step is called what the agent calls it, or else by its kind and what it is about`() {
        fun summary(kind: String, tool: String? = null, title: String? = null, command: String? = null, metadata: String? = null) =
            StepRules.summary(make("s", kind, title = title, tool = tool, command = command, metadata = metadata))
        assertEquals(StepSummary(StepWork.Command, say = "Parse the log", detail = "python3 -c 1+1"),
            summary("command", title = "Parse the log", command = "python3 -c \n1+1"))
        // A title that only repeats the tool, the command or the kind says nothing.
        assertEquals(StepSummary(StepWork.Command, detail = "ls"), summary("command", "run_command", "run_command", "ls"))
        assertEquals(StepSummary(StepWork.Command, detail = "ls"), summary("command", title = "ls", command = "ls"))
        assertEquals(StepSummary(StepWork.Command), summary("command", "shell", "Command"))
        assertEquals(StepSummary(StepWork.Command, detail = "make all"), summary("command", command = "/bin/zsh -lc 'make all'"))
        assertEquals("Reading session logs", summary("tool_call", metadata = """{"toolSummary":"Reading session logs"}""").say)
        assertEquals(StepSummary(StepWork.Read, detail = "ui/Theme.kt#L4-9"), summary("tool_call", "view_file", "/app/ui/Theme.kt#L4-9",
            metadata = """{"tool_info":{"name":"view_file","parameters":{"Path":"/app/ui/Theme.kt","StartLine":4,"EndLine":9}}}"""))
        assertEquals(StepSummary(StepWork.Search, detail = "shop/api"), summary("tool_call", "list_dir", "/tmp/shop/api"))
        assertEquals(StepSummary(StepWork.Search, detail = "a/b/c"), summary("tool_call", "grep_search", "a/b/c"))
        assertEquals(StepSummary(StepWork.Web, detail = "kotlin sealed"), summary("tool_call", "web_search", metadata = """{"query":"kotlin sealed"}"""))
        assertEquals(StepSummary(StepWork.Web, detail = "https://example.com"),
            summary("tool_call", "WebFetch", metadata = """{"block":{"input":{"url":"https://example.com","prompt":"Read"}}}"""))
        assertEquals(StepSummary(StepWork.Edit, detail = "a.kt, b.kt"),
            summary("file_change", metadata = """{"changes":[{"path":"x/a.kt"},{"path":"b.kt"}]}"""))
        assertEquals(StepSummary(StepWork.Edit, detail = "src/a.kt"), summary("file_change", "edit_file", "/tmp/src/a.kt"))
        assertEquals(StepSummary(StepWork.Plan), summary("tool_call", "TodoWrite"))
        assertEquals(StepSummary(StepWork.Tool, "github/search", detail = "open bugs"),
            summary("tool_call", "github/search", metadata = """{"arguments":{"query":"open bugs"}}"""))
        // Codex says which files a command reads or what it looks for, unless one of several does something else.
        assertEquals(StepSummary(StepWork.Read, detail = "a.ts"), summary("command", command = "sed -n 1,9p a.ts",
            metadata = """{"commandActions":[{"type":"read","name":"a.ts","path":"/a.ts"}]}"""))
        assertEquals(StepSummary(StepWork.Search, detail = "padding · src"), summary("command", command = "rg padding src",
            metadata = """{"commandActions":[{"type":"search","query":"padding","path":"src"}]}"""))
        assertEquals(StepSummary(StepWork.Command, detail = "cat a && make"), summary("command", command = "cat a && make",
            metadata = """{"commandActions":[{"type":"read","name":"a"},{"type":"unknown"}]}"""))
    }

    @Test fun `only a command goes without a word for its kind`() {
        assertNull(StepSummary(StepWork.Command, detail = "ls").word(running = false))
        assertEquals(R.string.did_command, StepSummary(StepWork.Command).word(running = false))
        assertEquals(R.string.doing_read, StepSummary(StepWork.Read, detail = "a").word(running = true))
        assertEquals(R.string.did_read, StepSummary(StepWork.Read, detail = "a").word(running = false))
        // Fetching a page is not a search.
        assertEquals("Checked the web" to "웹 확인", text("", "did_web") to text("ko", "did_web"))
    }

    // endregion
    // region Groups of steps

    private fun group(vararg steps: ChatItem, running: Boolean = false, newest: Boolean = true) = StepRules.group(steps.toList(), running, newest)

    @Test fun `steps between two actions are not done while the turn runs`() {
        val steps = arrayOf(think("t", "Hm. Searching the layouts."), make("a", command = "ls", title = "List files"),
            make("b", command = "cat a", title = "Read a"))
        val live = group(*steps, running = true)
        // A thought is not a step.
        assertEquals(listOf(2, true, false), listOf(live.count, live.working, live.done))
        assertEquals(listOf("List files", "Read a"), live.trail.map { it.step.say })
        val done = group(*steps)
        assertEquals(listOf(2, false, true, 0), listOf(done.count, done.working, done.done, done.trail.size))
        // An earlier group of the same turn is quiet, and only the newest lists its steps.
        val earlier = group(*steps, running = true, newest = false)
        assertEquals(listOf(2, false, false, 0), listOf(earlier.count, earlier.working, earlier.done, earlier.trail.size))
    }

    @Test fun `the newest group lists its last three ended steps, and the one that runs`() {
        val ran = (1..5).map { make("s$it", title = "Step $it", status = if (it == 4) "failed" else "completed") }
        val child = make("child", title = "Inside an agent", parent = "x")
        val live = group(*ran.toTypedArray(), child, make("now", title = "Step 6", status = open), running = true)
        assertEquals(listOf("Step 3" to false, "Step 4" to true, "Step 5" to false), live.trail.map { it.step.say to it.failed })
        assertEquals(listOf("Step 6", 7, true), listOf(live.running?.say, live.count, live.failed))
        assertNull(group(*ran.toTypedArray()).running)
    }

    @Test fun `a call that never got its result is not called done`() {
        val calls = arrayOf(claude("a", "Bash", """{"command":"ls"}"""), claude("b", "Bash", """{"command":"sleep 60"}""", done = false))
        assertFalse(group(*calls).done)
        assertEquals("sleep 60", group(*calls, running = true).running?.detail)
        assertEquals(listOf("completed", open), calls.map(StepRules::statusOf))
        for (status in listOf("failed", "interrupted", "DENIED", open)) assertFalse(status, group(make("x"), make("y", status = status)).done)
        // Restored steps have no status, and their turn is over.
        assertTrue(group(make("x", status = null), make("y", status = null)).done)
    }

    @Test fun `one step stands for its group, and thoughts alone are only thoughts`() {
        val one = group(think("t", "Hm."), make("a", command = "ls", title = "List files"), running = true)
        assertEquals(listOf(1, "List files", 0, null), listOf(one.count, one.only?.say, one.trail.size, one.running))
        // It is named in the present tense until it has ended, also while the phone is offline.
        val runs = group(think("t", "Hm."), make("a", "file_change", title = "a.kt", status = open), running = true)
        assertEquals(R.string.doing_edit, runs.only?.word(running = runs.running != null))
        val thoughts = group(think("t", "Hm."), think("v", "So."), running = true)
        assertEquals(listOf(0, true, false, null), listOf(thoughts.count, thoughts.working, thoughts.done, thoughts.only))
    }

    @Test fun `a row without an id belongs to the running turn only below the last message`() {
        for ((turn, active) in listOf(null to "t", "t" to null, null to null)) {
            assertTrue(StepRules.inTurn(turn, active, afterPrompt = true))
            assertFalse(StepRules.inTurn(turn, active, afterPrompt = false))
        }
        assertTrue(StepRules.inTurn("t", "t", afterPrompt = false))
        assertFalse(StepRules.inTurn("old", "t", afterPrompt = true))
    }

    @Test fun `a finished turn tells how long the work took`() {
        fun seconds(vararg items: ChatItem, working: Boolean = false) =
            TurnChangedFilesRules.byCompletedTurnEndRow(ToolCallRules.groupSteps(items.toList()), working, "t").mapValues { it.value.seconds }
        val ask = user("u", second = 0)
        val step = make("a", second = 30)
        val reply = make("m", "message", "Done.", second = 500)
        assertEquals(mapOf(2 to 500L), seconds(ask, step, reply))
        assertTrue(seconds(ask, step, reply, working = true).isEmpty())
        assertTrue("an answer without steps", seconds(ask, make("t", "reasoning", second = 9), reply).isEmpty())
        assertTrue("nobody knows when a stopped turn ended", seconds(ask, step).isEmpty())
        assertTrue("stopped in its reply", seconds(ask, step, reply.copy(status = "interrupted")).isEmpty())
        assertTrue("stopped in a thought without a word",
            seconds(ask, step, reply, make("t", "reasoning", status = "interrupted", second = 510)).isEmpty())
        assertTrue("a later notice is not its end", seconds(ask, step, reply, make("w", "error", "Heads up", turn = null, second = 9_999)).isEmpty())
        assertTrue("no message to count from", seconds(step, reply).isEmpty())
        assertTrue("restored without times", seconds(ask, step.copy(timestamp = ask.timestamp), reply.copy(timestamp = ask.timestamp)).isEmpty())
        // A message sent into the turn does not start its time again.
        val last = make("n", "message", "Done.", second = 700)
        assertEquals(mapOf(4 to 700L), seconds(ask, step, user("v", second = 400), make("b", second = 450), last))
        assertEquals("sent before the first step", mapOf(3 to 500L), seconds(ask, user("v", second = 10), step, reply))
        assertEquals("never answered", mapOf(3 to 490L), seconds(user("o", "old", second = 0), user("v", second = 10), step, reply))
        // Nor does something that nocap answers by itself, and it is not the end of a turn either.
        val half = make("h", "message", "Half.", second = 40)
        assertEquals(mapOf(6 to 700L), seconds(ask, step, half, *asksNocap(50), make("b", second = 60), last))
        assertEquals(mapOf(2 to 500L), seconds(ask, step, reply, *asksNocap(600)))
    }

    // endregion
}

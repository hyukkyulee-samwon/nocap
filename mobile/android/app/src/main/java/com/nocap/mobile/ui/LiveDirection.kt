package com.nocap.mobile.ui

import androidx.annotation.StringRes
import com.nocap.mobile.R
import com.nocap.mobile.core.ApprovalRequest
import com.nocap.mobile.core.ChatItem
import com.nocap.mobile.core.PlanStep
import com.nocap.mobile.core.Provider
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** What a status means, whichever word a CLI has for it. */
internal enum class ItemPhase { Active, Pending, Done, Failed, Stopped, Skipped, Other }

/** The kinds of steps, and what each is called while it runs and once it has ended. */
internal enum class StepWork(@StringRes val doing: Int, @StringRes val did: Int) {
    Command(R.string.doing_command, R.string.did_command),
    Read(R.string.doing_read, R.string.did_read),
    Edit(R.string.doing_edit, R.string.did_edit),
    Search(R.string.doing_search, R.string.did_search),
    Web(R.string.doing_web, R.string.did_web),
    Plan(R.string.doing_plan, R.string.did_plan),
    Agent(R.string.doing_agent, R.string.did_agent),
    Tool(R.string.doing_tool, R.string.did_tool),
}

/**
 * One step in a line. [say] is what the agent itself calls it, and is shown instead of [detail], the bare command, path or
 * query. [tool] is the name of a tool that has no [work] of its own here.
 */
internal data class StepSummary(val work: StepWork, val tool: String? = null, val say: String? = null, val detail: String? = null) {
    /** The words in front of [detail]. A command needs none. */
    @StringRes fun word(running: Boolean): Int? = when {
        work == StepWork.Command && detail != null -> null
        running -> work.doing
        else -> work.did
    }
}

/** What a folded group of steps says about itself. A thought is not a step. */
internal data class StepGroupSummary(
    val count: Int,
    /** Its turn still runs, and so does one of its steps or the agent between two of them. */
    val working: Boolean,
    /** The turn is over and every step came to its end. */
    val done: Boolean,
    val failed: Boolean,
    /** The step itself, when there is just one. */
    val only: StepSummary? = null,
    /** The last steps that ended. Only the newest group of the running turn lists them. */
    val trail: List<EndedStep> = emptyList(),
    /** The step that runs now. */
    val running: StepSummary? = null,
)

internal data class EndedStep(val id: String, val step: StepSummary, val failed: Boolean)

/** Rules for putting a step or a thought into one line. */
internal object StepRules {
    private const val TRAIL = 3
    private val subagentTools = setOf("invoke_subagent", "Task", "Agent")
    private val works = mapOf(
        StepWork.Command to "bash bashoutput shell local_shell run_command run_shell_command exec_command execute_command " +
            "write_stdin send_command_input command_status",
        StepWork.Read to "read read_file view_file",
        StepWork.Edit to "write edit multiedit notebookedit edit_file write_file write_to_file replace_file_content " +
            "multi_replace_file_content sed_file notebook_edit apply_patch",
        StepWork.Search to "grep glob grep_search find_by_name list_dir",
        StepWork.Web to "websearch webfetch web_search search_web read_url_content open_browser_url read_browser_page browser_subagent",
        StepWork.Plan to "todowrite taskcreate taskupdate update_steps update_focus",
        StepWork.Agent to "task agent invoke_subagent define_subagent manage_subagents",
    ).flatMap { (work, names) -> names.split(' ').map { it to work } }.toMap()

    /** Null for an item without a status. */
    fun phaseOf(status: String?): ItemPhase? = when (status?.lowercase()?.filter(Char::isLetterOrDigit)) {
        null, "" -> null
        "inprogress", "running", "started", "active", "streaming" -> ItemPhase.Active
        "pending" -> ItemPhase.Pending
        "completed", "complete", "success", "succeeded", "done" -> ItemPhase.Done
        "failed", "error", "errored" -> ItemPhase.Failed
        "stopped", "interrupted", "cancelled", "canceled", "declined", "denied", "rejected" -> ItemPhase.Stopped
        "skipped" -> ItemPhase.Skipped
        else -> ItemPhase.Other
    }

    /** The status to show. A live Claude call reads "completed" as soon as it is sent, but runs until its result arrives. */
    fun statusOf(item: ChatItem): String? =
        if (ToolCallRules.awaitsResult(item.metadata) && phaseOf(item.status) == ItemPhase.Done) "in_progress" else item.status

    /** Whether a step or a reply is still under way. Without a status it is, if [unmarked]. */
    fun isOpen(item: ChatItem, unmarked: Boolean): Boolean =
        phaseOf(statusOf(item))?.let { it == ItemPhase.Active || it == ItemPhase.Pending } ?: unmarked

    /** Whether a row belongs to the running turn. Without two ids to compare, that is what follows the user's last message. */
    fun inTurn(turnId: String?, activeTurnId: String?, afterPrompt: Boolean): Boolean =
        if (turnId == null || activeTurnId == null) afterPrompt else turnId == activeTurnId

    fun isStep(item: ChatItem) = item.kind != "reasoning" && (item.kind in stepKinds || item.kind == "diff")

    fun isSubagent(item: ChatItem) = item.kind == "subagent" || (item.kind == "tool_call" && item.toolName in subagentTools)

    private val listItem = Regex("""^(?:[-*+•]|\d+[.)])\s+""")
    private val passedOver = Regex("""^(?:\||#{1,6}\s|::[\w-]+\{)""")
    private val quote = Regex("""^>\s*""")
    private val link = Regex("""!?\[([^\]]*)\]\([^)]*\)""")
    private val marks = Regex("""\*\*|__|`""")
    /** `*so*`, but not `*.ts` or `2 * 3 * 4`. */
    private val emphasis = Regex("""(^|[\s(])\*(?=[^\s.*/])([^*]*[^\s*])\*(?=$|[\s.,!?)])""")
    private val spaces = Regex("""\s+""")
    private val fence = Regex("""^[ \t]*```""", RegexOption.MULTILINE)
    private val sentenceEnd = Regex("""[.!?。]["'”’)\]]*\s+(?=[A-Z0-9\p{Lo}"'“‘(\[])""")
    private val finished = Regex("""[.!?。:]["'”’)\]]*$""")

    /** Hangul and the like take the room of two Latin letters. */
    private fun widthOf(text: String) = text.length + text.count { it in '\u1100'..'\uffdc' }

    /** Never leaves half an emoji at the end. */
    private fun cut(text: String, max: Int): String =
        if (text.length <= max) text else text.take(if (text[max - 1].isHighSurrogate()) max - 1 else max)

    /**
     * The last sentence of a thought, or of what the agent wrote between two steps: that is where it says what it does next.
     * Code, tables, headings, lists and Codex's lines for its own app (`::name{…}`) are passed over, and with [open] also a
     * sentence that is still being written.
     * A short one ("Fixing it.") says little alone: the one before it comes along when both fit in [room].
     */
    fun closingSentence(text: String, open: Boolean = false, room: Int = 0): String? {
        val lines = text.takeLast(6_000).trimStart(Char::isLowSurrogate).split('\n').map(String::trim)
        // Counted over the whole text: the part that is looked at can begin inside a block of code.
        var fenced = fence.findAll(text).count() % 2 == 1
        var listed: String? = null
        for (index in lines.indices.reversed()) {
            val raw = lines[index]
            if (raw.startsWith("```")) {
                fenced = !fenced
                continue
            }
            if (fenced || raw.none(Char::isLetterOrDigit) || passedOver.containsMatchIn(raw)) continue
            val line = raw.replace(listItem, "").replace(quote, "").replace(link, "$1").replace(marks, "").replace(emphasis, "$1$2")
                .replace(spaces, " ").trim()
            val starts = mutableListOf(0)
            sentenceEnd.findAll(line).mapTo(starts) { it.range.last + 1 }
            val end = if (open && index == lines.lastIndex && !finished.containsMatchIn(line)) starts.removeAt(starts.lastIndex) else line.length
            val last = line.substring(starts.lastOrNull() ?: 0, end).trim()
            if (last.isEmpty()) continue
            val both = line.substring(starts.getOrElse(starts.size - 2) { 0 }, end).trim()
            val said = cut(if (widthOf(last) < 45 && widthOf(both) <= room) both else last, 300)
            if (!listItem.containsMatchIn(raw)) return said
            if (listed == null) listed = said
        }
        return listed
    }

    /** Text of any length on one short line. */
    fun brief(text: String?): String? =
        text?.trim()?.let { cut(it, 400) }?.replace(spaces, " ")?.let { cut(it, 160) }?.takeIf(String::isNotEmpty)

    private val loginShell = Regex("""^(?:/\S*/)?(?:ba|z)?sh -l?c\s+([\s\S]+)$""")
    private val escaped = Regex("""\\([`"\\\$])""")

    /** Codex wraps every command in a login shell. */
    fun bareCommand(command: String): String {
        val inner = loginShell.find(command)?.groupValues?.get(1)?.trim() ?: return command
        fun within(mark: Char) = inner.length > 1 && inner.startsWith(mark) && inner.endsWith(mark)
        return when {
            within('"') -> inner.drop(1).dropLast(1).replace(escaped, "$1")
            within('\'') -> inner.drop(1).dropLast(1).replace("'\\''", "'")
            else -> inner
        }
    }

    /** The kind of step. Where the item's own kind leaves it open, the name of its [tool] tells. */
    fun workOf(item: ChatItem, tool: String? = ToolCallRules.toolName(item)): StepWork = when (item.kind) {
        "command" -> StepWork.Command
        "subagent" -> StepWork.Agent
        "file_change", "diff" -> StepWork.Edit
        else -> works[tool?.lowercase()] ?: StepWork.Tool
    }

    /** What [item] did, or does, and on what. A title that only repeats the tool or the command says nothing. */
    fun summary(item: ChatItem): StepSummary {
        val root = item.metadata as? JsonObject
        if (item.kind == "command") codexRead(root)?.let { return it }
        val tool = ToolCallRules.toolName(item)
        val call = ToolCallRules.details(item)
        val title = item.title?.trim()?.takeUnless { it == tool || it == call.command?.trim() || it.equals(item.kind, ignoreCase = true) }
        val path = call.path?.let(ToolCallRules::shortPath)
        return when (val work = workOf(item, tool)) {
            StepWork.Command -> line(work, call.summary ?: title, call.command?.let(::bareCommand))
            StepWork.Read, StepWork.Edit ->
                line(work, null, changedFiles(root) ?: path?.plus(lines(call)) ?: title?.let(ToolCallRules::shortPath))
            // What is looked for says more than where.
            StepWork.Search -> line(work, null, listOfNotNull(call.pattern ?: call.query, path).joinToString(" · ")
                .ifEmpty { title?.let { if (it.startsWith('/')) ToolCallRules.shortPath(it) else it } })
            StepWork.Web -> line(work, null, call.query ?: root.text("query") ?: call.url ?: title)
            StepWork.Plan -> line(work, call.summary, null)
            StepWork.Agent -> line(work, call.summary ?: title, ToolCallRules.input(root).text("prompt") ?: root.text("prompt")
                ?: tool?.takeUnless { it == "wait" || it.lowercase() in works })
            StepWork.Tool -> line(work, call.summary ?: title, ToolCallRules.argument(null, root), tool)
        }
    }

    private fun line(work: StepWork, say: String?, detail: String?, tool: String? = null) =
        StepSummary(work, tool, brief(say), brief(detail))

    private fun lines(call: ToolDetails): String = call.startLine?.let { from ->
        "#L$from" + call.endLine?.takeIf { it != from }?.let { "-$it" }.orEmpty()
    }.orEmpty()

    private fun changedFiles(root: JsonObject?): String? = (root?.get("changes") as? JsonArray)
        ?.mapNotNull { it.text("path")?.substringAfterLast('/') }?.joinToString(", ")?.takeIf(String::isNotEmpty)

    /** Codex tells which files a command reads or what it looks for. Commands it cannot tell stay commands. */
    private fun codexRead(root: JsonObject?): StepSummary? {
        val actions = root?.get("commandActions") as? JsonArray ?: return null
        val type = actions.firstOrNull().text("type") ?: return null
        if (actions.any { it.text("type") != type }) return null
        fun all(key: String) = actions.mapNotNull { it.text(key) }.distinct().joinToString(", ").takeIf(String::isNotEmpty)
        return when (type) {
            "read" -> line(StepWork.Read, null, all("name") ?: all("path"))
            "search" -> line(StepWork.Search, null, listOfNotNull(all("query"), all("path")).joinToString(" · "))
            "listFiles" -> line(StepWork.Search, null, all("path"))
            else -> null
        }
    }

    /** [running]: the turn of these [steps] is not over. [newest]: nothing has come after them yet. */
    fun group(steps: List<ChatItem>, running: Boolean, newest: Boolean): StepGroupSummary {
        val (open, ended) = steps.filter { it.kind != "reasoning" }.partition { isOpen(it, unmarked = running) }
        fun failed(item: ChatItem) = phaseOf(item.status) == ItemPhase.Failed
        val only = (open + ended).singleOrNull()?.let(::summary)
        // The steps of a subagent are no news about the agent that started it.
        val trail = if (!running || !newest || only != null) emptyList()
            else ended.filter { it.parentToolUseId.isNullOrEmpty() }.takeLast(TRAIL).map { EndedStep(it.id, summary(it), failed(it)) }
        return StepGroupSummary(open.size + ended.size, working = running && (newest || open.isNotEmpty()),
            done = !running && open.isEmpty() && ended.none { failed(it) || phaseOf(it.status) == ItemPhase.Stopped },
            failed = ended.any(::failed), only, trail,
            running = if (running) open.lastOrNull()?.let(::summary) else null)
    }
}

internal enum class LiveState { Approval, Stopping, Step, Writing, Thinking }

/** The running step and when it began, in epoch milliseconds. */
internal data class RunningStep(val id: String, val since: Long)

internal data class PlanProgress(val done: Int, val total: Int, val current: String?)

/** Where the running turn is heading, and what happens in it now. */
internal data class LiveDirection(
    val state: LiveState, @StringRes val now: Int,
    /** The agent's own words, or the plan step it is on. */
    val goal: String? = null,
    /** nocap's words in place of [goal], after a message that the agent has not answered yet. */
    @StringRes val notice: Int? = null,
    /** What the agent calls the step. Without that, [code] is the bare command or argument. */
    val about: String? = null, val code: String? = null,
    /** How many agents [now] speaks of, and how many more steps run beside this one. */
    val agents: Int = 0, val more: Int = 0,
    /** The step that just ended, while the agent thinks without a word. */
    val did: StepSummary? = null,
    val step: RunningStep? = null,
    /** When the user's message started the turn. */
    val since: Long? = null,
    val plan: PlanProgress? = null,
    /** The collapsed phone banner only uses public progress or the current plan. */
    val brief: String? = goal,
)

/** Since when the running step has been running, as the bar shows it. */
internal class StepClock {
    private var step: RunningStep? = null
    private var held: Long? = null

    /**
     * Output moves the time of a running command, so the first one seen counts. While the turn waits for the user, which it
     * does since [waiting], the clock stands still.
     */
    fun at(next: RunningStep?, waiting: Long?, now: Long): RunningStep? {
        if (waiting != null) {
            held = minOf(held ?: waiting, waiting)
            return null
        }
        val stopped = held
        if (next != null && stopped != null) {
            val known = step?.takeIf { it.id == next.id } ?: next
            step = known.copy(since = minOf(now, known.since + now - stopped))
            held = null
        } else if (next?.id != step?.id) step = next
        return step
    }
}

/** What the running turn is about, read only from what the CLI reports by itself. */
internal object LiveDirectionRules {
    private val ChatItem.isReply get() = kind == "message" && role == "assistant"
    private val ChatItem.isThought get() = kind == "reasoning"
    /** Not what a subagent does, nor what nocap answers by itself. */
    private val ChatItem.isMain get() = parentToolUseId.isNullOrEmpty() && metadata.text("agent_id") == null && !isLocal
    private fun time(item: ChatItem?): Long = GroupingText.millis(item?.timestamp)

    fun elapsedSeconds(since: Long, now: Long): Long = ((now - since) / 1_000).coerceAtLeast(0)

    /** In large type the total time and the plan leave no room to say what a step is about, so they get a line of their own. */
    fun progressBelow(fontScale: Float) = fontScale >= 1.15f

    /** The main agent's newest reply. */
    fun newestReply(items: List<ChatItem>): ChatItem? = items.lastOrNull { it.isReply && it.isMain }

    /** A Mac session keeps its last plan after a later turn has started. It counts while that turn has a plan card of its own. */
    fun planOf(turnId: String?, plan: List<PlanStep>, items: List<ChatItem>): List<PlanStep> =
        if (items.any { it.turnId == turnId && it.kind == "plan" && it.planSteps.isNotEmpty() }) plan else emptyList()

    /**
     * The main agent's items of the running turn, and when it began.
     * While the turn's id is unknown it is what follows the user's last message.
     */
    private fun runningTurn(items: List<ChatItem>, activeTurnId: String?): Pair<List<ChatItem>, Long?> {
        val first = if (activeTurnId != null) items.indexOfFirst { it.turnId == activeTurnId }
            else items.indexOfLast { it.isFromUser && it.isMain }
        if (first < 0) return emptyList<ChatItem>() to null
        val turn = items.subList(first, items.size).filter {
            it.isMain && (activeTurnId == null || it.turnId.isNullOrEmpty() || it.turnId == activeTurnId)
        }
        // A long chat arrives without its oldest items. When that cuts this turn, nobody knows when it began.
        val start = turn.firstOrNull { it.isFromUser } ?: turn.firstOrNull().takeIf { first > 0 }
        return turn.drop(turn.indexOfLast { it.isCliSwitch } + 1) to time(start).takeIf { it > 0 }
    }

    /**
     * Claude gets a message sent during the turn together with the next results of its tools. What it was busy with until then
     * still lands below the message. This is where its answer to the message begins, and whether it has the message by now.
     */
    private fun claudeHeard(turn: List<ChatItem>, asked: Int): Pair<Int, Boolean> {
        fun response(item: ChatItem) = (item.metadata as? JsonObject)?.get("message").text("id")
        val above = turn.take(asked).asReversed().firstNotNullOfOrNull(::response)
        val sent = time(turn[asked])
        val busy = turn.withIndex().firstOrNull { (index, item) ->
            (index > asked || response(item) == above) && (item.metadata as? JsonObject)?.get("tool_result") is JsonObject && time(item) >= sent
        }?.let { response(it.value) } ?: return turn.size to false
        val heard = turn.withIndex().firstOrNull { (index, item) -> index > asked && response(item).let { it != null && it != busy } }
        if (heard != null) return heard.index to true
        val own = turn.filter { response(it) == busy }
        return turn.size to (own.any { (it.metadata as? JsonObject)?.get("response_ended") == JsonPrimitive(true) } &&
            own.none { ToolCallRules.awaitsResult(it.metadata) })
    }

    /**
     * [waiting] can be true before the [approvals] themselves have arrived. [unread]: a message was sent into the turn that is
     * not among its items yet. [still]: nothing was added to the newest reply for a while.
     */
    fun direction(
        items: List<ChatItem>, provider: Provider, activeTurnId: String?, plan: List<PlanStep> = emptyList(),
        approvals: List<ApprovalRequest> = emptyList(), waiting: Boolean = approvals.isNotEmpty(), stopping: Boolean = false,
        activity: String? = null, unread: Boolean = false, still: Boolean = false,
    ): LiveDirection {
        val (turn, since) = runningTurn(items, activeTurnId)
        val claude = provider == Provider.Claude
        val asked = turn.indexOfLast { it.isFromUser }
        val steered = turn.take(asked.coerceAtLeast(0)).any { !it.isFromUser }
        val (from, got) = if (steered && claude) claudeHeard(turn, asked) else asked + 1 to true
        val after = turn.drop(from)
        val waits = unread || !got
        // Claude's items have no status while they are written, which only the newest can be. In restored chats finished ones lack it too.
        val newest = turn.lastOrNull { !it.isFromUser }
        fun isOpen(item: ChatItem) = StepRules.isOpen(item, unmarked = item === newest)
        // A message sent during the turn cuts Antigravity's step off. The others finish theirs, which stands above the message.
        val steps = (if (provider == Provider.Antigravity) after else turn).filter(StepRules::isStep)
        val open = steps.filter(::isOpen)
        // The words that changed last are the current ones. Older ones can stay open for good: a message sent during a Codex
        // reply cuts it off.
        val latest = (if (claude) turn else after).filter { it.isReply || it.isThought }.asReversed().maxByOrNull(::time)
        // Antigravity leaves a reply open until its next tool call, also while it waits for a command, and on API credits it
        // stays open until the turn ends.
        val unfinished = latest != null && isOpen(latest) &&
            turn.indexOfLast { it === latest } > turn.indexOfLast(StepRules::isStep)
        val current = latest?.takeIf { unfinished && !(still && it.isReply) }
        val writing = current?.takeIf { it.isReply }

        val phases = plan.map { StepRules.phaseOf(it.status) }
        val at = phases.indexOf(ItemPhase.Active).takeIf { it >= 0 } ?: phases.indexOf(ItemPhase.Pending)
        val progress = if (plan.isEmpty()) null
            else PlanProgress(phases.count { it == ItemPhase.Done }, plan.size, StepRules.brief(plan.getOrNull(at)?.step))

        // What is still being said is on its way to the next step: its words count when they are complete.
        fun words(item: ChatItem, room: Int = 0) = StepRules.closingSentence(item.text, open = unfinished && item === latest, room)
        // A final answer speaks to the user, even when the agent goes on after it.
        fun said(test: (ChatItem) -> Boolean) =
            after.lastOrNull { it !== current && test(it) && it.metadata.text("phase") != "final_answer" && words(it) != null }
        val focus = after.lastOrNull { TranscriptRules.isFocus(it) && it.text.isNotBlank() }
        val spoken = if (focus != null && time(focus) >= time(said { it.isReply })) null else said { it.isReply || it.isThought }
        // Once a long reply is on its way, what was said before it no longer tells where this goes.
        val answering = writing != null && (writing.metadata.text("phase") == "final_answer" || writing.text.length > 600)
        // A plan from before the user's message may be just what they corrected.
        val target = progress?.current.takeUnless { steered && time(turn.lastOrNull { it.kind == "plan" }) < time(turn[asked]) }
        val goal = when {
            waits -> null
            answering -> target
            spoken != null -> words(spoken, room = 120)
            else -> StepRules.brief(focus?.text?.trim()?.substringBefore('\n')) ?: target
        }
        val notice = if (waits) R.string.live_message_next else R.string.live_message_now.takeIf { steered && !answering && goal == null }
        val brief = when {
            waits -> null
            answering -> target
            spoken?.isThought == true -> said { it.isReply }?.let { words(it, room = 120) } ?: target
            else -> goal
        }
        val base = LiveDirection(LiveState.Thinking, R.string.live_thinking, goal, notice, since = since, plan = progress, brief = brief)

        if (stopping) return base.copy(state = LiveState.Stopping, now = R.string.thread_stopping)
        if (waiting) {
            val asks = approvals.isNotEmpty() && approvals.all { it.kind == "user_input" || it.kind == "mcp_elicitation" }
            return base.copy(state = LiveState.Approval, now = if (asks) R.string.live_waiting_answer else R.string.live_waiting_approval)
        }
        val own = open.lastOrNull { !StepRules.isSubagent(it) }
        val step = own ?: open.lastOrNull()
        if (step != null) {
            val does = StepRules.summary(step)
            val agents = if (own != null) emptyList() else open.map(StepRules::summary)
            val about = if (own != null) does.say else agents.mapNotNull { it.say ?: it.detail }.joinToString(" · ").ifEmpty { null }
            val began = step.metadata.number("startedAtMs") ?: time(step)
            return base.copy(
                state = LiveState.Step, now = if (agents.size > 1) R.string.live_agents else does.work.doing, about = about,
                // A tool nobody here knows is shown by its name.
                code = if (about != null) null else listOfNotNull(does.tool, does.detail).joinToString(" ").ifEmpty { null },
                agents = agents.size, more = if (own != null) open.size - 1 else 0,
                step = if (began > 0) RunningStep(step.id, began) else null,
            )
        }
        if (writing != null) return base.copy(state = LiveState.Writing, now = R.string.live_writing)
        val thought = current?.let { StepRules.closingSentence(it.text, open = true) }
        val ended = steps.lastOrNull()
        return when {
            thought != null -> base.copy(about = thought)
            ended != null -> base.copy(did = StepRules.summary(ended))
            else -> base.copy(about = StepRules.brief(activity?.trim()?.substringBefore('\n')))
        }
    }
}

private fun JsonElement?.text(key: String): String? =
    ((this as? JsonObject)?.get(key) as? JsonPrimitive)?.takeIf { it.isString }?.content?.takeIf(String::isNotBlank)

private fun JsonElement?.number(key: String): Long? =
    ((this as? JsonObject)?.get(key) as? JsonPrimitive)?.content?.toDoubleOrNull()?.toLong()?.takeIf { it > 0 }

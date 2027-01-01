package com.nocap.mobile.ui

import androidx.annotation.StringRes
import com.nocap.mobile.R
import com.nocap.mobile.core.AttachmentRules
import com.nocap.mobile.core.Provider
import com.nocap.mobile.core.ProviderSettings
import com.nocap.mobile.core.SlashCommandInfo
import com.nocap.mobile.core.WsClientMsg
import com.nocap.mobile.core.toWireJson

internal sealed interface ChatCommand {
    data class SideChat(val question: String) : ChatCommand
    /** Switches Claude or Antigravity into plan mode, optionally sending [prompt] right away. */
    data class Plan(val prompt: String) : ChatCommand
    /** The draft is another provider's side command. [message] is a string resource naming the right one, given the provider's label. */
    data class Hint(val message: Int) : ChatCommand
    data object Diff : ChatCommand
    data object Fork : ChatCommand
    data object Clear : ChatCommand
    data object Send : ChatCommand
}

/**
 * One row of the command palette. [command] is typed as shown, trigger included.
 * [description] is what the Mac says about it; [descriptionRes] is this app's own
 * wording for a command it knows, used when the Mac sends none.
 */
internal data class SlashSuggestion(
    val command: String,
    val description: String? = null,
    val descriptionRes: Int? = null,
    val argumentHint: String? = null,
    val aliases: List<String> = emptyList(),
)

internal object ComposerRules {
    enum class Stop { Dictation, AudioMemo, Task, None }

    // A dictation finishing on the last partial can swap the button under a finger
    // synchronously. Ignore a second tap even if the task button has reappeared.
    class VoiceStopGuard {
        private var nextTapMs = 0L

        fun ready(nowMs: Long) = nowMs >= nextTapMs

        fun finish(nowMs: Long): Boolean {
            if (!ready(nowMs)) return false
            nextTapMs = nowMs + 450L
            return true
        }
    }

    fun stopTarget(dictating: Boolean, recordingMemo: Boolean, running: Boolean) = when {
        dictating -> Stop.Dictation
        recordingMemo -> Stop.AudioMemo
        running -> Stop.Task
        else -> Stop.None
    }


    @Suppress("UNUSED_PARAMETER") // The provider capability is authoritative.
    fun canSteer(provider: Provider, status: String, activeTurnId: String?, supportsSteer: Boolean): Boolean =
        supportsSteer && status in setOf("running", "needs_approval") && activeTurnId != null

    // Tap-to-send deliberately ignores IME composition: the last Hangul syllable
    // (and Gboard's current word) stays in composition until a space is typed,
    // and the text field already holds it, so it is safe to send as shown.
    fun canSubmit(
        text: String,
        hasReadyAttachments: Boolean = false,
        hasUploading: Boolean = false,
    ): Boolean = !hasUploading && (text.isNotBlank() || hasReadyAttachments)

    /** Whether all of a message's files can go out with it. One still uploading or failed holds it back, instead of being left behind. */
    fun attachmentsReady(attachments: List<PendingAttachment>): Boolean =
        attachments.size <= AttachmentRules.MAX_ATTACHMENTS && attachments.all { it.isReady }

    // SteerTurn has no file field. Keep the entire draft for the next ordinary turn.
    fun canSubmitMessage(
        text: String, attachments: List<PendingAttachment>, steering: Boolean, requiresMacChange: Boolean = false,
    ): Boolean =
        !requiresMacChange && (!steering || attachments.isEmpty()) && attachmentsReady(attachments) &&
            canSubmit(text, hasReadyAttachments = attachments.isNotEmpty())

    // The Rust client's MAX_COMMAND_BYTES covers the whole JSON, including the 36-byte command UUID.
    private const val MAX_COMMAND_BYTES = 61_440

    fun showSteerAttachmentsHint(
        text: String, attachments: List<PendingAttachment>, permissions: RibbonPermissions, threadId: String, settings: ProviderSettings?,
    ): Boolean {
        if (!permissions.allowsNextTurn || attachments.isEmpty() || !attachmentsReady(attachments)) return false
        // Slash commands may be handled locally or reject files on the Mac.
        if (text.length > MAX_COMMAND_BYTES || text.trimStart().startsWith('/')) return false
        val turn = WsClientMsg.SendTurn("", threadId, promptForSend(text), settings, attachments.mapNotNull { it.toRef() })
        return turn.toWireJson().toByteArray().size + 36 <= MAX_COMMAND_BYTES
    }

    // The mic and send/stop buttons never shrink. The editor gets its own line before
    // the remaining space becomes narrower than a short hint at the user's text scale.
    data class Dock(val inline: Boolean, val split: Boolean, val trailingDp: Int) {
        val toolbarDp get() = if (split) 96 else 48
        fun previewHeight(height: Float) = (height - toolbarDp - 48).coerceAtLeast(0f)
    }

    fun dock(width: Float, fontScale: Float, editing: Boolean, stop: Boolean, send: Boolean): Dock {
        val trailing = 48 * (1 + (if (stop) 1 else 0) + (if (send) 1 else 0))
        val free = width - 96 - trailing // Add and Settings each take 48 dp.
        return Dock(!editing && free >= 112 * fontScale.coerceAtLeast(1f), free < 0, trailing)
    }

    // A hardware Enter during composition belongs to the IME (it commits the
    // syllable), so that path keeps the composing guard.
    fun submitOnEnter(
        isKeyDown: Boolean,
        repeatCount: Int,
        hasModifier: Boolean,
        composing: Boolean,
        softKeyboard: Boolean,
    ): Boolean = isKeyDown && repeatCount == 0 && !hasModifier && !composing && !softKeyboard

    /** Codex opens a side conversation with /side. Claude and Antigravity ask a side question with /btw. */
    fun sideCommand(provider: Provider): String = if (provider == Provider.Codex) "/side" else "/btw"

    private fun own(command: String, @StringRes description: Int, hint: String? = null, vararg aliases: String) =
        SlashSuggestion(command, descriptionRes = description, argumentHint = hint, aliases = aliases.toList())

    private const val QUESTION = "[question]"

    // Each provider's commands, in the order its palette opens with. Nothing is shared between the lists.
    private val codex = listOf(
        own("/side", R.string.slash_side, QUESTION), own("/review", R.string.slash_review),
        own("/compact", R.string.slash_compact), own("/fork", R.string.slash_fork),
        own("/diff", R.string.slash_diff), own("/new", R.string.slash_new), own("/clear", R.string.slash_clear),
        own("/status", R.string.slash_status), own("/mcp", R.string.slash_mcp), own("/skills", R.string.slash_skills),
        own("/usage", R.string.slash_usage), own("/help", R.string.slash_help),
    )
    private val claude = listOf(
        own("/btw", R.string.slash_btw, QUESTION), own("/compact", R.string.slash_compact),
        own("/clear", R.string.slash_clear, null, "reset", "new"), own("/plan", R.string.slash_plan),
        own("/security-review", R.string.slash_security_review), own("/code-review", R.string.slash_code_review),
        own("/context", R.string.slash_context), own("/usage", R.string.slash_usage, null, "cost", "stats"),
        own("/status", R.string.slash_status), own("/effort", R.string.slash_effort), own("/fast", R.string.slash_fast),
        own("/diff", R.string.slash_diff), own("/fork", R.string.slash_fork), own("/branch", R.string.slash_branch),
        own("/mcp", R.string.slash_mcp), own("/skills", R.string.slash_skills), own("/init", R.string.slash_init),
        own("/help", R.string.slash_help),
    )
    private val antigravity = listOf(
        own("/btw", R.string.slash_btw, QUESTION), own("/goal", R.string.slash_goal), own("/compact", R.string.slash_compact),
        own("/plan", R.string.slash_plan), own("/browser", R.string.slash_browser), own("/computer", R.string.slash_computer),
        own("/grill-me", R.string.slash_grill_me), own("/teamwork", R.string.slash_teamwork), own("/learn", R.string.slash_learn),
        own("/boost", R.string.slash_boost), own("/diff", R.string.slash_diff), own("/fork", R.string.slash_fork),
        own("/clear", R.string.slash_clear), own("/usage", R.string.slash_usage, null, "quota"),
        own("/skills", R.string.slash_skills), own("/swarm", R.string.slash_swarm),
        own("/automation", R.string.slash_automation), own("/help", R.string.slash_help),
    )

    fun localCommands(provider: Provider): List<SlashSuggestion> = when (provider) {
        Provider.Codex -> codex
        Provider.Claude -> claude
        Provider.Antigravity -> antigravity
    }

    // Built-ins the provider does not have. The Mac's catalogue can still list them, so they are dropped here;
    // a project command or skill that happens to share the name is the user's own and stays.
    private fun retired(provider: Provider): Set<String> = when (provider) {
        Provider.Codex -> emptySet()
        Provider.Claude -> setOf("/review")
        Provider.Antigravity -> setOf("/status", "/mcp", "/plugin")
    }

    private fun otherSideCommand(provider: Provider) = if (provider == Provider.Codex) "/btw" else "/side"

    /** A name from the older list as it is typed: `/name`, or `$name` for a Codex skill. */
    private fun typed(raw: String): String {
        val token = raw.trim()
        return if (token.startsWith('/') || token.startsWith('$')) token else "/$token"
    }

    private fun usable(command: String, provider: Provider): Boolean =
        command.length > 1 && command.none(Char::isWhitespace) && (!command.startsWith('$') || provider == Provider.Codex)

    /**
     * Every command [provider] takes, each once. Its own commands lead in their fixed order. [entries] is
     * read first and keeps the Mac's hints except for commands the phone takes without arguments.
     * [advertised] is the older list of bare names.
     */
    fun catalog(provider: Provider, entries: List<SlashCommandInfo>, advertised: List<String>): List<SlashSuggestion> {
        val retired = retired(provider)
        val otherSide = otherSideCommand(provider)
        val described = entries.filter { it.trigger == "/" || it.trigger == "$" }.map { entry ->
            val command = SlashSuggestion(entry.trigger + entry.name.trim().trimStart('/', '$'),
                description = entry.description.trim().ifEmpty { null },
                argumentHint = entry.argumentHint?.trim()?.ifEmpty { null }, aliases = entry.aliases)
            Triple(command, entry.source == "builtin", entry.execution)
        }
        val named = advertised.map { Triple(SlashSuggestion(typed(it)), true, null) }
        val merged = LinkedHashMap<String, SlashSuggestion>()
        for (local in localCommands(provider)) merged[local.command] = local
        val seen = mutableSetOf<String>()
        for ((remote, builtin, execution) in described + named) {
            val key = remote.command.lowercase()
            // The other provider's side command is never offered: dispatch answers it with a hint instead of sending it.
            if (!usable(key, provider) || key == otherSide || (builtin && key in retired) || !seen.add(key)) continue
            val local = merged[key]
            // Hide TUI-only local built-ins from the Mac catalog that mobile does not implement locally.
            if (builtin && execution == "local" && local == null) continue
            val hint = if (noArgumentCommand(key, provider) == ChatCommand.Send) remote.argumentHint ?: local?.argumentHint else null
            merged[key] = if (local == null) remote.copy(argumentHint = hint) else local.copy(description = remote.description,
                argumentHint = hint, aliases = remote.aliases.ifEmpty { local.aliases })
        }
        return merged.values.toList()
    }

    /** What the palette offers for [text], which is one token starting with `/`, or `$` for a Codex skill. */
    fun suggestions(
        text: String, provider: Provider, entries: List<SlashCommandInfo> = emptyList(), advertised: List<String> = emptyList(),
    ): List<SlashSuggestion> = matching(text, provider, catalog(provider, entries, advertised))

    /** [suggestions] over a [catalog] already built, so narrowing the palette does not rebuild it on every key. */
    fun matching(text: String, provider: Provider, commands: List<SlashSuggestion>): List<SlashSuggestion> {
        val prefix = text.firstOrNull() ?: return emptyList()
        if (prefix != '/' && !(prefix == '$' && provider == Provider.Codex)) return emptyList()
        if (text.any(Char::isWhitespace)) return emptyList()
        val query = text.drop(1)
        // Skills join the list once '$' is typed, and in the full palette. Each keeps its own trigger when chosen.
        val known = commands.filter { !it.command.startsWith('$') || prefix == '$' || text == "/" }
        val ordered = if (prefix == '$') known.sortedByDescending { it.command.startsWith('$') } else known
        val (starts, rest) = ordered.partition { item ->
            item.command.drop(1).startsWith(query, ignoreCase = true) ||
                item.aliases.any { it.trimStart('/', '$').startsWith(query, ignoreCase = true) }
        }
        return starts + rest.filter { it.command.contains(query, ignoreCase = true) }
    }

    /** The commands in [commands] alone that complete [text], until it is one of them in full. */
    fun slashSuggestions(text: String, provider: Provider, commands: List<String>, limit: Int = 12): List<String> {
        val known = commands.map(::typed).filter { usable(it, provider) }.distinctBy { it.lowercase() }.map { SlashSuggestion(it) }
        return matching(text, provider, known).map { it.command }.take(limit)
            .takeUnless { it.singleOrNull()?.equals(text, ignoreCase = true) == true }.orEmpty()
    }

    /**
     * What the app does with [draft] itself. A side command only opens the side chat on the provider that
     * has it; typed on another provider it gets a hint and is never sent as a prompt.
     */
    fun dispatch(draft: String, provider: Provider): ChatCommand {
        val trimmed = draft.trimStart()
        if (!trimmed.startsWith('/')) return ChatCommand.Send
        val token = trimmed.takeWhile { !it.isWhitespace() }
        val args = trimmed.drop(token.length).trim()
        val name = token.lowercase()
        if (name == sideCommand(provider)) return ChatCommand.SideChat(args)
        if (name == "/btw") return ChatCommand.Hint(R.string.wrong_side_cmd_codex)
        if (name == "/side") return ChatCommand.Hint(R.string.wrong_side_cmd_btw)
        if (name == "/plan" && provider != Provider.Codex) {
            // Antigravity stacks prefixes like `/plan /grill-me ...`; let agy unpack those directly.
            if (provider == Provider.Antigravity && args.startsWith('/')) return ChatCommand.Send
            return ChatCommand.Plan(args)
        }
        if (args.isNotEmpty()) return ChatCommand.Send
        return noArgumentCommand(name, provider)
    }

    private fun noArgumentCommand(name: String, provider: Provider): ChatCommand {
        return when (name) {
            "/diff" -> ChatCommand.Diff
            "/fork" -> ChatCommand.Fork
            "/branch" -> if (provider == Provider.Claude) ChatCommand.Fork else ChatCommand.Send
            "/clear", "/new" -> ChatCommand.Clear
            // Claude's other name for /clear.
            "/reset" -> if (provider == Provider.Claude) ChatCommand.Clear else ChatCommand.Send
            else -> ChatCommand.Send
        }
    }

    /** Completing a command leaves a space for arguments. Omit it when sending just the command. */
    fun promptForSend(draft: String): String {
        if (!draft.startsWith('/') && !draft.startsWith('$')) return draft
        val token = draft.trimEnd()
        return if (token.none(Char::isWhitespace)) token else draft
    }
}

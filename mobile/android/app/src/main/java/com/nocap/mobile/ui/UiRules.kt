package com.nocap.mobile.ui

import com.nocap.mobile.R
import com.nocap.mobile.core.ChatItem
import com.nocap.mobile.core.ConnectionStatus
import com.nocap.mobile.core.HarnessThreadSummary
import com.nocap.mobile.core.MobileUiState
import com.nocap.mobile.core.Provider
import com.nocap.mobile.core.ProviderSettings
import com.nocap.mobile.core.RecentWorkspace
import com.nocap.mobile.core.RemoteSessionTranscript
import com.nocap.mobile.core.RemoteRecentSession
import com.nocap.mobile.core.WsClientMsg
import java.text.Normalizer
import java.time.Instant
import java.time.OffsetDateTime
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject

/** Presentation rules with no Android dependencies, kept apart so they can be unit tested. */
internal object SettingsRules {
    // Values that remove a safety check. They are tinted as dangerous and need a confirmation to enter.
    private val dangerous = setOf("danger-full-access", "never", "bypassPermissions", "dontAsk")

    fun isDangerous(value: String?, provider: Provider? = null): Boolean =
        value in dangerous || (provider == Provider.Antigravity && value == "auto")

    fun forApprovalScope(settings: ProviderSettings, allowApprovals: Boolean): ProviderSettings {
        if (allowApprovals) return settings
        return when (settings) {
            is ProviderSettings.Codex -> settings.copy(
                approvalPolicy = settings.approvalPolicy?.takeUnless { it == "never" },
                sandboxMode = settings.sandboxMode?.takeUnless { it == "danger-full-access" },
            )
            is ProviderSettings.Claude -> settings.copy(
                permissionMode = settings.permissionMode?.takeIf { it == "default" || it == "plan" },
                allowedTools = emptyList(),
            )
            is ProviderSettings.Antigravity -> settings.copy(mode = "plan")
        }
    }

    // Highest first, as the Mac ranks them.
    private val efforts = listOf("persistent", "ultra", "max", "xhigh", "high", "medium", "low", "minimal")

    /** What a Claude model has unless the Mac says otherwise. */
    val claudeEfforts = listOf("low", "medium", "high", "xhigh", "max")

    /**
     * The effort a turn runs with. The [saved] one is kept through a change of model, so the model may not have it:
     * then the Mac uses the next lower one it does have, or else the next higher. Null if the model has no efforts.
     */
    fun effectiveEffort(saved: String?, supported: List<String>, default: String?): String? {
        if (supported.isEmpty()) return null
        if (saved == null || saved in supported) return saved ?: default
        val rank = efforts.indexOf(saved)
        if (rank < 0) return default
        return efforts.drop(rank + 1).firstOrNull { it in supported }
            ?: efforts.take(rank).lastOrNull { it in supported } ?: default
    }

    /** Last-resort label for a value the app has no name for: "some-new_mode" becomes "Some new mode". */
    fun prettify(slug: String): String {
        val words = slug.replace(Regex("([a-z0-9])([A-Z])"), "$1 $2").replace('-', ' ').replace('_', ' ').trim()
        return words.lowercase().replaceFirstChar { it.uppercase() }.ifEmpty { slug }
    }

    private val claudeModels = mapOf(
        "claude-fable-5-2" to "Fable 5.2", "claude-opus-5-5" to "Opus 5.5", "claude-sonnet-5-5" to "Sonnet 5.5",
        "claude-haiku-5-5" to "Haiku 5.5", "fable" to "Fable", "opus" to "Opus", "sonnet" to "Sonnet", "haiku" to "Haiku",
    )
    private val claudeAliases = listOf("fable", "opus", "sonnet", "haiku")

    // "claude-opus-5-5", optionally dated or with a context suffix, as the CLI reports the running model.
    private val claudeVersioned = Regex("^claude-([a-z]+)-(\\d+)-(\\d+)(?:-\\d{8})?(\\[1m])?$")

    /**
     * The Mac may advertise a Claude model with its id as the display name, so a
     * name that only repeats the id gives way to the app's own.
     */
    fun modelName(id: String, advertised: Map<String, String>): String =
        advertised[id]?.takeIf { it != id } ?: claudeModels[id] ?: claudeVersioned.matchEntire(id)?.let { match ->
            val (family, major, minor, wide) = match.destructured
            family.replaceFirstChar { it.uppercase() } + " $major.$minor" + if (wide.isEmpty()) "" else " (1M)"
        } ?: id

    /** "opus" for both the alias and `claude-opus-5-5`; null for a model that is not Claude's. */
    private fun claudeFamily(id: String) = claudeAliases.find { id == it || id.startsWith("claude-$it-") }

    /**
     * True when the Mac gives [alias] no versioned name of its own ("sonnet",
     * "Sonnet"), so it can only be matched to a full id by family.
     */
    private fun isBareAlias(alias: String, advertised: Map<String, String>): Boolean =
        advertised[alias]?.none { it.isDigit() } ?: true

    /**
     * Collapses a Claude alias and the one full id it stands for into a single
     * entry. The alias stays, as in Claude Code's own picker, unless [selected]
     * is the full id.
     *
     * When the Mac names the alias with a version ("Sonnet 5.5"), only a full id
     * with that same name is its twin, so an older version in the same family
     * ("claude-sonnet-5", "Sonnet 5") keeps its own row. A bare alias is matched
     * by family, and a family with several full ids is then left alone, since
     * the alias cannot be matched to one of them.
     */
    fun dedupeModels(
        ids: List<String>, selected: String? = null, advertised: Map<String, String> = emptyMap(),
    ): List<String> {
        val unique = ids.distinct()
        val dropped = HashSet<String>()
        for (alias in claudeAliases) {
            if (alias !in unique) continue
            val full = unique.filter { it != alias && claudeFamily(it) == alias }
            val twin = if (advertised.isEmpty() || isBareAlias(alias, advertised)) {
                full.singleOrNull()
            } else {
                val name = modelName(alias, advertised)
                full.filter { modelName(it, advertised).equals(name, ignoreCase = true) }.singleOrNull()
            } ?: continue
            dropped += if (selected == twin) alias else twin
        }
        return unique.filterNot { it in dropped }
    }

    /** Why a provider cannot be used, as a next step for the user. The Mac's own hint is English only. */
    fun unavailableHintResId(reason: String?): Int =
        if (reason == "cli_missing") R.string.unavailable_hint_cli_missing else R.string.unavailable_hint_default
}

internal enum class RuntimeStatus { Offline, Reconnecting, Stale, NeedsApproval, Working, Idle }

internal object RuntimeRules {
    const val STALE_AFTER_MS = 120_000L

    fun latestSync(previous: Long?, bootstrapMs: Long): Long? =
        if (bootstrapMs > (previous ?: 0L)) bootstrapMs else previous

    fun status(
        connection: ConnectionStatus, lastSyncedAt: Long?, now: Long,
        needsApproval: Boolean, working: Boolean,
    ): RuntimeStatus = when {
        connection.status in setOf("connecting", "reconnecting") -> RuntimeStatus.Reconnecting
        connection.status != "connected" -> RuntimeStatus.Offline
        needsApproval -> RuntimeStatus.NeedsApproval
        lastSyncedAt != null && now - lastSyncedAt >= STALE_AFTER_MS -> RuntimeStatus.Stale
        working -> RuntimeStatus.Working
        else -> RuntimeStatus.Idle
    }
}

internal enum class TapeStep { Plan, Read, Edit, Test, Run, Tool }

/** Only observed operations get a label. The approval marker is driven separately by the live queue. */
internal object TapeRules {
    private val test = Regex("""\b(test\w*|pytest|jest|vitest|check|lint|verify|build|assemble\w*)\b""")
    private val read = Regex("""\b(read\w*|view\w*|grep|rg|search\w*|find|cat|ls|glob|head|tail|sed|list\w*)\b""")
    private val edit = Regex("""\b(edit\w*|multiedit|write\w*|apply_patch|patch|replace\w*)\b""")

    fun activity(text: String?): TapeStep? {
        val line = text?.lowercase()?.replace('_', ' ') ?: return null
        return when {
            line.startsWith("plan") -> TapeStep.Plan
            read.containsMatchIn(line) -> TapeStep.Read
            edit.containsMatchIn(line) || "apply patch" in line -> TapeStep.Edit
            test.containsMatchIn(line) -> TapeStep.Test
            else -> null
        }
    }

    fun steps(items: List<ChatItem>, turnId: String? = null): List<TapeStep> {
        val latest = turnId ?: items.lastOrNull { it.turnId != null }?.turnId
        val result = mutableListOf<TapeStep>()
        for (item in items.asReversed()) {
            if (latest != null && item.turnId != latest) continue
            if (item.role == "user") break
            val step = when (item.kind) {
                "plan" -> TapeStep.Plan
                "file_change", "diff" -> TapeStep.Edit
                "command", "tool_call", "subagent" -> {
                    activity(ToolCallRules.toolName(item)) ?: run {
                        val command = ToolCallRules.commandText(item)
                        activity(command ?: item.title)
                            ?: if (command != null || item.kind == "command") TapeStep.Run else TapeStep.Tool
                    }
                }
                else -> continue
            }
            if (step != result.lastOrNull()) result.add(step)
            if (result.size == 4) break
        }
        return result.reversed()
    }
}

internal data class OutputPreview(val head: String, val omitted: Int, val tail: String)

internal fun outputPreview(output: String): OutputPreview {
    val lines = output.trimEnd('\r', '\n').lineSequence()
    val head = ArrayList<String>(5)
    val tail = ArrayDeque<String>(7)
    var omitted = 0
    for (line in lines) {
        if (head.size < 5) head.add(line) else {
            if (tail.size == 7) {
                tail.removeFirst()
                omitted++
            }
            tail.addLast(line)
        }
    }
    return if (omitted == 0) OutputPreview(output, 0, "")
    else OutputPreview(head.joinToString("\n"), omitted, tail.joinToString("\n"))
}

internal object RateLimitRules {
    private val exhausted = Regex(
        """rate[ _-]?limit|quota|usage[ _-]?limit|hit your (?:session |weekly )?limit\b|limit (reached|exceeded)|too many requests|\b429\b|out of credits|insufficient credits|사용량.*한도|한도.*(초과|도달)|할당량""",
        RegexOption.IGNORE_CASE,
    )

    fun isSubscriptionLimit(text: String) = text == "subscription_limit" || text == "codex_error: subscription_limit"

    private fun isExhausted(text: String) = isSubscriptionLimit(text) || exhausted.containsMatchIn(text)

    fun failedTurn(items: List<ChatItem>, lastError: String?): Boolean {
        if (lastError != null && isExhausted(lastError)) return true
        val latest = items.lastOrNull { it.turnId != null }?.turnId
        return items.asReversed().asSequence().takeWhile { it.role != "user" }.any {
            (it.turnId == null || it.turnId == latest) &&
                (it.kind == "error" || it.status in setOf("failed", "error")) &&
                (isExhausted(it.text) || isExhausted(it.title.orEmpty()))
        }
    }

    /** A string for a Claude rate-limit status, or null for one this build has no word for. */
    fun statusResId(status: String): Int? = when (status) {
        "allowed" -> R.string.rate_limit_allowed
        "allowed_warning", "warning" -> R.string.rate_limit_warning
        "rejected", "blocked" -> R.string.rate_limit_rejected
        else -> null
    }

    /** "5h" for `five_hour`: a window name short enough for a pill and the same in every language. */
    fun windowLabel(window: String): String = when (window) {
        "five_hour" -> "5h"
        "seven_day" -> "7d"
        "seven_day_opus" -> "7d Opus"
        "seven_day_sonnet" -> "7d Sonnet"
        else -> SettingsRules.prettify(window)
    }
}

internal object TokenRules {
    /**
     * How full the model's context is, as a whole percentage, or null when the provider reports no window.
     * A long thread's running total can pass the window, so the share stops at 100.
     */
    fun contextPercent(totalTokens: ULong, contextWindow: ULong?): Int? {
        if (contextWindow == null || contextWindow == 0uL) return null
        return Math.round(100.0 * totalTokens.toDouble() / contextWindow.toDouble()).coerceAtMost(100L).toInt()
    }
}

// Subagents belong to the same contiguous run as the other steps in a turn.
internal val stepKinds = setOf("tool_call", "command", "file_change", "reasoning", "subagent")

internal object TranscriptRules {
    /**
     * Whether an item belongs in the transcript. The Mac publishes bookkeeping
     * (session init, turn results) as system items and as artifacts that carry
     * only metadata; drawn, they are empty cards.
     */
    fun visible(item: ChatItem): Boolean =
        (item.role != "system" || item.kind == "error" || (item.kind == "artifact" && item.text.isNotBlank())) &&
            !isFocus(item) &&
            !(item.kind == "artifact" && item.text.isBlank() && item.title.isNullOrBlank() && !ViewedImageRules.matches(item))

    /** Antigravity's own line on what it is about. The bar on top shows it, not the transcript. */
    fun isFocus(item: ChatItem) = item.kind == "artifact" && item.title == "focus"
}

internal object ErrorRules {
    private val codes = mapOf(
        "tls_verification_failed" to R.string.error_tls_verification_failed,
        "pairing_rejected" to R.string.error_pairing_rejected,
        "thread_not_found" to R.string.error_thread_not_found,
        "turn_active" to R.string.error_turn_active,
        "turn_mismatch" to R.string.error_turn_mismatch,
        "thread_initializing" to R.string.error_thread_initializing,
        "thread_already_open" to R.string.error_thread_already_open,
        "session_unavailable" to R.string.error_session_unavailable,
        "switched_session_unavailable" to R.string.error_session_unavailable,
        "resume_id_mismatch" to R.string.error_session_unavailable,
        "unsupported_provider" to R.string.error_unsupported_provider,
        "settings_provider_mismatch" to R.string.error_unsupported_provider,
        "steer_unsupported" to R.string.error_steer_unsupported,
        "interrupt_unsupported" to R.string.error_interrupt_unsupported,
        "approval_expired" to R.string.error_approval_expired,
        "approval_not_pending" to R.string.error_approval_expired,
        "invalid_answers" to R.string.error_invalid_answers,
        "missing_answers" to R.string.error_invalid_answers,
        "permission_denied" to R.string.error_forbidden,
        "forbidden" to R.string.error_forbidden,
        "unrequested_permissions" to R.string.error_forbidden,
        "rpc_timeout" to R.string.error_timeout,
        "transport_closed" to R.string.error_mac_restarting,
        "shutdown" to R.string.error_mac_restarting,
        "restart_required" to R.string.error_mac_restarting,
        "command_id_conflict" to R.string.error_invalid_command,
        "invalid_command" to R.string.error_invalid_command,
        "invalid_approval_decision" to R.string.error_invalid_command,
        "control_error" to R.string.error_invalid_command,
        "antigravity_desktop_only" to R.string.error_antigravity_desktop_only,
        "api_credit_mode_desktop_only" to R.string.error_api_credit_mode_desktop_only,
        "attachment_not_found" to R.string.error_attachment_not_found,
        "approval_scope_required" to R.string.error_approval_scope_required,
        "remote_cwd_not_allowed" to R.string.error_remote_cwd_not_allowed,
        "cwd_not_found" to R.string.error_cwd_not_found,
        "cwd_required" to R.string.error_cwd_required,
        "invalid_resume_id" to R.string.error_invalid_resume_id,
        "invalid_settings" to R.string.error_invalid_settings,
        "command_queue_full" to R.string.error_command_queue_full,
        "command_too_large" to R.string.error_command_too_large,
        "no_active_turn" to R.string.error_no_active_turn,
        "invalid_message" to R.string.error_invalid_message,
        "dispatch_cancelled" to R.string.error_dispatch_cancelled,
        "cli_missing" to R.string.error_cli_missing,
        "agy_login_required" to R.string.error_agy_login_required,
        "not_a_git_repo" to R.string.error_not_a_git_repo,
        "git_repo_has_no_commits" to R.string.error_git_repo_has_no_commits,
        "worktree_create_failed" to R.string.error_worktree_create_failed,
        "preview_expired" to R.string.error_relay_preview_expired,
        "same_provider" to R.string.error_relay_same_provider,
        "relay_dispatch_failed" to R.string.error_relay_dispatch_failed,
        "repair_required" to R.string.connection_repair_required,
        "endpoint_gone" to R.string.connection_repair_required,
        "device_offline" to R.string.connection_disconnected,
        "mac_unreachable" to R.string.pairing_error_unreachable,
        "invalid_response" to R.string.vm_state_unreadable,
        "Could not reach pairing endpoint" to R.string.pairing_error_unreachable,
        // The Mac's harness names a missing login first among the reasons agy quits at launch.
        "agy exited during startup" to R.string.error_agy_login_required,
    )
    private val slug = Regex("^[a-z0-9_]+$")

    /** The Mac appends detail to some codes, as in "transport_closed: broken pipe". */
    fun head(raw: String) = raw.substringBefore(": ").trim()

    /** The sentence for a wire error, matched whole or by the code before ": ". Null for anything else. */
    fun resId(raw: String): Int? = if (isCodexActiveWriterError(raw)) R.string.codex_writer_locked
        else if (RateLimitRules.isSubscriptionLimit(raw.trim())) R.string.error_subscription_limit
        else codes[raw.trim()] ?: codes[head(raw)]

    fun submissionErrorRes(result: String?): Int? = when (result) {
        "" -> null
        null, "device_offline" -> R.string.vm_not_queued
        else -> resId(result) ?: R.string.vm_not_queued
    }

    /**
     * The code to name in the generic sentence when [raw] is a wire code this
     * build has no sentence for. Null when it is already a sentence, which is
     * shown as it is.
     */
    fun unknownCode(raw: String): String? {
        val text = raw.trim()
        if (resId(text) != null) return null
        if (slug.matches(text)) return text
        // A lone word before a colon is prose ("error: disk full"); a snake_case one is a code.
        return head(text).takeIf { it != text && '_' in it && slug.matches(it) }
    }
}

/** What an approval or a tool call is about, in the form a phone can show: a command, or a diff. */
internal data class ToolView(val command: String? = null, val diff: String? = null, val note: String? = null)

internal data class ToolDetails(
    val command: String?, val path: String?, val startLine: Int?, val endLine: Int?,
    val summary: String?, val query: String?, val pattern: String?, val url: String?,
    val output: String, val durationSeconds: String?,
) {
    val location: String? get() = path?.let {
        when {
            startLine == null -> it
            endLine == null || endLine == startLine -> "$it:$startLine"
            else -> "$it:$startLine–$endLine"
        }
    }
}

/** Pure rules for showing a tool call: its one-line form, and the command or diff inside its JSON input. */
internal object ToolCallRules {
    // In the order a reader wants them: what was run, then which file, then what was searched for.
    private val argumentKeys = listOf("CommandLine", "command", "cmd", "Path", "file_path", "notebook_path", "Pattern", "pattern",
        "Query", "query", "Url", "url", "toolSummary", "description", "path", "prompt", "skill")
    private val inputKeys = listOf("input", "arguments", "args")
    private val shellTools = setOf("bash", "shell", "local_shell", "run_command", "run_shell_command", "exec_command", "execute_command")
    private val editTools = setOf("edit", "multiedit", "write")

    private fun JsonObject.text(key: String): String? = (this[key] as? JsonPrimitive)?.takeIf { it.isString }?.content

    private fun JsonObject?.commandArrayText(): String? =
        (this?.get("command") as? JsonArray)?.mapNotNull { (it as? JsonPrimitive)?.content }?.joinToString(" ")

    private fun JsonObject?.field(vararg keys: String): String? =
        keys.firstNotNullOfOrNull { key -> this?.text(key)?.takeIf(String::isNotBlank) }

    private fun parameters(value: JsonElement?): JsonObject? {
        val parsed = if (value is JsonPrimitive && value.isString)
            runCatching { Json.parseToJsonElement(value.content) }.getOrNull() else value
        return when (parsed) {
            is JsonObject -> parsed
            is JsonArray -> buildJsonObject {
                for (entry in parsed.filterIsInstance<JsonObject>()) {
                    val key = entry.field("name", "key") ?: continue
                    put(key, entry["value"] ?: continue)
                }
            }
            else -> null
        }
    }

    private fun JsonElement?.outputText(): String? = when (this) {
        null, JsonNull -> null
        is JsonPrimitive -> content.takeIf(String::isNotBlank)
        is JsonArray -> mapNotNull { it.outputText() }.joinToString("\n").takeIf(String::isNotBlank)
        is JsonObject -> listOfNotNull(field("stdout"), field("stderr")).takeIf { it.isNotEmpty() }?.joinToString("\n")
            ?: field("text", "output", "content") ?: if (isEmpty()) null else toString()
    }

    /** A tool call's arguments. Claude nests the call under `block` once the message is complete. */
    fun input(metadata: JsonElement?): JsonObject? {
        val root = metadata as? JsonObject ?: return null
        return parameters((root["tool_info"] as? JsonObject)?.get("parameters"))
            ?: inputKeys.firstNotNullOfOrNull { parameters(root[it]) }
            ?: (root["block"] as? JsonObject)?.let { block -> inputKeys.firstNotNullOfOrNull { block[it] as? JsonObject } }
    }

    /**
     * Whether a Claude call has not returned yet. Claude completes a call as soon as it is sent, and only its result says
     * that it has run. A search on Claude's own servers never gets one.
     */
    fun awaitsResult(metadata: JsonElement?): Boolean {
        val root = metadata as? JsonObject
        return (root?.get("block") as? JsonObject).field("type") == "tool_use" &&
            root?.get("tool_result") !is JsonObject && (root?.get("tool_use_result") ?: JsonNull) == JsonNull
    }

    fun toolName(item: ChatItem): String? {
        val root = item.metadata as? JsonObject
        return item.toolName?.takeIf(String::isNotBlank) ?: (root?.get("tool_info") as? JsonObject).field("name", "tool_name")
            ?: (root?.get("block") as? JsonObject).field("name") ?: root.field("name")
    }

    /** The one argument worth showing inline, such as the path in `Read(src/main.rs)`. */
    fun argument(command: String?, metadata: JsonElement?): String? {
        command?.lineSequence()?.firstOrNull { it.isNotBlank() }?.let { return it.trim() }
        val input = input(metadata)
        for (key in argumentKeys) {
            val line = input?.text(key).orEmpty().lineSequence().firstOrNull { it.isNotBlank() }?.trim() ?: continue
            return if (key.endsWith("path", ignoreCase = true)) shortPath(line) else line
        }
        val root = metadata as? JsonObject
        return (root?.get("tool_info") as? JsonObject).field("toolSummary") ?: root.field("toolSummary")
    }

    /** The command in [details], without assembling the call's output. */
    fun commandText(item: ChatItem): String? {
        item.command?.takeIf(String::isNotBlank)?.let { return it }
        val args = input(item.metadata)
        return args.field("CommandLine", "command", "cmd") ?: args.commandArrayText()
    }

    /** Preserve the full operands and output for inspection, independently of the one-line preview. */
    fun details(item: ChatItem): ToolDetails {
        val root = item.metadata as? JsonObject
        val info = root?.get("tool_info") as? JsonObject
        val args = input(root)
        fun line(key: String) = (args?.get(key) as? JsonPrimitive)?.content?.toIntOrNull()?.takeIf { it > 0 }
        val seconds = (info?.get("duration_seconds") ?: root?.get("duration_seconds")) as? JsonPrimitive
        val duration = seconds?.content?.takeIf { it.toDoubleOrNull()?.let { n -> n.isFinite() && n >= 0 } == true }
        val output = info?.get("output").outputText()
            ?: item.text.takeIf(String::isNotBlank)
            ?: root.field("aggregatedOutput", "aggregated_output")
            ?: (root?.get("tool_use_result") as? JsonObject)?.let { result ->
                listOfNotNull(result.field("stdout"), result.field("stderr")).joinToString("\n")
            }
        return ToolDetails(
            item.command?.takeIf(String::isNotBlank) ?: args.field("CommandLine", "command", "cmd")
                ?: args.commandArrayText(),
            args.field("Path", "file_path", "notebook_path", "path"), line("StartLine"), line("EndLine"),
            args.field("toolSummary", "description") ?: info.field("toolSummary") ?: root.field("toolSummary"),
            args.field("Query", "query"), args.field("Pattern", "pattern"), args.field("Url", "url"),
            output.orEmpty(), duration,
        )
    }

    /** One display row per message, single step, or contiguous run of steps from the same turn. */
    fun groupSteps(items: List<ChatItem>): List<List<ChatItem>> = buildList {
        var start = 0
        while (start < items.size) {
            val first = items[start]
            var end = start + 1
            if (first.kind in stepKinds) {
                while (end < items.size && items[end].kind in stepKinds && items[end].turnId == first.turnId) end++
            }
            add(items.subList(start, end))
            start = end
        }
    }

    data class StepCounts(val commands: Int, val files: Int)

    fun countSteps(steps: List<ChatItem>): StepCounts {
        var commands = 0
        var unnamedFiles = 0
        val paths = mutableSetOf<String>()
        for (item in steps) {
            val args = input(item.metadata)
            if (item.kind == "command" || !item.command.isNullOrBlank() || args.field("CommandLine", "command", "cmd") != null ||
                toolName(item)?.lowercase() in shellTools) commands++
            val changed = itemDiff(item)?.let { DiffRules.summarize(it).files }.orEmpty()
            val path = args.field("Path", "file_path", "notebook_path", "path")
            when {
                changed.isNotEmpty() -> paths.addAll(changed)
                // A search names the place where it looks.
                path != null && StepRules.workOf(item) != StepWork.Search -> paths.add(path)
                item.kind == "file_change" -> unnamedFiles++
            }
        }
        return StepCounts(commands, paths.size + unnamedFiles)
    }

    /** [path] as seen from [folder], or as it is when it lies somewhere else. */
    fun within(folder: String?, path: String): String {
        val home = folder?.let(GroupingText::nfc)?.trim('/')?.takeIf(String::isNotEmpty) ?: return path
        // Antigravity's changes name a file without the first slash. A short folder such as `/app` can have an `app/` of its own.
        val whole = GroupingText.nfc(if (path.startsWith('/')) path.drop(1) else path.takeIf { '/' in home } ?: return path)
        return whole.removePrefix("$home/").takeUnless { it == whole || it.isEmpty() } ?: path
    }

    /** The file name and its folder: enough to recognise a path without filling the row. */
    fun shortPath(path: String): String = path.trimEnd('/').split('/').takeLast(2).joinToString("/").ifEmpty { path }

    /** The first non-blank line of [output] and how many non-blank lines follow it, or null when there is nothing to show. */
    fun firstLine(output: String): Pair<String, Int>? {
        val lines = output.lineSequence().filter { it.isNotBlank() }.toList()
        return lines.firstOrNull()?.let { it.trim() to lines.size - 1 }
    }

    // A trailing newline ends the last line; it is not one more empty line.
    private fun lines(text: String): List<String> = if (text.isEmpty()) emptyList() else text.removeSuffix("\n").split('\n')

    /**
     * One hunk replacing [old] with [new]. The input does not say where in the
     * file the text sits, so the hunk is numbered from 1; the counts are real and
     * keep a changed line that itself starts with "-- " or "++ " from reading as
     * a file header.
     */
    private fun hunk(old: String, new: String): List<String> {
        val removed = lines(old)
        val added = lines(new)
        val from = if (removed.isEmpty()) 0 else 1
        return listOf("@@ -$from,${removed.size} +1,${added.size} @@") + removed.map { "-$it" } + added.map { "+$it" }
    }

    /**
     * The readable form of a tool's JSON input: the command of a shell tool, or
     * a unified diff built from an Edit, MultiEdit or Write. Null when the input
     * is some other tool's, which is then shown as it came.
     */
    fun approvalView(toolName: String?, toolInput: JsonElement?): ToolView? {
        val input = toolInput as? JsonObject ?: return null
        val tool = toolName.orEmpty().lowercase()
        if (tool in shellTools) {
            val command = input.text("command") ?: input.commandArrayText()
            return command?.takeIf { it.isNotBlank() }?.let { ToolView(command = it, note = input.text("description")?.takeIf(String::isNotBlank)) }
        }
        if (tool !in editTools) return null
        val path = input.text("file_path")?.takeIf { it.isNotBlank() } ?: return null
        val edits = (input["edits"] as? JsonArray)?.mapNotNull { it as? JsonObject } ?: listOf(input)
        val hunks = edits.flatMap { edit ->
            val old = edit.text("old_string")
            val new = edit.text("new_string") ?: edit.text("content")
            if (new == null || (old.isNullOrEmpty() && new.isEmpty())) emptyList() else hunk(old.orEmpty(), new)
        }
        return if (hunks.isEmpty()) null else ToolView(diff = (listOf("--- $path", "+++ $path") + hunks).joinToString("\n"))
    }

    /** The unified diff of a finished Claude edit, whose tool result carries the file path and structured hunks. */
    fun claudePatch(metadata: JsonElement?): String? {
        val result = (metadata as? JsonObject)?.get("tool_use_result") as? JsonObject ?: return null
        val path = result.text("filePath")?.takeIf { it.isNotBlank() } ?: return null
        val hunks = result["structuredPatch"] as? JsonArray ?: return null
        val body = hunks.mapNotNull { it as? JsonObject }.flatMap { hunk ->
            val lines = (hunk["lines"] as? JsonArray)?.mapNotNull { line -> (line as? JsonPrimitive)?.takeIf { it.isString }?.content }
                ?: return@flatMap emptyList()
            fun number(key: String) = (hunk[key] as? JsonPrimitive)?.content.orEmpty()
            listOf("@@ -${number("oldStart")},${number("oldLines")} +${number("newStart")},${number("newLines")} @@") + lines
        }
        return if (body.isEmpty()) null else (listOf("--- $path", "+++ $path") + body).joinToString("\n")
    }

    fun fileDiff(item: ChatItem): String? = item.diff?.takeIf(String::isNotBlank) ?: item.text.takeIf(String::isNotBlank)
        ?: (item.metadata as? JsonObject).field("diff")

    /**
     * The unified diff an item contributes to its turn, whichever provider made
     * it: Codex sends one, Claude's is rebuilt from its edit. A Claude edit still
     * running, or a Write whose result has no hunks, shows what it was asked to
     * change. Null for an item that changed nothing.
     */
    fun itemDiff(item: ChatItem): String? = when (item.kind) {
        "diff", "file_change" -> TurnChangedFilesRules.displayPatch(item.metadata, fileDiff(item))
        "tool_call" -> item.diff?.takeIf(String::isNotBlank) ?: claudePatch(item.metadata)
            ?: approvalView(item.toolName ?: item.title, input(item.metadata))?.diff?.takeIf { item.status !in setOf("failed", "error") }
        else -> null
    }
}

internal object IdentityMask {
    private val email = Regex("""[\p{L}\p{N}_+%.'!-]+@[\p{L}\p{N}-]+(?:\.[\p{L}\p{N}-]+)*""")

    fun mask(label: String): String = if ('@' !in label) label else email.replace(label) { match ->
        val local = match.value.substringBefore('@')
        val domain = match.value.substringAfter('@')
        val suffix = domain.lastIndexOf('.').takeIf { it >= 0 }?.let(domain::substring).orEmpty()
        local.take(2) + "•••@" + domain.take(1) + "•••" + suffix
    }
}

internal enum class DiffLine { Header, Hunk, Added, Removed, Context }

internal class DiffSummary(val kinds: List<DiffLine>, val files: List<String>, val added: Int, val removed: Int) {
    val changed get() = added + removed
}

internal object DiffRules {
    /** A diff longer than this folds to its first lines until opened. */
    const val FOLD_LINES = 40

    /** How many of [lines] a folded diff leaves out. */
    fun hidden(lines: Int): Int = (lines - FOLD_LINES).coerceAtLeast(0)

    /** Split on structural headers only. A removed line can itself look like a file header. */
    fun files(diff: String, title: String? = null): List<Pair<String?, String>> {
        val kinds = summarize(diff).kinds
        val lines = diff.split('\n')
        val starts = mutableListOf<Int>()
        var gitHeaderPending = false
        for ((index, line) in lines.withIndex()) {
            if (kinds[index] != DiffLine.Header) continue
            when {
                line.startsWith("diff --git ") -> {
                    starts.add(index)
                    gitHeaderPending = true
                }
                line.startsWith("--- ") && lines.getOrNull(index + 1)?.startsWith("+++") == true -> {
                    if (!gitHeaderPending) starts.add(index)
                    gitHeaderPending = false
                }
                line.startsWith("*** ") && line.contains(" File: ") -> starts.add(index)
            }
        }
        if (starts.isEmpty()) return listOf(title to diff)
        return starts.mapIndexed { i, start ->
            val chunk = lines.subList(if (i == 0) 0 else start, starts.getOrNull(i + 1) ?: lines.size).joinToString("\n")
            val name = summarize(chunk).files.firstOrNull() ?: lines[start].substringAfter(" File: ", "").ifBlank { title }
            name to chunk
        }
    }

    /**
     * [patch] without the lines at its top that only name its file. A removed SQL comment looks just like one of them, and
     * Codex's log says only there that a file was moved.
     */
    fun withoutFileNames(patch: String): String {
        val lines = patch.split('\n')
        val names = lines.indexOfFirst { it.startsWith("--- ") }
        if (names < 0 || lines.getOrNull(names + 1)?.startsWith("+++ ") != true) return patch
        val top = lines.take(names).filterNot { it.startsWith("diff --git ") || it.startsWith("index ") }
        if (top.any { line -> HEADER_PREFIXES.none(line::startsWith) }) return patch
        if (top.isEmpty() && path(lines[names])?.let { it != path(lines[names + 1]) } == true) return patch
        return (top + lines.drop(names + 2)).joinToString("\n").ifBlank { patch }
    }

    private val gitHeader = Regex("^diff --git a/(.+) b/(.+)$")
    private val hunkHeader = Regex("^@@ -\\d+(?:,(\\d+))? \\+\\d+(?:,(\\d+))? @@")

    private fun path(line: String): String? = line.drop(4).substringBefore('\t').trim()
        .removePrefix("a/").removePrefix("b/").takeIf { it.isNotEmpty() && it != "/dev/null" && it != "dev/null" }

    /**
     * Classifies each line of a unified diff. `---`/`+++` only count as file
     * headers outside a hunk's line budget, so a removed line whose content
     * starts with "-- " is still a removal.
     */
    fun summarize(diff: String): DiffSummary {
        val lines = diff.split('\n')
        val kinds = ArrayList<DiffLine>(lines.size)
        val files = LinkedHashSet<String>()
        var added = 0
        var removed = 0
        var oldLeft = 0
        var newLeft = 0
        var sawHunk = false
        for ((index, line) in lines.withIndex()) {
            val inHunk = oldLeft > 0 || newLeft > 0
            kinds += when {
                line.startsWith("@@") -> {
                    val counts = hunkHeader.find(line)
                    oldLeft = counts?.groupValues?.get(1)?.toIntOrNull() ?: if (counts != null) 1 else 0
                    newLeft = counts?.groupValues?.get(2)?.toIntOrNull() ?: if (counts != null) 1 else 0
                    sawHunk = true
                    DiffLine.Hunk
                }
                !inHunk && line.startsWith("diff --git") -> {
                    gitHeader.find(line)?.let { files += it.groupValues[2] }
                    DiffLine.Header
                }
                !inHunk && (line.startsWith("--- ") || line == "---") &&
                    (lines.getOrNull(index + 1)?.startsWith("+++") == true || !sawHunk) -> {
                    DiffLine.Header
                }
                !inHunk && (line.startsWith("+++ ") || line == "+++") -> {
                    (path(line) ?: lines.getOrNull(index - 1)?.takeIf { it.startsWith("--- ") }?.let(::path))?.let { files += it }
                    DiffLine.Header
                }
                !inHunk && HEADER_PREFIXES.any { line.startsWith(it) } -> DiffLine.Header
                line.startsWith("+") -> {
                    added++
                    if (newLeft > 0) newLeft--
                    DiffLine.Added
                }
                line.startsWith("-") -> {
                    removed++
                    if (oldLeft > 0) oldLeft--
                    DiffLine.Removed
                }
                else -> {
                    if (!line.startsWith("\\")) {
                        if (oldLeft > 0) oldLeft--
                        if (newLeft > 0) newLeft--
                    }
                    DiffLine.Context
                }
            }
        }
        return DiffSummary(kinds, files.toList(), added, removed)
    }

    private val HEADER_PREFIXES = listOf(
        "index ", "new file mode", "deleted file mode", "old mode", "new mode", "similarity index",
        "rename from", "rename to", "Binary files", "*** Begin Patch", "*** End Patch", "*** Update File:",
        "*** Add File:", "*** Delete File:",
    )
}

internal object DeviceNames {
    private const val MAX = 40

    /**
     * A name a person would recognise in the Mac's device list. Prefers the name
     * the user gave the phone, then "Maker Model", and never returns a raw
     * emulator build string such as `sdk_gphone64_arm64`.
     */
    fun friendly(userName: String?, manufacturer: String?, model: String?): String {
        val named = userName?.trim().orEmpty()
        if (named.isNotEmpty() && !isBuildString(named)) return named.take(MAX)
        val device = model?.trim().orEmpty()
        if (device.isEmpty()) return "Android"
        if (isBuildString(device)) return "Android Emulator"
        val maker = manufacturer?.trim().orEmpty().takeUnless { it.isEmpty() || it.equals("unknown", true) }
            ?.replaceFirstChar { it.uppercase() }
        val full = if (maker == null || device.startsWith(maker, ignoreCase = true)) device else "$maker $device"
        return full.take(MAX).trim()
    }

    private fun isBuildString(value: String) =
        value.startsWith("sdk_", true) || value.contains("gphone", true) || value.contains("emulator", true) ||
            value.startsWith("Android SDK built for", true)
}

/** The four Herdr inbox states, most urgent first: the declaration order is the urgency order. */
internal enum class AgentInboxStatus { NeedsYou, Working, DoneUnread, Idle }

/** Live threads split by state. Each list is newest first. */
internal data class InboxSections(
    val needsYou: List<HarnessThreadSummary>,
    val working: List<HarnessThreadSummary>,
    val doneUnread: List<HarnessThreadSummary>,
    val idleLive: List<HarnessThreadSummary>,
) {
    val isEmpty get() = needsYou.isEmpty() && working.isEmpty() && doneUnread.isEmpty() && idleLive.isEmpty()
}

enum class SearchFieldScope(val wire: String, val label: Int) {
    Overview("overview", R.string.search_overview),
    Title("title", R.string.search_match_title),
    Project("project", R.string.search_match_project),
    Prompt("user", R.string.search_match_prompt),
    Reply("assistant", R.string.search_match_reply),
    All("all", R.string.search_everything);

    companion object {
        fun restore(value: String?) = entries.firstOrNull { it.wire == value } ?: Overview
    }

    fun accepts(role: String) = when (this) {
        Overview -> role == "project" || role == "title"
        All -> true
        else -> role == wire
    }

    // Cached previews don't record the speaker. Only a role-tagged result from
    // the Mac can satisfy a prompt-only or reply-only search.
    fun matches(needle: String, title: String, project: String?, cwd: String?, vararg extra: String?): Boolean {
        if (needle.isEmpty()) return true
        return when (this) {
            Overview -> GroupingText.matches(needle, title, project, cwd)
            Project -> GroupingText.matches(needle, project, cwd)
            Title -> GroupingText.matches(needle, title)
            Prompt, Reply -> false
            All -> GroupingText.matches(needle, title, project, cwd, *extra)
        }
    }
}

internal object SearchQueryRules {
    // The Mac can clear selection without a Back action. Ignore the outgoing home screen during a chat transition.
    fun canSearchHome(session: SessionUi, selectedThreadId: String?) =
        session.homeVisible || (selectedThreadId == null && session.previewSource == null)

    // Kotlin's isWhitespace covers Unicode separators, but not NEXT LINE.
    fun isSpace(char: Char) = char.isWhitespace() || char == '\u0085'

    fun normalized(rawQuery: String) = GroupingText.nfc(rawQuery).trim(::isSpace)

    fun isDeepSearchable(rawQuery: String): Boolean {
        val trimmed = normalized(rawQuery)
        return trimmed.length >= 2 || (trimmed.length == 1 && isCompleteCjkOrHangul(trimmed[0]))
    }

    // Standalone compatibility and conjoining Jamo are still being composed by the IME.
    private fun isCompleteCjkOrHangul(c: Char) = when (c) {
        in '\uAC00'..'\uD7A3', in '\u4E00'..'\u9FFF', in '\u3040'..'\u309F', in '\u30A0'..'\u30FF' -> true
        else -> false
    }

    fun compactFold(text: String): String = compact(GroupingText.fold(text))

    fun compact(folded: String): String = if (folded.any(::isSpace)) folded.filterNot(::isSpace) else folded

    private val spaces = Regex("[\\s\\p{Z}\u0085\u001C-\u001F]+")
    fun terms(folded: String) = folded.split(spaces).filter { it.isNotEmpty() }
}

/** Text and time helpers shared by the inbox and the project list. */
internal object GroupingText {
    /** macOS hands out decomposed Hangul in paths; composed, "프로젝트" equals itself wherever it came from. */
    fun nfc(text: String): String =
        if (text.all { it < '\u0080' }) text else Normalizer.normalize(text, Normalizer.Form.NFC)

    fun fold(text: String): String = SearchQueryRules.normalized(text).lowercase()

    /** Terms may span fields, but removing spaces must never join two unrelated fields. */
    fun matches(needle: String, vararg fields: String?): Boolean {
        if (needle.isEmpty()) return true
        val compact = SearchQueryRules.compact(needle)
        if (compact == needle) {
            // The common single-term path only needs one pass and no list of folded fields.
            return fields.any { field ->
                val value = fold(field ?: return@any false)
                needle in value || (needle.length >= 2 && value.length > needle.length &&
                    needle in SearchQueryRules.compact(value))
            }
        }
        val folded = fields.mapNotNull { field ->
            val value = field?.let(::fold) ?: return@mapNotNull null
            if (needle in value) return true
            value
        }
        val terms = SearchQueryRules.terms(needle)
        if (terms.all { term -> folded.any { term in it } }) return true
        return compact.length >= 2 && folded.any { compact in SearchQueryRules.compact(it) }
    }

    /** Epoch milliseconds of an RFC 3339 timestamp, or 0 for one that is missing or unreadable. */
    fun millis(timestamp: String?): Long {
        val text = timestamp?.trim().orEmpty()
        if (text.isEmpty()) return 0
        return runCatching { Instant.parse(text).toEpochMilli() }
            .recoverCatching { OffsetDateTime.parse(text).toInstant().toEpochMilli() }
            .getOrDefault(0)
    }
}

/** Parses each timestamp once for the length of one sort. */
private class ParsedTimes {
    private val parsed = HashMap<String, Long>()
    fun millis(timestamp: String?): Long =
        if (timestamp == null) 0L else parsed.getOrPut(timestamp) { GroupingText.millis(timestamp) }
}

internal fun freshestMacTranscript(
    watched: RemoteSessionTranscript?, http: RemoteSessionTranscript?, watchEnded: Boolean,
): RemoteSessionTranscript? = when {
    watched == null -> http
    http == null -> watched
    watched.revision == http.revision -> if (watchEnded) http else watched
    watched.revision > http.revision -> watched
    else -> http
}

private fun preferMacRow(row: RemoteRecentSession?, transcript: RemoteSessionTranscript?): Boolean {
    if (row == null) return false
    if (transcript == null) return true
    if (row.revision > 0uL && transcript.revision > 0uL) return row.revision > transcript.revision
    return row.turnCompleted && !transcript.turnCompleted &&
        GroupingText.millis(row.updatedAt) >= GroupingText.millis(transcript.updatedAt)
}

internal fun resolveMacLiveness(row: RemoteRecentSession?, transcript: RemoteSessionTranscript?): Boolean =
    if (preferMacRow(row, transcript)) row?.isActive == true else transcript?.isActive == true

internal fun resolveMacActivity(row: RemoteRecentSession?, transcript: RemoteSessionTranscript?): String? =
    if (preferMacRow(row, transcript)) row?.liveActivity else transcript?.liveActivity

internal object InboxRules {
    private val busy = setOf("running", "in_progress", "inProgress", "stopping", "starting", "initializing")
    private val settled = setOf("idle", "error")
    private val worktree = Regex("/(?:\\.nocap-worktrees|\\.claude/worktrees)/([^/]+)")

    private fun findWorktree(cwd: String): MatchResult? =
        if ("/.nocap-worktrees/" in cwd || "/.claude/worktrees/" in cwd) worktree.find(cwd) else null

    // An idle summary can be a poll behind the Mac. Only the Mac can verify an empty chat.
    fun canTryEmptyClose(row: HarnessThreadSummary, macWork: Boolean, hasDraft: Boolean) =
        row.status == "idle" && row.activeTurnId == null && row.pendingApprovalCount == 0uL &&
            row.lastCompletedSeq == null && row.lastError == null && row.interruptedReason == null && !macWork && !hasDraft

    const val CLOSE_CONFIRMATION_REQUIRED = "close_confirmation_required"

    /** The first problem to show. A close that needs an answer has its own dialog and must not hide a real one. */
    fun firstProblem(vararg candidates: String?): String? = candidates.firstOrNull { it != null && it != CLOSE_CONFIRMATION_REQUIRED }

    fun refusedEmptyClose(command: TrackedCommand): Pair<String, String>? {
        val close = command.message as? WsClientMsg.CloseEmptyThread ?: return null
        val ack = command.ack ?: return null
        if (ack.ok || ack.commandId != close.commandId || ack.error != CLOSE_CONFIRMATION_REQUIRED) return null
        return close.threadId to close.epoch
    }

    fun closeRow(threads: List<HarnessThreadSummary>, target: Pair<String, String>) =
        threads.find { it.threadId == target.first && it.epoch == target.second }

    fun confirmedClose(threads: List<HarnessThreadSummary>, target: Pair<String, String>?, canWrite: Boolean): String? =
        if (canWrite && target != null) closeRow(threads, target)?.threadId else null

    /**
     * Where a thread stands. A pending approval outranks a running turn, since
     * the turn is waiting on it. [unreadDoneIds] holds the threads that finished
     * a turn the user has not opened yet; [macActiveThreadIds] marks idle harness
     * threads whose underlying Mac desktop/CLI session is actively running.
     */
    fun statusOf(
        thread: HarnessThreadSummary,
        unreadDoneIds: Set<String>,
        macActiveThreadIds: Set<String> = emptySet(),
        online: Boolean = true,
        deliveryProblems: Map<String, AttentionReason> = emptyMap(),
    ): AgentInboxStatus = when {
        thread.attention(deliveryProblems[thread.threadId]) != null -> AgentInboxStatus.NeedsYou
        thread.status in busy || (thread.activeTurnId != null && thread.status !in settled) ||
            (thread.status == "idle" && thread.threadId in macActiveThreadIds) ->
            if (online) AgentInboxStatus.Working else AgentInboxStatus.Idle
        thread.threadId in unreadDoneIds -> AgentInboxStatus.DoneUnread
        else -> AgentInboxStatus.Idle
    }

    // The core clears the device grant on disconnect. Every bootstrap includes it, even for read-only devices.
    fun macActivityConfirmed(state: MobileUiState) = state.connection.status == "connected" && state.allowWrite != null

    /** Preserve bootstrap activity and metadata, but keep the latest date even for a duplicate search hit. */
    fun mergeRecents(bootstrap: List<RemoteRecentSession>, search: List<RemoteRecentSession>): List<RemoteRecentSession> {
        val rows = LinkedHashMap<String, RemoteRecentSession>()
        val bootstrapKeys = if (search.isEmpty()) emptySet() else bootstrap.mapTo(HashSet()) { it.rowKey }
        for (row in bootstrap + search) {
            val key = row.rowKey
            val first = rows.putIfAbsent(key, row) ?: continue
            // A provider search can refresh activity for a session outside the bootstrap window.
            val date = GroupingText.millis(row.updatedAt).compareTo(GroupingText.millis(first.updatedAt))
            val newer = if (row.revision > 0uL && first.revision > 0uL && row.revision != first.revision) {
                row.revision > first.revision
            } else date >= 0
            val source = if (key !in bootstrapKeys && newer) row else first
            val latest = if (date > 0) row.updatedAt else first.updatedAt
            rows[key] = if (latest == source.updatedAt) source else source.copy(updatedAt = latest)
        }
        return rows.values.toList()
    }

    /** A hidden Mac twin still contributes its date after its turn ends. Only the display rows change. */
    fun withMacTimes(
        threads: List<HarnessThreadSummary>,
        recents: List<RemoteRecentSession>,
    ): List<HarnessThreadSummary> {
        if (threads.isEmpty() || recents.isEmpty()) return threads
        val latest = HashMap<Pair<Provider, String>, String>()
        val times = ParsedTimes()
        for (row in recents) {
            val provider = row.providerKind ?: continue
            val time = row.updatedAt ?: continue
            for (id in listOf(row.resumeId, row.id)) {
                if (id.isBlank()) continue
                val key = provider to id
                val previous = latest[key]
                if (previous == null || (previous != time && times.millis(time) > times.millis(previous))) latest[key] = time
            }
        }
        return threads.map { thread ->
            val time = listOfNotNull(thread.updatedAt, latest[thread.provider to thread.threadId],
                thread.nativeResumeId?.let { latest[thread.provider to it] }).maxBy { times.millis(it) }
            if (time == thread.updatedAt) thread else thread.copy(updatedAt = time)
        }
    }

    /** Maps each open harness thread ID to its actively-running Mac session twin, if any. */
    fun macActiveThreads(
        threads: List<HarnessThreadSummary>,
        recents: List<RemoteRecentSession>,
    ): Map<String, RemoteRecentSession> {
        if (threads.isEmpty() || recents.isEmpty()) return emptyMap()
        val out = LinkedHashMap<String, RemoteRecentSession>()
        for (recent in recents) {
            if (!recent.isActive) continue
            val kind = recent.providerKind ?: continue
            val matched = threads.firstOrNull { t ->
                t.provider == kind && (
                    t.nativeResumeId == recent.resumeId ||
                        t.threadId == recent.resumeId ||
                        t.nativeResumeId == recent.id ||
                        t.threadId == recent.id
                    )
            } ?: continue
            out.putIfAbsent(matched.threadId, recent)
        }
        return out
    }

    /** Splits [threads] into the inbox sections, keeping those that match [query] and [providerFilter]. */
    fun partition(
        threads: List<HarnessThreadSummary>,
        unreadDoneIds: Set<String>,
        query: String = "",
        providerFilter: Provider? = null,
        macActiveThreadIds: Set<String> = emptySet(),
        extraMatchedThreadIds: Set<String> = emptySet(),
        searchRankByThreadId: Map<String, Int> = emptyMap(),
        online: Boolean = true,
        field: SearchFieldScope = SearchFieldScope.All,
        deliveryProblems: Map<String, AttentionReason> = emptyMap(),
    ): InboxSections {
        val needle = GroupingText.fold(query)
        val times = ParsedTimes()
        val byStatus = threads.asSequence()
            .filter { providerFilter == null || it.provider == providerFilter }
            .filter {
                needle.isEmpty() || it.threadId in extraMatchedThreadIds ||
                    field.matches(needle, it.title, it.cwd?.let { c -> folderName(projectRoot(c)) }, it.cwd, worktreeBadge(it.cwd), it.provider.label)
            }
            .sortedWith(
                if (needle.isNotEmpty() && searchRankByThreadId.isNotEmpty()) {
                    compareBy<HarnessThreadSummary> { searchRankByThreadId[it.threadId] ?: Int.MAX_VALUE }
                        .thenByDescending { times.millis(it.updatedAt) }
                } else {
                    compareByDescending { times.millis(it.updatedAt) }
                }
            )
            .groupBy { statusOf(it, unreadDoneIds, macActiveThreadIds, online, deliveryProblems) }
        return InboxSections(
            needsYou = byStatus[AgentInboxStatus.NeedsYou].orEmpty(),
            working = byStatus[AgentInboxStatus.Working].orEmpty(),
            doneUnread = byStatus[AgentInboxStatus.DoneUnread].orEmpty(),
            idleLive = byStatus[AgentInboxStatus.Idle].orEmpty(),
        )
    }

    /** The `<slug>` of a worktree under `/.nocap-worktrees/` or `/.claude/worktrees/`, or null for an ordinary folder. */
    fun worktreeBadge(cwd: String?): String? =
        cwd?.let(::findWorktree)?.groupValues?.get(1)?.let(GroupingText::nfc)?.takeIf { it.isNotBlank() }

    /** The repository a worktree was cut from; any other folder is its own root. */
    fun projectRoot(cwd: String): String {
        val path = cwd
        val cut = findWorktree(path)?.range?.first ?: return path.trimEnd('/').ifEmpty { path }
        return path.substring(0, cut).trimEnd('/').ifEmpty { "/" }
    }

    /** The last path segment, NFC-normalized. */
    fun folderName(path: String): String = GroupingText.nfc(path.trim().trimEnd('/').substringAfterLast('/'))
}

/**
 * A Mac project and every chat in it, whichever provider ran it. [name] is
 * empty for chats that belong to no folder; the screen names that group itself.
 */
internal data class ProjectGroup(
    val key: String,
    val name: String,
    val cwd: String?,
    val status: AgentInboxStatus,
    val liveThreads: List<HarnessThreadSummary>,
    val recentSessions: List<RemoteRecentSession>,
    val providers: Set<Provider>,
    val workingCount: Int = 0,
    val needsYouCount: Int = 0,
    val activeHeadline: String? = null,
    val activeProvider: Provider? = null,
    val macActiveByThreadId: Map<String, RemoteRecentSession> = emptyMap(),
)

internal object ProjectGroupRules {
    fun providerCounts(groups: List<ProjectGroup>): Map<Provider?, Int> {
        val counts = HashMap<Provider?, Int>()
        fun count(provider: Provider?) { counts[provider] = (counts[provider] ?: 0) + 1 }
        for (group in groups) {
            group.liveThreads.forEach { count(it.provider) }
            group.recentSessions.forEach { count(it.providerKind) }
        }
        return counts
    }

    private class Bucket(var name: String) {
        var cwd: String? = null
        val threads = ArrayList<HarnessThreadSummary>()
        val recents = ArrayList<RemoteRecentSession>()
        var hasWorkspace = false
    }

    private fun provider(slug: String): Provider? = when (slug.trim().lowercase()) {
        "codex" -> Provider.Codex
        "claude" -> Provider.Claude
        "antigravity", "agy" -> Provider.Antigravity
        else -> null
    }

    /**
     * Groups live threads, archived sessions and known workspaces by repository
     * root, so one project lists Codex, Claude and Antigravity
     * together. The name is the one the Mac reports for the folder, else the
     * folder's own; a worktree counts as the repository it was cut from. An
     * archived session already open as a live thread is listed once, live.
     * Search relevance takes precedence over urgency and newest activity.
     */
    fun build(
        threads: List<HarnessThreadSummary>,
        recents: List<RemoteRecentSession>,
        workspaces: List<RecentWorkspace>,
        unreadDoneIds: Set<String>,
        query: String = "",
        providerFilter: Provider? = null,
        extraMatchedThreadIds: Set<String> = emptySet(),
        extraMatchedSessionKeys: Set<String> = emptySet(),
        searchRankByThreadId: Map<String, Int> = emptyMap(),
        searchRankBySessionKey: Map<String, Int> = emptyMap(),
        online: Boolean = true,
        macOnline: Boolean = online,
        field: SearchFieldScope = SearchFieldScope.All,
        deliveryProblems: Map<String, AttentionReason> = emptyMap(),
    ): List<ProjectGroup> {
        // The Mac's own name for each folder. A workspace entry wins over a session's.
        val named = HashMap<String, String>()
        fun learn(path: String?, project: String?) {
            if (InboxRules.worktreeBadge(path) != null) return
            val name = GroupingText.nfc(project.orEmpty()).trim()
            if (!path.isNullOrBlank() && name.isNotEmpty()) named.putIfAbsent(GroupingText.nfc(InboxRules.projectRoot(path)), name)
        }
        workspaces.forEach { learn(it.path, it.project) }
        recents.forEach { learn(it.cwd, it.project) }

        val buckets = LinkedHashMap<String, Bucket>()
        fun bucket(cwd: String?, project: String?): Bucket {
            val root = cwd?.takeIf { it.isNotBlank() }?.let(InboxRules::projectRoot)
            val explicit = project.takeUnless { InboxRules.worktreeBadge(cwd) != null }
            val name = root?.let { named[GroupingText.nfc(it)] }
                ?: GroupingText.nfc(explicit.orEmpty()).trim().ifEmpty { root?.let(InboxRules::folderName).orEmpty() }
            val key = root?.let { "path:" + GroupingText.nfc(it) } ?: "name:" + name.lowercase()
            val group = buckets.getOrPut(key) { Bucket(name) }
            if (group.cwd == null) group.cwd = root
            return group
        }

        // Every live thread hides its archived twin, whether or not the thread itself passes the filters.
        val live = threads.flatMap { thread ->
            listOfNotNull(thread.nativeResumeId, thread.threadId).map { id -> thread.provider to id }
        }.toHashSet()
        // Name every bucket before filtering so a provider pill cannot remove a matching parent path.
        for (thread in InboxRules.withMacTimes(threads, recents)) {
            val group = bucket(thread.cwd, null)
            if (providerFilter == null || thread.provider == providerFilter) group.threads += thread
        }
        for (recent in recents) {
            val kind = recent.providerKind
            if (kind != null && ((kind to recent.resumeId) in live || (kind to recent.id) in live)) continue
            val group = bucket(recent.cwd, recent.project)
            if (providerFilter == null || kind == providerFilter) group.recents += recent
        }
        // A workspace with no chats yet is still a project to start one in.
        for (workspace in workspaces) {
            if (workspace.path.isBlank()) continue
            val group = bucket(workspace.path, workspace.project)
            if (providerFilter == null || provider(workspace.provider) == providerFilter) group.hasWorkspace = true
        }

        for (duplicates in buckets.values.groupBy { it.name.lowercase() }.values) {
            if (duplicates.size < 2) continue
            for (group in duplicates) {
                val parent = group.cwd?.substringBeforeLast('/', "") ?: continue
                group.name += " (" + GroupingText.nfc(parent.ifEmpty { "/" }) + ")"
            }
        }
        val macActive = if (macOnline) InboxRules.macActiveThreads(threads, recents) else emptyMap()
        val needle = GroupingText.fold(query)
        val ranked = needle.isNotEmpty() && (searchRankByThreadId.isNotEmpty() || searchRankBySessionKey.isNotEmpty())
        fun threadRank(thread: HarnessThreadSummary) =
            if (ranked) searchRankByThreadId[thread.threadId] ?: Int.MAX_VALUE else Int.MAX_VALUE
        fun sessionRank(session: RemoteRecentSession) =
            if (ranked) searchRankBySessionKey[session.rowKey] ?: Int.MAX_VALUE else Int.MAX_VALUE
        // Each list is sorted by rank, so its head is its best match.
        fun minRank(group: ProjectGroup) = minOf(
            group.liveThreads.firstOrNull()?.let(::threadRank) ?: Int.MAX_VALUE,
            group.recentSessions.firstOrNull()?.let(::sessionRank) ?: Int.MAX_VALUE,
        )
        val times = ParsedTimes()
        val newestByKey = HashMap<String, Long>()
        return buckets.entries.mapNotNull { (key, group) ->
            // A query that names the project keeps all of it; otherwise only the chats that match.
            val whole = field.matches(needle, "", group.name, group.cwd)
            val liveThreads = group.threads
                .filter {
                    whole || it.threadId in extraMatchedThreadIds || it.threadId in searchRankByThreadId || field.matches(
                        needle,
                        it.title,
                        group.name, it.cwd,
                        it.provider.label,
                        InboxRules.worktreeBadge(it.cwd),
                        macActive[it.threadId]?.liveActivity,
                    )
                }
                .sortedWith(
                    compareBy<HarnessThreadSummary> { threadRank(it) }
                        .thenBy { InboxRules.statusOf(it, unreadDoneIds, macActive.keys, online, deliveryProblems) }
                        .thenByDescending { times.millis(it.updatedAt) }
                )
            val sessions = group.recents
                .filter {
                    whole || it.rowKey in extraMatchedSessionKeys || it.rowKey in searchRankBySessionKey ||
                        field.matches(needle, it.title, group.name, it.cwd, it.providerKind?.label, it.preview, it.liveActivity)
                }
                .sortedWith(
                    compareBy<RemoteRecentSession> { sessionRank(it) }
                        .thenByDescending { macOnline && it.isActive }
                        .thenByDescending { times.millis(it.updatedAt) }
                )
            if (liveThreads.isEmpty() && sessions.isEmpty() && !(whole && group.hasWorkspace)) return@mapNotNull null
            newestByKey[key] = maxOf(
                liveThreads.maxOfOrNull { times.millis(it.updatedAt) } ?: 0L,
                sessions.maxOfOrNull { times.millis(it.updatedAt) } ?: 0L,
            )
            val liveIds = liveThreads.mapTo(HashSet()) { it.threadId }
            val groupMacActive = macActive.filterKeys { it in liveIds }
            val threadStates = liveThreads.map { it to InboxRules.statusOf(it, unreadDoneIds, macActive.keys, online, deliveryProblems) }
            val needsYouThreads = threadStates.filter { it.second == AgentInboxStatus.NeedsYou }.map { it.first }
            val workingThreads = threadStates.filter { it.second == AgentInboxStatus.Working }.map { it.first }
            val workingSessions = sessions.filter { macOnline && it.isActive }
            val bestThreadStatus = threadStates.minOfOrNull { it.second }
            val bestSessionStatus = if (workingSessions.isNotEmpty()) AgentInboxStatus.Working else null
            val rolledStatus = listOfNotNull(bestThreadStatus, bestSessionStatus).minOrNull() ?: AgentInboxStatus.Idle
            val (activeProvider, activeHeadline) = when {
                needsYouThreads.isNotEmpty() -> {
                    val t = needsYouThreads.first()
                    t.provider to t.title
                }
                workingThreads.isNotEmpty() -> {
                    val t = workingThreads.first()
                    val step = groupMacActive[t.threadId]?.liveActivity?.takeIf { it.isNotBlank() }
                    t.provider to (if (step != null) "${t.title} · $step" else t.title)
                }
                workingSessions.isNotEmpty() -> {
                    val s = workingSessions.first()
                    val step = s.liveActivity?.takeIf { it.isNotBlank() }
                    s.providerKind to (if (step != null) "${s.title} · $step" else s.title)
                }
                else -> null to null
            }
            ProjectGroup(
                key = key, name = group.name, cwd = group.cwd,
                status = rolledStatus,
                liveThreads = liveThreads, recentSessions = sessions,
                providers = (liveThreads.map { it.provider } + sessions.mapNotNull { it.providerKind }).toSet(),
                workingCount = workingThreads.size + workingSessions.size,
                needsYouCount = needsYouThreads.size,
                activeHeadline = activeHeadline,
                activeProvider = activeProvider,
                macActiveByThreadId = groupMacActive,
            )
        }.sortedWith(
            compareBy<ProjectGroup> { minRank(it) }
                .thenBy { it.status }
                .thenByDescending { newestByKey[it.key] ?: 0L }
                .thenBy { it.name.lowercase() }
        )
    }
}

internal object SearchHighlightRules {
    /**
     * Finds non-overlapping UTF-16 index ranges in NFC-composed [snippet] matching any query token.
     * Maps lowercase code units back to original codepoint boundaries so expansions like Turkish İ
     * never drift into the middle of a surrogate pair (e.g. emoji).
     */
    fun ranges(snippet: String, query: String): List<IntRange> {
        val text = GroupingText.nfc(snippet)
        val foldedQuery = GroupingText.fold(query)
        val terms = SearchQueryRules.terms(foldedQuery).distinct().take(12)
        if (text.isEmpty() || terms.isEmpty()) return emptyList()
        val lower = StringBuilder(text.length)
        val startMap = ArrayList<Int>(text.length)
        val endMap = ArrayList<Int>(text.length)
        var i = 0
        while (i < text.length) {
            val cp = Character.codePointAt(text, i)
            val cpLen = Character.charCount(cp)
            val piece = text.substring(i, i + cpLen).lowercase()
            for (k in 0 until piece.length) {
                lower.append(piece[k])
                startMap.add(i)
                endMap.add(i + cpLen - 1)
            }
            i += cpLen
        }
        val lowerStr = lower.toString()
        val raw = ArrayList<IntRange>()
        fun collect(source: String, term: String, offsets: IntArray? = null): Boolean {
            var pos = source.indexOf(term)
            if (pos < 0) return false
            while (pos >= 0) {
                val last = pos + term.length - 1
                // The direct pass already recorded matches that didn't cross a space.
                if (offsets == null || offsets[last] - offsets[pos] > last - pos) {
                    raw.add(startMap[offsets?.get(pos) ?: pos]..endMap[offsets?.get(last) ?: last])
                }
                pos = source.indexOf(term, pos + term.length)
            }
            return true
        }

        val missing = terms.filterNot { collect(lowerStr, it) }
        val joined = SearchQueryRules.compact(foldedQuery)
        // A spaced query can be a single word in the snippet. Keep direct, separated terms separate.
        if (joined != foldedQuery && joined.length >= 2) collect(lowerStr, joined)
        if (joined.length >= 2 && lowerStr.any(SearchQueryRules::isSpace)) {
            // Map each retained UTF-16 unit through the same codepoint bounds as the exact matches.
            val offsets = IntArray(lowerStr.length)
            val compact = buildString {
                lowerStr.forEachIndexed { index, char ->
                    if (!SearchQueryRules.isSpace(char)) {
                        offsets[length] = index
                        append(char)
                    }
                }
            }
            for (term in terms) if (term.length >= 2) collect(compact, term, offsets)
            if (missing.isNotEmpty() && terms.size > 1) collect(compact, joined, offsets)
        }
        if (raw.isEmpty()) return emptyList()
        raw.sortWith(compareBy<IntRange> { it.first }.thenByDescending { it.last })
        val merged = ArrayList<IntRange>(raw.size)
        for (r in raw) {
            val prev = merged.lastOrNull()
            if (prev == null || r.first > prev.last) {
                merged.add(r)
            } else if (r.last > prev.last) {
                merged[merged.lastIndex] = prev.first..r.last
            }
        }
        return merged
    }
}

internal object TabWidthRules {
    /**
     * Equal widths while every tab fits. A tab that needs more, for a count next to its label, takes it from tabs with
     * room to spare. [slack] is extra room for each tab, dropped when space is short. Only when even the bare [needs]
     * do not fit does every tab shrink.
     */
    fun widths(needs: List<Int>, available: Int, slack: Int = 0): List<Int> {
        val space = available.coerceAtLeast(0)
        val total = needs.sum()
        if (total > space) return needs.map { (it.toLong() * space / total).toInt() }
        val widths = needs.map { if (total + slack * needs.size <= space) it + slack else it }.toMutableList()
        var open = needs.indices.toList()
        var left = space
        while (open.isNotEmpty()) {
            val share = left / open.size
            val (wide, rest) = open.partition { widths[it] > share }
            if (wide.isEmpty()) {
                val extra = left % open.size
                open.forEachIndexed { i, tab -> widths[tab] = share + if (i < extra) 1 else 0 }
                break
            }
            left -= wide.sumOf { widths[it] }
            open = rest
        }
        return widths
    }
}

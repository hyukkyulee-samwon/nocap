package com.nocap.mobile

import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.LineBreak
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.ApprovalChoices
import com.nocap.mobile.ui.CreateDialogState
import com.nocap.mobile.ui.CreateNavigation
import com.nocap.mobile.ui.Day
import com.nocap.mobile.ui.DrawerRules
import com.nocap.mobile.ui.freshestMacTranscript
import com.nocap.mobile.ui.RelayDraft
import com.nocap.mobile.ui.handoffRequest
import com.nocap.mobile.ui.MacSessionWatch
import com.nocap.mobile.ui.resolveMacActivity
import com.nocap.mobile.ui.resolveMacLiveness
import com.nocap.mobile.ui.withMacHistory
import com.nocap.mobile.ui.NetworkRecovery
import com.nocap.mobile.ui.isCodexActiveWriterError
import com.nocap.mobile.ui.networkRecovery
import com.nocap.mobile.ui.ThreadLink
import com.nocap.mobile.ui.WorkspaceRules
import com.nocap.mobile.ui.recentChatPreviewColor
import com.nocap.mobile.ui.submitPlan
import com.nocap.mobile.ui.wireAnswers
import com.nocap.mobile.ui.AgentInboxStatus
import com.nocap.mobile.ui.isRunningStatus
import com.nocap.mobile.ui.ComposerRules
import com.nocap.mobile.ui.ChatCommand
import com.nocap.mobile.ui.SlashSuggestion
import com.nocap.mobile.ui.SideChatSession
import com.nocap.mobile.ui.TokenRules
import com.nocap.mobile.ui.branchMessage
import com.nocap.mobile.ui.writerBranch
import com.nocap.mobile.ui.DeviceNames
import com.nocap.mobile.ui.DiffLine
import com.nocap.mobile.ui.DiffRules
import com.nocap.mobile.ui.ErrorRules
import com.nocap.mobile.ui.IdentityMask
import com.nocap.mobile.ui.InboxRules
import com.nocap.mobile.ui.LiveDirectionRules
import com.nocap.mobile.ui.Markdown
import com.nocap.mobile.ui.MdAlign
import com.nocap.mobile.ui.MdBlock
import com.nocap.mobile.ui.MdInline
import com.nocap.mobile.ui.ProjectGroupRules
import com.nocap.mobile.ui.ProseRuns
import com.nocap.mobile.ui.RateLimitRules
import com.nocap.mobile.ui.RuntimeRules
import com.nocap.mobile.ui.RuntimeStatus
import com.nocap.mobile.ui.TapeRules
import com.nocap.mobile.ui.TapeStep
import com.nocap.mobile.ui.outputPreview
import com.nocap.mobile.ui.SessionUi
import com.nocap.mobile.ui.SettingsRules
import com.nocap.mobile.ui.TabWidthRules
import com.nocap.mobile.ui.StepRules
import com.nocap.mobile.ui.StepStyle
import com.nocap.mobile.ui.ToolCallRules
import com.nocap.mobile.ui.ToolView
import com.nocap.mobile.ui.TranscriptRules
import com.nocap.mobile.ui.UnreadRules
import com.nocap.mobile.ui.contrastRatio
import com.nocap.mobile.ui.plainText
import com.nocap.mobile.ui.providerChatSkin
import com.nocap.mobile.ui.relativeLuminance
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.spec.GCMParameterSpec
import org.junit.Assert.*
import org.junit.Test

class CoreModelsTest {
    @Test fun relayModelsMatchTheMacWireFormat() {
        val raw = """{
            "source_thread_id":"t1","source_provider":"codex","source_label":"Review",
            "source_session_id":"s1","cwd":"/workspace","git_branch":"review","git_revision":"abc123",
            "changed_files":["Main.kt"],"recommended_target":"claude","target_candidates":["claude","antigravity"],
            "reason":"Available","sections":[
                {"id":"objective","title":"Objective","kind":"text","content":"Check UI","included":true},
                {"id":"diff","title":"Diff","kind":"diff","content":"+line","included":false,"redacted_count":2}
            ],"suggested_prompt":"Continue","total_redactions":2,"preserve_remote_shared":true
        }"""
        val source = RemoteRelayPreviewReq(sourceThreadId = "t1", sourceProvider = Provider.Codex)
        assertEquals("""{"source_thread_id":"t1","source_provider":"codex"}""", WireJson.encodeToString(source))
        val preview = WireJson.decodeFromString<RemoteRelayPreview>(raw)
        assertEquals(Provider.Claude, preview.recommendedTarget)
        assertEquals(listOf("Main.kt"), preview.changedFiles)
        assertEquals(0, preview.sections.first().redactedCount)
        assertEquals(2, preview.sections.last().redactedCount)
        assertEquals(2, preview.totalRedactions)
        assertTrue(preview.preserveRemoteShared)
        assertEquals(preview, WireJson.decodeFromString<RemoteRelayPreview>(WireJson.encodeToString(preview)))

        val request = WireJson.decodeFromString<RemoteRelayExecuteReq>("""{
            "source_thread_id":"t1","source_provider":"codex","target_provider":"antigravity",
            "cwd":"/workspace","included_section_ids":["objective"],"custom_prompt":"Continue",
            "create_worktree":true,"preserve_remote_shared":false
        }""")
        assertEquals(Provider.Antigravity, request.targetProvider)
        assertTrue(request.createWorktree)
        assertEquals(false, request.preserveRemoteShared)
        assertEquals(listOf("objective"), request.includedSectionIds)
        assertEquals(request, WireJson.decodeFromString<RemoteRelayExecuteReq>(WireJson.encodeToString(request)))
        val reply = WireJson.decodeFromString<RemoteRelayExecuteReply>(
            """{"ok":true,"thread_id":"t2","target_provider":"antigravity","message":"Ready"}""")
        assertEquals(RemoteRelayExecuteReply(true, "t2", Provider.Antigravity, "Ready"), reply)
        assertEquals(reply, WireJson.decodeFromString<RemoteRelayExecuteReply>(WireJson.encodeToString(reply)))
    }

    @Test fun handoffSendsTheExactFieldEvenWhenEmptied() {
        val source = RemoteRelayPreviewReq(sourceThreadId = "t1")
        val preview = RemoteRelayPreview(
            sourceProvider = Provider.Codex, sourceLabel = "Chat", recommendedTarget = Provider.Claude,
            reason = "", suggestedPrompt = "Continue", sections = listOf(RemoteRelaySection("plan", "Plan", "plan", "[pending] Run tests", true)),
        )
        fun encoded(prompt: String) = WireJson.encodeToString(
            preview.handoffRequest(source, preview.recommendedTarget, setOf("plan"), prompt))
        // Paste a step into the prompt, then deselect the plan to avoid sending it twice.
        val step = preview.sections.single()
        val draft = RelayDraft("Do this first: ${step.content}", setOf(step.id))
        val edited = draft.withSection(step.id, false)
        val requestWithoutPlan = preview.handoffRequest(source, Provider.Claude, edited.included, edited.prompt)
        assertTrue(requestWithoutPlan.includedSectionIds.isEmpty())
        assertEquals(draft.prompt, requestWithoutPlan.customPrompt)
        assertEquals(draft, edited.withSection(step.id, true))
        assertTrue(encoded("").contains("\"custom_prompt\":\"\""))
        for (text in listOf("", "  indented  ", preview.suggestedPrompt)) {
            val request = WireJson.decodeFromString<RemoteRelayExecuteReq>(encoded(text))
            assertEquals(listOf("plan"), request.includedSectionIds)
            assertEquals(text, request.customPrompt)
        }
    }

    @Test fun relayDefaultsAreCompatibleWithMinimalReplies() {
        val preview = WireJson.decodeFromString<RemoteRelayPreview>("""{
            "source_provider":"claude","source_label":"Previous","recommended_target":"codex",
            "reason":"Available","suggested_prompt":"Resume"
        }""")
        assertNull(preview.sourceThreadId)
        assertTrue(preview.sections.isEmpty())
        assertTrue(preview.changedFiles.isEmpty())
        assertFalse(preview.preserveRemoteShared)
        val request = WireJson.decodeFromString<RemoteRelayExecuteReq>("""{"target_provider":"claude"}""")
        assertNull(request.preserveRemoteShared)
        assertFalse(request.createWorktree)
        assertTrue(request.includedSectionIds.isEmpty())
        val failure = WireJson.decodeFromString<RemoteRelayExecuteReply>("""{"ok":false,"target_provider":"codex"}""")
        assertNull(failure.threadId)
        assertFalse(failure.ok)
    }

    @Test fun shortAndLongOutputKeepTheLastErrorLine() {
        val short = (1..12).joinToString("\n")
        assertEquals(short, outputPreview(short).head)
        assertEquals(0, outputPreview(short).omitted)
        val preview = outputPreview((1..18).joinToString("\r\n") + "\r\nERROR: failed\r\n")
        assertEquals((1..5).joinToString("\n"), preview.head)
        assertEquals(7, preview.omitted)
        assertEquals((13..18).joinToString("\n") + "\nERROR: failed", preview.tail)
    }

    @Test fun disconnectedOrStaleRuntimeNeverClaimsLiveWork() {
        fun banner(status: String, age: Long) = RuntimeRules.status(
            ConnectionStatus(status), lastSyncedAt = 100L, now = 100L + age, needsApproval = false, working = true)
        assertEquals(RuntimeStatus.Working, banner("connected", 0))
        assertEquals(RuntimeStatus.Offline, banner("disconnected", 0))
        assertEquals(RuntimeStatus.Offline, banner("error", RuntimeRules.STALE_AFTER_MS))
        assertEquals(RuntimeStatus.Reconnecting, banner("reconnecting", RuntimeRules.STALE_AFTER_MS))
        assertEquals(RuntimeStatus.Stale, banner("connected", RuntimeRules.STALE_AFTER_MS))
    }

    @Test fun threadParentIsOptionalOnOlderMacs() {
        val raw = thread("child", "codex", """"approval_policy":"on-request"""")
        assertNull(WireJson.decodeFromString<HarnessThreadSummary>(raw).parentThreadId)
        val child = WireJson.decodeFromString<HarnessThreadSummary>(raw.dropLast(1) + ""","parent_thread_id":"root"}""")
        assertEquals("root", child.parentThreadId)
    }

    @Test fun tapeAndRelayOnlyUseTheCurrentTurn() {
        val items = listOf(
            ChatItem("a", "old", "system", "error", "quota exceeded", timestamp = time),
            ChatItem("b", "new", "assistant", "plan", timestamp = time),
            ChatItem("c", "new", "assistant", "tool_call", toolName = "Read", timestamp = time),
            ChatItem("d", "new", "assistant", "file_change", timestamp = time),
            ChatItem("e", "new", "assistant", "command", command = "cargo test", timestamp = time),
        )
        assertEquals(listOf(TapeStep.Plan, TapeStep.Read, TapeStep.Edit, TapeStep.Test), TapeRules.steps(items))
        assertFalse(RateLimitRules.failedTurn(items, null))
        assertTrue(RateLimitRules.failedTurn(items, "rate_limit_exceeded"))
        val limit = ChatItem("f", "new", "system", "error", "subscription_limit", title = "codex_error", timestamp = time)
        assertTrue(RateLimitRules.failedTurn(items + limit, null))
        for (error in listOf(limit.text, "${limit.title}: ${limit.text}")) {
            assertTrue(RateLimitRules.failedTurn(items, error))
            assertEquals(R.string.error_subscription_limit, ErrorRules.resId(error))
        }
        for (message in listOf("You've hit your limit", "You've hit your session limit", "You've hit your weekly limit")) {
            assertTrue(RateLimitRules.failedTurn(items, message))
            assertTrue(RateLimitRules.failedTurn(items + ChatItem("f", "new", "system", "error", message, timestamp = time), null))
        }
        assertFalse(RateLimitRules.failedTurn(items, "You've hit your weekly milestone"))
    }

    @Test fun networkChangeRestartsStoppedConnectionsAndWakesRunningOnes() {
        for (status in listOf("error", "disconnected")) {
            assertEquals(status, NetworkRecovery.Restart, networkRecovery(status, manualDisconnect = false))
        }
        for (status in listOf("connecting", "reconnecting", "connected")) {
            assertEquals(status, NetworkRecovery.Wake, networkRecovery(status, manualDisconnect = false))
        }
    }

    @Test fun automaticRecoveryKeepsRepairVisibleUntilThereIsANewRoute() {
        repeat(3) {
            assertEquals(NetworkRecovery.Ignore, networkRecovery("repair_required", manualDisconnect = false))
        }
        assertEquals(NetworkRecovery.Restart,
            networkRecovery("repair_required", manualDisconnect = false, hasUntestedAlternates = true))
        assertEquals(NetworkRecovery.Ignore,
            networkRecovery("repair_required", manualDisconnect = true, hasUntestedAlternates = true))
    }

    @Test fun networkChangeRespectsManualDisconnectAndTerminalStates() {
        for (status in listOf("auth_revoked", "update_required")) {
            assertEquals(status, NetworkRecovery.Ignore, networkRecovery(status, manualDisconnect = false))
        }
        // The native disconnected snapshot can arrive after the user has pressed Disconnect.
        for (status in listOf("connected", "reconnecting", "disconnected", "repair_required", "error")) {
            assertEquals(status, NetworkRecovery.Ignore, networkRecovery(status, manualDisconnect = true))
        }
    }

    @Test fun parsesEncodedPairingLinkExactlyOnce() {
        val invite = PairingUriParser.parse("nocap://pair?v=1&endpoint=https%3A%2F%2Fmac.ts.net%2Fa%2520b%2F&code=a%2Bb")
        assertEquals("https://mac.ts.net/a%20b", invite.endpoint)
        assertEquals("a+b", invite.code)
        val ip = PairingUriParser.parse("nocap://pair?code=test&v=1&endpoint=http://100.127.255.255:4748")
        assertEquals("http://100.127.255.255:4748", ip.endpoint)
        assertTrue(ip.alternateEndpoints.isEmpty())
    }

    @Test fun parsesAlternateUrlsOnceInPriorityOrder() {
        val prefix = "nocap://pair?v=1&endpoint=https://mac.example/&code=fixture&alt="
        val invite = PairingUriParser.parse(prefix +
            "%20,http%3A%2F%2F100.64.0.1%3A4748%2F%2Chttps://mac.example,,https://backup.example/a%2520b/,http://100.64.0.1:4748")
        assertEquals(listOf("http://100.64.0.1:4748", "https://backup.example/a%20b"), invite.alternateEndpoints)
        assertTrue(PairingUriParser.parse(prefix + ",%20,").alternateEndpoints.isEmpty())
    }

    @Test fun rejectsInvalidAlternatesAndDuplicateParametersEvenIfEncoded() {
        val prefix = "nocap://pair?v=1&endpoint=https://mac.example&code=fixture&alt="
        for (bad in listOf("http://public.example", "ftp://mac.example", "https://user@host", "https://host%3Fx=1",
                "https://host%0Ahttps://other.example", "malformed")) {
            val invite = PairingUriParser.parse(prefix + "https://valid.example,$bad")
            assertEquals(listOf("https://valid.example"), invite.alternateEndpoints)
        }
        for (key in listOf("alt", "%61lt")) {
            val failure = assertThrows(PairingFormatException::class.java) {
                PairingUriParser.parse(prefix + "&$key=https://other.example")
            }
            assertEquals(PairingProblem.DuplicateParameter, failure.problem)
        }
    }

    @Test fun tailscaleHintUsesOnlyTailnetHostsAndSharedAddressSpace() {
        for (endpoint in listOf("https://Mac.TS.NET:4748/path", "http://100.64.0.1", "https://100.127.255.255")) {
            assertTrue(endpoint, PairingUriParser.isTailscaleEndpoint(endpoint))
        }
        for (endpoint in listOf("https://mac.ts.net.example", "https://example/mac.ts.net", "https://100.63.255.255",
                "https://100.128.0.0", "http://127.0.0.1", "http://10.0.2.2", "not a URL")) {
            assertFalse(endpoint, PairingUriParser.isTailscaleEndpoint(endpoint))
        }
    }

    @Test fun rejectsAmbiguousIncompleteAndMalformedInvites() {
        val invalid = listOf(
            "not a link", "nocap://pair", "nocap://pair?v=1&code=x",
            "nocap://pair?v=1&endpoint=https://mac.ts.net", "nocap://pair?v=1&endpoint=https://m&code=",
            "nocap://pair?v=2&endpoint=https://m&code=x", "nocap://pair?v=1&endpoint=https://m&code=%QQ",
            "nocap://pair?v=1&endpoint=https://m&code=a&code=b", "nocap://else?v=1&endpoint=https://m&code=x",
            "nocap://pair/path?v=1&endpoint=https://m&code=x", "nocap://pair?v=1&endpoint=https://m&code=x#frag",
        )
        invalid.forEach { assertThrows(IllegalArgumentException::class.java) { PairingUriParser.parse(it) } }
    }

    @Test fun validatesNativeTransportBoundaries() {
        for (host in listOf("100.64.0.0", "100.127.255.255", "localhost", "127.1.2.3", "[::1]", "10.0.2.2")) {
            assertEquals("http://$host:4748", PairingUriParser.validateEndpoint("http://$host:4748"))
        }
        for (value in listOf("http://100.128.0.1", "http://100.63.255.255", "http://mac.ts.net",
            "https://user@mac.ts.net", "https://m?q=1", "ftp://m", "https://m:99999")) {
            assertThrows(IllegalArgumentException::class.java) { PairingUriParser.validateEndpoint(value) }
        }
    }

    @Test fun cipherFramesUseFreshTwelveByteIvsAndAuthenticatedCiphertext() {
        val key = KeyGenerator.getInstance("AES").apply { init(256) }.generateKey()
        val plain = "프레이밍".encodeToByteArray()
        val frame = CipherFrame.encrypt(key, plain)
        assertEquals(12 + plain.size + 16, frame.size)
        val independent = Cipher.getInstance("AES/GCM/NoPadding")
        independent.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, frame.copyOfRange(0, 12)))
        assertArrayEquals(plain, independent.doFinal(frame.copyOfRange(12, frame.size)))
        assertArrayEquals(plain, CipherFrame.decrypt(key, frame))
        assertFalse(frame.copyOf(12).contentEquals(CipherFrame.encrypt(key, plain).copyOf(12)))
        for (i in listOf(0, 12, frame.lastIndex)) {
            val changed = frame.clone()
            changed[i] = (changed[i].toInt() xor 1).toByte()
            assertThrows(AEADBadTagException::class.java) { CipherFrame.decrypt(key, changed) }
        }
        assertThrows(IllegalArgumentException::class.java) { CipherFrame.decrypt(key, ByteArray(27)) }
    }

    @Test fun hardwareEnterRespectsHangulCompositionModifiersAndRepeats() {
        assertTrue(ComposerRules.submitOnEnter(true, 0, false, false, false))
        assertFalse(ComposerRules.submitOnEnter(true, 0, false, true, false))
        assertFalse(ComposerRules.submitOnEnter(false, 0, false, false, false))
        assertFalse(ComposerRules.submitOnEnter(true, 1, false, false, false))
        assertFalse(ComposerRules.submitOnEnter(true, 0, true, false, false))
        assertFalse(ComposerRules.submitOnEnter(true, 0, false, false, true))
    }

    @Test fun tapToSendAcceptsHangulThatIsStillComposing() {
        // The last syllable of "안녕" is still in IME composition when the user reaches for Send.
        // Tap-to-send only looks at the text; there is no composing flag to hold it back.
        assertTrue(ComposerRules.canSubmit("ㅎ"))
        assertTrue(ComposerRules.canSubmit("안녕"))
        assertFalse(ComposerRules.canSubmit(""))
        assertFalse(ComposerRules.canSubmit(" \n\t"))
        // The same composing text must not be sent by a hardware Enter, which belongs to the IME.
        assertFalse(ComposerRules.submitOnEnter(true, 0, false, composing = true, softKeyboard = false))
        assertTrue(ComposerRules.submitOnEnter(true, 0, false, composing = false, softKeyboard = false))
    }

    @Test fun slashSuggestionsAppearOnlyWhileTheDraftIsOneSlashToken() {
        val commands = listOf("compact", "/init", "/review", "/compact", " ", "/")
        for (provider in Provider.entries) {
            fun suggest(draft: String, known: List<String> = commands) = ComposerRules.slashSuggestions(draft, provider, known)
            assertEquals(listOf("/compact", "/init", "/review"), suggest("/"))
            assertEquals(listOf("/compact"), suggest("/co"))
            assertEquals(listOf("/init", "/review"), suggest("/i"))
            assertEquals(listOf("/review"), suggest("/RE"))
            for (draft in listOf("", "hello", "/compact now", " /co", "a/co", "/co\n"))
                assertEquals(draft, emptyList<String>(), suggest(draft))
            // Nothing left to suggest once the command is typed in full.
            assertEquals(emptyList<String>(), suggest("/init"))
            assertEquals(emptyList<String>(), suggest("/", emptyList()))
            // Only Codex has '$' skills, whichever provider the list is read for.
            val skills = if (provider == Provider.Codex) listOf("\$lint") else emptyList()
            assertEquals(skills, suggest("\$", listOf("\$lint", "/init")).filter { it.startsWith('$') })
            assertEquals(skills + "/init", suggest("/", listOf("\$lint", "/init")))
        }
    }

    @Test fun steerRequiresProviderCapabilityAndAnActiveRunningOrApprovalTurn() {
        for (provider in Provider.entries) {
            for (status in listOf("running", "needs_approval")) {
                assertTrue("$provider / $status", ComposerRules.canSteer(provider, status, "turn", true))
                assertFalse(ComposerRules.canSteer(provider, status, null, true))
                assertFalse(ComposerRules.canSteer(provider, status, "turn", false))
            }
            for (status in listOf("stopping", "idle", "error"))
                assertFalse("$provider / $status", ComposerRules.canSteer(provider, status, "turn", true))
        }
    }

    private fun palette(
        provider: Provider, draft: String = "/", entries: List<SlashCommandInfo> = emptyList(), advertised: List<String> = emptyList(),
    ) = ComposerRules.suggestions(draft, provider, entries, advertised).map { it.command }

    @Test fun eachProviderOffersItsOwnCommandsAndNoneOfAnothers() {
        val codex = palette(Provider.Codex)
        assertEquals(listOf("/side", "/review", "/compact", "/fork", "/diff", "/new", "/clear", "/status", "/mcp",
            "/skills", "/usage", "/help"), codex)
        assertFalse("/btw" in codex)

        val claude = palette(Provider.Claude)
        assertEquals(listOf("/btw", "/compact", "/clear", "/plan", "/security-review", "/code-review", "/context", "/usage",
            "/status", "/effort", "/fast", "/diff", "/fork", "/branch", "/mcp", "/skills", "/init", "/help"), claude)
        for (absent in listOf("/side", "/review", "/rewind")) assertFalse(absent, absent in claude)

        // TUI-only local builtins from the Mac catalog stay hidden on mobile.
        val filtered = palette(Provider.Claude, entries = listOf(
            SlashCommandInfo("hooks", "Inspect hooks", source = "builtin", execution = "local"),
            SlashCommandInfo("status", "Show session status", source = "builtin", execution = "local"),
        ))
        assertFalse("/hooks" in filtered)
        assertTrue("/status" in filtered)

        // /plan dispatches locally on Claude and Antigravity, while keeping stacked Antigravity prefixes intact.
        assertEquals(ChatCommand.Plan(""), ComposerRules.dispatch("/plan", Provider.Claude))
        assertEquals(ChatCommand.Plan("refactor auth"), ComposerRules.dispatch("/plan refactor auth", Provider.Claude))
        assertEquals(ChatCommand.Plan("design"), ComposerRules.dispatch("/plan design", Provider.Antigravity))
        assertEquals(ChatCommand.Send, ComposerRules.dispatch("/plan /grill-me auth", Provider.Antigravity))
        assertEquals(ChatCommand.Send, ComposerRules.dispatch("/plan", Provider.Codex))

        val antigravity = palette(Provider.Antigravity)
        assertEquals(listOf("/btw", "/goal", "/compact", "/plan", "/browser", "/computer", "/grill-me", "/teamwork", "/learn",
            "/boost", "/diff", "/fork", "/clear", "/usage", "/skills", "/swarm", "/automation", "/help"),
            antigravity)
        for (absent in listOf("/side", "/status", "/mcp", "/plugin")) assertFalse(absent, absent in antigravity)
        assertEquals(listOf("/usage"), palette(Provider.Antigravity, "/quota"))

        for (provider in Provider.entries) {
            val own = ComposerRules.localCommands(provider)
            // The side command leads, with the hint for what follows it.
            assertEquals(ComposerRules.sideCommand(provider), own.first().command)
            assertEquals("[question]", own.first().argumentHint)
            assertEquals(own.size, own.distinctBy { it.command }.size)
            // Each is described in this app's own words until the Mac says otherwise.
            assertTrue(own.all { it.descriptionRes != null && it.description == null })
        }
        assertEquals("/side", ComposerRules.sideCommand(Provider.Codex))
        assertEquals("/btw", ComposerRules.sideCommand(Provider.Claude))
        assertEquals("/btw", ComposerRules.sideCommand(Provider.Antigravity))

        // Claude's aliases find the command they stand for.
        val claudeOwn = ComposerRules.localCommands(Provider.Claude).associateBy { it.command }
        assertEquals(listOf("reset", "new"), claudeOwn.getValue("/clear").aliases)
        assertEquals(listOf("cost", "stats"), claudeOwn.getValue("/usage").aliases)
        assertEquals(listOf("/clear"), palette(Provider.Claude, "/new"))
        assertEquals(listOf("/usage"), palette(Provider.Claude, "/cos"))
        assertEquals(listOf("/new"), palette(Provider.Codex, "/new"))
        assertTrue(palette(Provider.Antigravity, "/new").isEmpty())
    }

    @Test fun planWithAPromptUsesOneCommandAndBarePlanOnlyEditsSettings() {
        val claude = ProviderSettings.Claude(model = "fixture", permissionMode = "default")
        val agy = ProviderSettings.Antigravity(model = "fixture", mode = "auto")
        for ((current, planned) in listOf(claude to claude.copy(permissionMode = "plan"), agy to agy.copy(mode = "plan"))) {
            val edits = mutableListOf<ProviderSettings>()
            val turns = mutableListOf<Pair<String, ProviderSettings>>()
            fun send(prompt: String, settings: ProviderSettings) = turns.add(prompt to settings)

            assertTrue(ChatCommand.Plan("check this").submitPlan(current, edits::add, ::send))
            assertEquals(listOf("check this" to planned), turns)
            assertTrue(edits.isEmpty())

            assertTrue(ChatCommand.Plan(" ").submitPlan(current, edits::add, ::send))
            assertEquals(listOf(planned), edits)
            assertEquals(1, turns.size)
            assertFalse(ChatCommand.Plan("retry").submitPlan(current, edits::add) { _, _ -> false })
            assertEquals(1, edits.size)
        }
    }

    @Test fun aStaleCatalogueCannotBleedAnotherProvidersCommands() {
        // The Mac lists these as built-ins for every provider, whether or not the provider has them.
        val names = listOf("btw", "side", "review", "status", "compact", "mcp", "plugin")
        val absent = mapOf(Provider.Codex to listOf("/btw"), Provider.Claude to listOf("/side", "/review"),
            Provider.Antigravity to listOf("/side", "/status", "/mcp", "/plugin"))
        for (provider in Provider.entries) {
            val palettes = listOf(palette(provider, entries = names.map { SlashCommandInfo(it) }), palette(provider, advertised = names),
                palette(provider, advertised = names.map { "/" + it.uppercase() }))
            for (commands in palettes) {
                for (command in absent.getValue(provider)) assertFalse("$provider $command", commands.any { it.equals(command, true) })
                assertEquals(1, commands.count { it == ComposerRules.sideCommand(provider) })
                assertEquals(1, commands.count { it == "/compact" })
                assertEquals(commands.size, commands.distinctBy { it.lowercase() }.size)
            }
        }
        // A project command or skill is the user's own, whatever it is called.
        val team = palette(Provider.Claude, entries = listOf(SlashCommandInfo("review", "Team checklist", source = "project")))
        assertEquals("/review", team.last())
        // Except the other provider's side command, which the app would only answer with a hint.
        assertFalse("/side" in palette(Provider.Claude, entries = listOf(SlashCommandInfo("side", source = "skill"))))
        assertFalse("/btw" in palette(Provider.Codex, entries = listOf(SlashCommandInfo("btw", source = "project"))))
    }

    @Test fun paletteHidesArgumentsOnlyForCommandsThePhoneRunsWithoutThem() {
        val entries = listOf("diff", "fork", "branch", "clear", "new", "reset", "side", "btw", "plan")
            .map { SlashCommandInfo(it, argumentHint = "[prompt]") }
        for (provider in Provider.entries) {
            val byCommand = ComposerRules.catalog(provider, entries, emptyList()).associateBy { it.command }
            for (name in listOf("/diff", "/fork", "/clear", "/new")) assertNull(byCommand.getValue(name).argumentHint)
            for (name in listOf("/branch", "/reset")) {
                assertEquals(if (provider == Provider.Claude) null else "[prompt]", byCommand.getValue(name).argumentHint)
            }
            assertEquals("[prompt]", byCommand.getValue(ComposerRules.sideCommand(provider)).argumentHint)
            assertEquals("[prompt]", byCommand.getValue("/plan").argumentHint)
            assertEquals(ChatCommand.Send, ComposerRules.dispatch("/fork example", provider))
        }
    }

    @Test fun catalogueEntriesKeepTheirTriggerDescriptionArgumentHintAndAliases() {
        val wire = WireJson.decodeFromString<SlashCommandInfo>(
            """{"name":"inspect-skill","description":"Inspect the fixture","source":"skill","trigger":"$","argument_hint":"[path]","aliases":["look"]}""")
        assertEquals(SlashCommandInfo("inspect-skill", "Inspect the fixture", "skill", "$", "[path]", listOf("look")), wire)
        assertEquals("/", WireJson.decodeFromString<SlashCommandInfo>("""{"name":"fork","source":"builtin"}""").trigger)
        val entries = listOf(
            SlashCommandInfo("side", "Fork a quick aside", argumentHint = "[prompt]", aliases = listOf("aside")),
            wire,
            SlashCommandInfo("lint", source = "project"),
            SlashCommandInfo("compact"),
            SlashCommandInfo("/deploy", "  "),
            // None of these can be typed into the palette.
            SlashCommandInfo("mention", trigger = "@"), SlashCommandInfo("two words"), SlashCommandInfo(""),
        )
        val advertised = listOf("lint", "\$inspect-skill", "\$legacy-skill", "extra", "", "/", "$")
        val own = ComposerRules.localCommands(Provider.Codex)
        val codex = ComposerRules.suggestions("/", Provider.Codex, entries, advertised)
        // Codex's own commands keep their order; the rest follow as the Mac listed them, entries before bare names.
        assertEquals(own.map { it.command } + listOf("\$inspect-skill", "/lint", "/deploy", "\$legacy-skill", "/extra"),
            codex.map { it.command })
        val byCommand = codex.associateBy { it.command }

        val side = byCommand.getValue("/side")
        assertEquals("Fork a quick aside", side.description)
        assertEquals("[prompt]", side.argumentHint)
        assertEquals(listOf("aside"), side.aliases)
        assertEquals(own.first().descriptionRes, side.descriptionRes)
        assertEquals(listOf("/side"), palette(Provider.Codex, "/asi", entries))

        // An entry that says nothing about a known command leaves this app's wording in place.
        assertEquals(own.first { it.command == "/compact" }, byCommand.getValue("/compact"))

        val skill = byCommand.getValue("\$inspect-skill")
        assertEquals(SlashSuggestion("\$inspect-skill", "Inspect the fixture", argumentHint = "[path]", aliases = listOf("look")), skill)
        assertEquals(SlashSuggestion("/deploy"), byCommand.getValue("/deploy"))
        assertEquals(SlashSuggestion("\$legacy-skill"), byCommand.getValue("\$legacy-skill"))

        // '$' lists skills first and completes by name or alias; '/' completes slash commands only.
        assertEquals(listOf("\$inspect-skill", "\$legacy-skill"), palette(Provider.Codex, "\$", entries, advertised).take(2))
        assertEquals(listOf("\$inspect-skill"), palette(Provider.Codex, "\$loo", entries, advertised))
        assertEquals(listOf("\$inspect-skill"), palette(Provider.Codex, "\$ins", entries, advertised))
        assertEquals(listOf("/review"), palette(Provider.Codex, "/rev", entries, advertised))
        assertEquals(listOf("/deploy"), palette(Provider.Codex, "/DEP", entries, advertised))

        for (provider in listOf(Provider.Claude, Provider.Antigravity)) {
            val all = palette(provider, entries = entries, advertised = advertised)
            assertTrue(all.none { it.startsWith('$') })
            assertFalse("/side" in all)
            assertTrue(all.containsAll(listOf("/lint", "/deploy", "/extra")))
            assertTrue(palette(provider, "\$ins", entries, advertised).isEmpty())
        }
        for (provider in Provider.entries) for (draft in listOf("", " /", "a/b", "/btw 질문", "/di\n", "@file")) {
            assertTrue(draft, palette(provider, draft, entries, advertised).isEmpty())
        }
    }

    @Test fun sideCommandsOpenTheSideChatOnTheirOwnProviderAndGetAHintOnAnother() {
        assertEquals(ChatCommand.SideChat("hi"), ComposerRules.dispatch("/side hi", Provider.Codex))
        assertEquals(ChatCommand.SideChat("hi"), ComposerRules.dispatch("/btw hi", Provider.Claude))
        assertEquals(ChatCommand.SideChat("hi"), ComposerRules.dispatch("/btw hi", Provider.Antigravity))

        val useSide = ChatCommand.Hint(R.string.wrong_side_cmd_codex)
        val useBtw = ChatCommand.Hint(R.string.wrong_side_cmd_btw)
        assertNotEquals(useSide, useBtw)
        for (draft in listOf("/btw hi", " /btw hi", "/btw", "/BTW\t질문", "/btw\n")) {
            assertEquals(draft, useSide, ComposerRules.dispatch(draft, Provider.Codex))
        }
        for (provider in listOf(Provider.Claude, Provider.Antigravity)) for (draft in listOf("/side hi", "/side", "/SIDE\t질문", "/side\n")) {
            assertEquals(draft, useBtw, ComposerRules.dispatch(draft, provider))
        }

        for (provider in Provider.entries) {
            val side = ComposerRules.sideCommand(provider)
            assertEquals(ChatCommand.SideChat("hi"), ComposerRules.dispatch(" \t$side hi", provider))
            assertEquals(ChatCommand.SideChat(""), ComposerRules.dispatch("$side ", provider))
            assertEquals(ChatCommand.SideChat("첫 줄\n둘째 줄"), ComposerRules.dispatch(side.uppercase() + "\t첫 줄\n둘째 줄 ", provider))
            // Neither side command is ever sent to a provider as a prompt.
            for (draft in listOf("/side", "/btw", "/side why?", "/btw why?")) {
                assertNotEquals(draft, ChatCommand.Send, ComposerRules.dispatch(draft, provider))
            }
            // Only the whole command counts, and only at the start of the draft.
            for (draft in listOf("/btween", "/sidebar", "\$btw", "\$side", "say /side", "say /btw literal", "side", "btw hi")) {
                assertEquals(draft, ChatCommand.Send, ComposerRules.dispatch(draft, provider))
            }
        }
    }

    @Test fun localCommandsRunInTheAppOnlyOnProvidersThatHaveThem() {
        for (provider in Provider.entries) {
            assertEquals(ChatCommand.Diff, ComposerRules.dispatch(" /Diff\n", provider))
            assertEquals(ChatCommand.Fork, ComposerRules.dispatch("/fork", provider))
            assertEquals(ChatCommand.Clear, ComposerRules.dispatch("/clear ", provider))
            // With arguments, or by any other name, a command is the provider's to run.
            for (draft in listOf("/review staged", "/compact", "/forked", "/clear context", "/diff HEAD", "/new idea",
                "/branch main", "say /diff", "/unknown --flag")) {
                assertEquals(draft, ChatCommand.Send, ComposerRules.dispatch(draft, provider))
            }
        }
        // /branch is Claude's other way to fork.
        assertEquals(ChatCommand.Fork, ComposerRules.dispatch("/branch", Provider.Claude))
        assertEquals(ChatCommand.Send, ComposerRules.dispatch("/branch", Provider.Codex))
        assertEquals(ChatCommand.Send, ComposerRules.dispatch("/branch", Provider.Antigravity))
        // /new starts over on every provider. /reset is Claude's alone.
        assertEquals(ChatCommand.Clear, ComposerRules.dispatch("/new", Provider.Codex))
        assertEquals(ChatCommand.Clear, ComposerRules.dispatch("/NEW ", Provider.Claude))
        assertEquals(ChatCommand.Clear, ComposerRules.dispatch("/new", Provider.Antigravity))
        assertEquals(ChatCommand.Clear, ComposerRules.dispatch("/reset", Provider.Claude))
        assertEquals(ChatCommand.Send, ComposerRules.dispatch("/reset", Provider.Codex))
        assertEquals(ChatCommand.Send, ComposerRules.dispatch("/reset", Provider.Antigravity))

        assertEquals("/compact", ComposerRules.promptForSend("/compact "))
        assertEquals("\$inspect", ComposerRules.promptForSend("\$inspect "))
        for (draft in listOf("prose  ", "/review first\nsecond  ", " /literal ")) {
            assertEquals(draft, ComposerRules.promptForSend(draft))
        }
    }

    @Test fun contextShareIsAWholePercentOfTheWindowTheProviderReports() {
        assertEquals(12, TokenRules.contextPercent(15_400uL, 128_000uL))
        assertEquals(0, TokenRules.contextPercent(1uL, 1_000_000uL))
        assertEquals(100, TokenRules.contextPercent(200_000uL, 200_000uL))
        // A thread's running total can pass the window; the share cannot.
        assertEquals(100, TokenRules.contextPercent(900_000uL, 200_000uL))
        assertNull(TokenRules.contextPercent(15_400uL, null))
        assertNull(TokenRules.contextPercent(15_400uL, 0uL))
    }

    @Test fun pairingCandidatesAreValidUniqueAndPrimaryFirst() {
        val record = PairingRecord(" https://mac.example/ ", "fixture", "synthetic", endpoints = listOf(
            "http://100.64.0.2:4748/", "https://mac.example", "  ", "http://public.example", "bad",
            "https://host\nhttps://other.example", "http://100.64.0.2:4748", " https://backup.example/ ",
        ))
        assertEquals(listOf("https://mac.example", "http://100.64.0.2:4748", "https://backup.example"), record.allEndpoints())
        assertFalse(record.toString().contains("fixture"))
    }

    @Test fun tailnetBootstrapPromotesLiveEndpointAndPersistsNewRoutesWithoutChangingPairing() {
        val tailnet = "http://100.64.0.2:4748"
        val tunnel = "https://new.trycloudflare.com"
        val original = PairingRecord("https://mac.example", "fixture", "synthetic", allowWrite = true,
            endpoints = listOf(tailnet, "https://backup.example"))
        val state = WireJson.decodeFromString<MobileUiState>(
            """{"endpoint":"$tailnet","advertised_endpoints":["$tunnel/","http://public.example","$tailnet","$tunnel"]}""")
        val merged = original.withEndpoints(state.endpoint, state.advertisedEndpoints)
        assertEquals(tailnet, merged.endpoint)
        assertEquals(listOf(tunnel, original.endpoint, "https://backup.example"), merged.endpoints)
        assertEquals(merged, merged.withEndpoints(state.endpoint, state.advertisedEndpoints))
        assertEquals(merged, merged.withEndpoints(null, emptyList()))
        assertEquals(merged, merged.withEndpoints("invalid", listOf("http://public.example")))
        assertEquals(original.endpoint, merged.pairedEndpoint)
        assertTrue(merged.allowWrite)
        assertTrue(original.samePairing(merged))
        assertFalse(original.samePairing(merged.copy(bearerToken = "replacement")))
        assertEquals(merged, WireJson.decodeFromString<PairingRecord>(WireJson.encodeToString(merged)))
        assertEquals(tunnel, merged.withEndpoints(tunnel, emptyList()).endpoint)
        assertTrue(WireJson.decodeFromString<MobileUiState>("{}").advertisedEndpoints.isEmpty())
    }

    @Test fun rotatedQuickTunnelsDoNotAccumulateOrRemoveStableFallbacks() {
        val old = "https://old.trycloudflare.com"
        val current = "https://current.trycloudflare.com"
        val tailnet = "http://100.100.1.2:4748"
        val stable = "https://mac.example"
        val initial = PairingRecord(old, "fixture", "synthetic", endpoints = listOf(tailnet, stable))
        val active = initial.withEndpoints(tailnet, emptyList())
        assertEquals(listOf(tailnet, old, stable), active.allEndpoints())
        val rotated = active.withEndpoints(null, listOf(current, tailnet))
        assertEquals(listOf(tailnet, current, stable), rotated.allEndpoints())
        assertEquals(old, rotated.pairedEndpoint)
        assertEquals(rotated, rotated.withEndpoints(tailnet, listOf(current)))
    }

    @Test fun pairingRecordPreservesIndependentGrantsAndReadsLegacyRecordsAsReadOnly() {
        val legacy = WireJson.decodeFromString<PairingRecord>(
            """{"endpoint":"https://mac.example","deviceId":"test","bearerToken":"fixture"}""")
        assertTrue(legacy.endpoints.isEmpty())
        assertEquals(listOf(legacy.endpoint), legacy.allEndpoints())
        assertEquals(legacy.endpoint, legacy.pairedEndpoint)
        assertFalse(legacy.allowWrite)
        assertFalse(legacy.allowApprovals)
        for (write in listOf(false, true)) for (approvals in listOf(false, true)) {
            val saved = PairingRecord(legacy.endpoint, legacy.bearerToken, legacy.deviceId, write, approvals)
            val restored = WireJson.decodeFromString<PairingRecord>(WireJson.encodeToString(saved))
            assertEquals(write, restored.allowWrite)
            assertEquals(approvals, restored.allowApprovals)
        }
    }

    @Test fun pairingFailuresCarryAReasonForLocalizedMessages() {
        fun problem(block: () -> Unit) = (assertThrows(PairingFormatException::class.java) { block() }).problem
        assertEquals(PairingProblem.NotPairingLink, problem { PairingUriParser.parse("https://example.com/?v=1") })
        assertEquals(PairingProblem.UnsupportedVersion, problem { PairingUriParser.parse("nocap://pair?v=2&endpoint=https://m&code=x") })
        assertEquals(PairingProblem.MissingCode, problem { PairingUriParser.parse("nocap://pair?v=1&endpoint=https://m&code=") })
        assertEquals(PairingProblem.MalformedLink, problem { PairingUriParser.parse("nocap://pair?v=1&endpoint=https://m&code=%QQ") })
        assertEquals(PairingProblem.InsecureEndpoint, problem { PairingUriParser.validateEndpoint("http://mac.ts.net") })
        assertEquals(PairingProblem.EndpointScheme, problem { PairingUriParser.validateEndpoint("ftp://m") })
    }

    private val time = "2026-12-05T00:00:00Z"
    private fun thread(id: String, provider: String, extra: String, status: String = "idle") = """
        {"thread_id":"$id","provider":"$provider","title":"작업","status":"$status","settings":{"provider":"$provider",$extra},
         "epoch":"a","last_seq":9,"updated_at":"$time","remote_shared":true}
    """.trimIndent()

    @Test fun readsFullNativeSnapshotWithProviderSettingsAndActionableApproval() {
        val codex = thread("t", "codex", """"service_tier":"priority","sandbox_mode":"workspace-write"""", "needs_approval")
        val claude = thread("c", "claude", """"permission_mode":"acceptEdits","allowed_tools":["Read"]""")
        val agy = thread("g", "antigravity", """"mode":"fast","model":"m"""")
        val json = """
            {"version":12,"connection":{"status":"connected"},"endpoint":"https://mac.ts.net","epoch":"a",
             "threads":[$codex,$claude,$agy],"selected_thread_id":"t","pending_approvals_total":1,"last_error":null,
             "capabilities":[{"provider":"codex","available":true,"surface":"codex_app_server","supports_streaming":true,
               "supports_steer":true,"supports_interrupt":true,"supports_approvals":true,"supports_live_settings":true,
               "models":[{"id":"model","display_name":"Model","supported_efforts":["high"],"service_tiers":[{"id":"priority","name":"Fast"}]}],
               "observed_at":"$time"}],
             "cook_order":[{"rank":1,"account_id":"local","provider":"claude","label":"Work","tier_label":"Pro","urgency":"high",
               "session_remaining":51.5,"weekly_remaining":70.0,"headline":"Ready","is_active_local":true}],
             "active_snapshot":{"thread":$codex,"items":[{"id":"msg","kind":"message","role":"assistant","text":"안녕하세요 🚀","timestamp":"$time"}],
               "pending_approvals":[{"approval_id":"r","thread_id":"t","turn_id":"turn","provider":"codex","kind":"user_input",
                 "title":"확인","cwd":"/work","command":"pwd","diff":"+hello","tool_input":{"path":"a"},"revision":18446744073709551615,
                 "questions":[{"id":"q","header":"대상","question":"어디에?","is_secret":true,"options":[{"label":"작업 공간"}]},
                   {"id":"m","header":"도구","question":"무엇을?","multi_select":true,"options":[{"label":"A"},{"label":"B"}]}],
                 "options":[{"id":"accept","label":"Allow","style":"primary"}],"created_at":"$time"}],
               "latest_diff":"+hello","latest_plan":[{"step":"검토","status":"inProgress"}],
               "token_usage":{"input_tokens":3,"output_tokens":5,"total_tokens":8},
               "rate_limit":{"status":"allowed","window_label":"5h","utilization":0.4},"epoch":"a","seq":9},
             "last_command_ack":{"command_id":"cmd","ok":true,"error":null,"thread_id":"t","turn_id":null},
             "recent_sessions":[
               {"id":"s1","provider":"claude","title":"리팩터링","cwd":"/work/app","model":"opus","updated_at":"$time","resume_id":"r-1"},
               {"id":"s2","provider":"agy","title":"Untitled","resume_id":"r-2"},
               {"id":"s3","provider":"future","title":"?","resume_id":"r-3","unknown_field":1}],
             "future_extension":{"enabled":true}}
        """
        val state = WireJson.decodeFromString<MobileUiState>(json)
        assertEquals("connected", state.connection.status)
        assertEquals(1uL, state.pendingApprovalsTotal)
        assertEquals("priority", (state.threads[0].settings as ProviderSettings.Codex).serviceTier)
        assertEquals(listOf("Read"), (state.threads[1].settings as ProviderSettings.Claude).allowedTools)
        assertEquals("fast", (state.threads[2].settings as ProviderSettings.Antigravity).mode)
        assertEquals("priority", state.capabilities.single().models.single().serviceTiers.single().id)
        assertEquals(51.5, state.cookOrder.single().sessionRemaining!!, 0.0)
        val snapshot = state.activeSnapshot!!
        assertFalse(snapshot.accountSwitched)
        val switched = json.replace("\"active_snapshot\":{", "\"active_snapshot\":{\"account_switched\":true,")
        assertTrue(WireJson.decodeFromString<MobileUiState>(switched).activeSnapshot!!.accountSwitched)
        assertEquals("안녕하세요 🚀", snapshot.items.single().text)
        assertEquals(ULong.MAX_VALUE, snapshot.pendingApprovals.single().revision)
        val (single, multi) = snapshot.pendingApprovals.single().questions
        assertEquals("작업 공간", single.options.single().label)
        assertFalse(single.multiSelect)
        assertTrue(multi.multiSelect)
        val (claudeSession, agySession, unknownSession) = state.recentSessions
        assertEquals("r-1", claudeSession.resumeId)
        assertEquals("/work/app", claudeSession.cwd)
        assertEquals(Provider.Claude, claudeSession.providerKind)
        assertEquals(Provider.Antigravity, agySession.providerKind)
        assertNull(agySession.cwd)
        assertNull(unknownSession.providerKind)
        assertEquals("+hello", snapshot.latestDiff)
        assertEquals(8uL, snapshot.tokenUsage!!.totalTokens)
        assertEquals("allowed", snapshot.rateLimit!!.status)
        assertEquals("cmd", state.lastCommandAck!!.commandId)
    }

    @Test fun statesFromAnOlderMacHaveNoRecentSessions() {
        val state = WireJson.decodeFromString<MobileUiState>("""{"connection":{"status":"connected"}}""")
        assertTrue(state.recentSessions.isEmpty())
    }

    @Test fun liveDevicePermissionsOverridePairingGrantsIndependently() {
        val paired = SessionUi(paired = true, allowWrite = false, allowApprovals = true)
        val live = WireJson.decodeFromString<MobileUiState>("""{"allow_write":true,"allow_approvals":false}""")
        assertEquals(true, live.allowWrite)
        assertEquals(false, live.allowApprovals)
        assertTrue(paired.effectiveAllowWrite(live))
        assertFalse(paired.effectiveAllowApprovals(live))

        val granted = paired.copy(allowWrite = true, allowApprovals = false)
        val partial = WireJson.decodeFromString<MobileUiState>("""{"allow_write":false}""")
        assertEquals(false, partial.allowWrite)
        assertNull(partial.allowApprovals)
        assertFalse(granted.effectiveAllowWrite(partial))
        assertTrue(paired.effectiveAllowApprovals(partial))

        val approvalOnlyUpdate = WireJson.decodeFromString<MobileUiState>("""{"allow_approvals":true}""")
        assertNull(approvalOnlyUpdate.allowWrite)
        assertEquals(true, approvalOnlyUpdate.allowApprovals)
        assertTrue(granted.effectiveAllowWrite(approvalOnlyUpdate))
        assertTrue(granted.effectiveAllowApprovals(approvalOnlyUpdate))
    }

    @Test fun missingOrNullLivePermissionsUsePairingGrants() {
        val paired = SessionUi(paired = true, allowWrite = false, allowApprovals = true)
        for (json in listOf("{}", """{"allow_write":null,"allow_approvals":null}""")) {
            val state = WireJson.decodeFromString<MobileUiState>(json)
            assertNull(state.allowWrite)
            assertNull(state.allowApprovals)
            assertFalse(paired.effectiveAllowWrite(state))
            assertTrue(paired.effectiveAllowApprovals(state))
        }
    }

    @Test fun readsEveryTaggedConnectionStatus() {
        for (status in listOf("disconnected", "connecting", "connected", "auth_revoked", "error", "reconnecting", "update_required")) {
            val extras = when (status) {
                "error" -> ""","message":"TLS failed""""
                "update_required" -> ""","message":"protocol 3""""
                "reconnecting" -> ""","attempt":3,"retry_in_ms":8000"""
                else -> ""
            }
            val state = WireJson.decodeFromString<MobileUiState>("""{"connection":{"status":"$status"$extras}}""")
            assertEquals(status, state.connection.status)
            if (status == "reconnecting") {
                assertEquals(3u, state.connection.attempt)
                assertEquals(8000uL, state.connection.retryInMs)
            }
            if (status == "error") assertEquals("TLS failed", state.connection.message)
            if (status == "update_required") assertEquals("protocol 3", state.connection.message)
        }
    }

    private fun assertWire(expected: String, message: WsClientMsg) {
        val json = WireJson.parseToJsonElement(message.toWireJson())
        assertEquals(WireJson.parseToJsonElement(expected), json)
        assertEquals(message, WireJson.decodeFromString<WsClientMsg>(json.toString()))
    }

    @Test fun commandsMatchRustSerdeIncludingNestedDiscriminatorsAndOmissions() {
        assertWire("""{"op":"create_thread","command_id":"1","provider":"claude","cwd":"/work","initial_prompt":"시작",
           "settings":{"provider":"claude","effort":"max","permission_mode":"plan","allowed_tools":["Read"]}}""",
            WsClientMsg.CreateThread("1", Provider.Claude, "/work", settings = ProviderSettings.Claude(
                effort = "max", permissionMode = "plan", allowedTools = listOf("Read")), initialPrompt = "시작"))
        assertWire("""{"op":"create_thread","command_id":"2","provider":"codex"}""", WsClientMsg.CreateThread("2", Provider.Codex))
        // Resuming a recent Mac session sends only its provider, folder and resume id.
        assertWire("""{"op":"create_thread","command_id":"2r","provider":"claude","cwd":"/work/app","resume_id":"r-1"}""",
            WsClientMsg.CreateThread("2r", Provider.Claude, "/work/app", resumeId = "r-1"))
        assertWire("""{"op":"send_turn","command_id":"3","thread_id":"t","prompt":"안녕",
            "settings":{"provider":"antigravity","effort":"xhigh","mode":"accept-edits"}}""",
            WsClientMsg.SendTurn("3", "t", "안녕", ProviderSettings.Antigravity(effort = "xhigh", mode = "accept-edits")))
        assertWire("""{"op":"steer_turn","command_id":"4","thread_id":"t","expected_turn_id":"old","prompt":"변경"}""",
            WsClientMsg.SteerTurn("4", "t", "old", "변경"))
        assertWire("""{"op":"interrupt_turn","command_id":"5","thread_id":"t","turn_id":"old"}""", WsClientMsg.InterruptTurn("5", "t", "old"))
        assertWire("""{"op":"interrupt_turn","command_id":"6","thread_id":"t"}""", WsClientMsg.InterruptTurn("6", "t"))
        assertWire("""{"op":"update_settings","command_id":"7","thread_id":"t","settings":{"provider":"codex",
            "model":"m","effort":"ultra","service_tier":"ultrafast","approval_policy":"on-request","sandbox_mode":"read-only"}}""",
            WsClientMsg.UpdateSettings("7", "t", ProviderSettings.Codex("m", "ultra", "ultrafast", "on-request", "read-only")))
        assertWire("""{"op":"resolve_approval","command_id":"8","approval_id":"a","resolution":{"decision":"accept_session",
            "revision":12,"answers":{"q":["작업 공간"]}}}""",
            WsClientMsg.ResolveApproval("8", "a", ApprovalResolution("accept_session", mapOf("q" to listOf("작업 공간")), revision = 12uL)))
        assertWire("""{"op":"resolve_approval","command_id":"9","approval_id":"a","resolution":{"decision":"cancel","revision":0}}""",
            WsClientMsg.ResolveApproval("9", "a", ApprovalResolution("cancel", revision = 0uL)))
    }

    // ---- Markdown ----------------------------------------------------------

    private fun text(value: String) = MdInline.Text(value)
    private fun paragraph(vararg nodes: MdInline) = MdBlock.Paragraph(nodes.toList())

    @Test fun markdownParsesHeadingsAndInlineEmphasis() {
        val blocks = Markdown.parse("# Title\n## Sub *part*\n### Deep ###\n#notheading\n\nPlain **bold** *it* ~~gone~~ `code` end")
        assertEquals(MdBlock.Heading(1, listOf(text("Title"))), blocks[0])
        assertEquals(MdBlock.Heading(2, listOf(text("Sub "), MdInline.Italic(listOf(text("part"))))), blocks[1])
        assertEquals(MdBlock.Heading(3, listOf(text("Deep"))), blocks[2])
        assertEquals(paragraph(text("#notheading")), blocks[3])
        assertEquals(paragraph(text("Plain "), MdInline.Bold(listOf(text("bold"))), text(" "), MdInline.Italic(listOf(text("it"))),
            text(" "), MdInline.Strike(listOf(text("gone"))), text(" "), MdInline.Code("code"), text(" end")), blocks[4])
        assertEquals(5, blocks.size)
    }

    @Test fun markdownNestsEmphasisAndLeavesUnmatchedDelimitersAsText() {
        assertEquals(listOf(MdInline.Bold(listOf(MdInline.Italic(listOf(text("both")))))), Markdown.inline("***both***"))
        assertEquals(listOf(MdInline.Bold(listOf(text("a "), MdInline.Italic(listOf(text("b"))), text(" c")))), Markdown.inline("**a *b* c**"))
        assertEquals(listOf(MdInline.Bold(listOf(text("init"))), text(".py")), Markdown.inline("__init__.py"))
        // Not emphasis: arithmetic, snake_case, an unclosed marker (still streaming), escapes, and code contents.
        for (literal in listOf("2 * 3 * 4", "snake_case_name", "**unclosed", "a ~~ b", "~~open"))
            assertEquals(literal, listOf(text(literal)), Markdown.inline(literal))
        assertEquals(listOf(text("*literal* [x]")), Markdown.inline("\\*literal\\* \\[x]"))
        assertEquals(listOf(MdInline.Code("**not bold** _x_")), Markdown.inline("`**not bold** _x_`"))
        assertEquals(listOf(MdInline.Code("a ` b")), Markdown.inline("`` a ` b ``"))
        assertEquals(listOf(text("한국어 "), MdInline.Bold(listOf(text("굵게"))), text("와 "), MdInline.Code("코드")),
            Markdown.inline("한국어 **굵게**와 `코드`"))
        assertEquals("a < b & c\nd", Markdown.inline("a &lt; b &amp; c<br>d").plainText())
    }

    @Test fun markdownKeepsKoreanParticlesOutsideQuotedBoldLabels() {
        val label = "\"연결됨\" → \"백그라운드 절전 해제\""
        val expected = listOf(text("nocap에서 "), MdInline.Bold(listOf(text(label))), text("를 눌러 주세요."))
        for (stars in listOf("**", "\\*\\*")) {
            assertEquals(expected, Markdown.inline("nocap에서 $stars$label${stars}를 눌러 주세요."))
        }
        assertEquals(listOf(text("**literal**")), Markdown.inline("\\*\\*literal\\*\\*"))
        assertEquals(listOf(text("**“진행 중”")), Markdown.inline("\\*\\*“진행 중”"))
        assertEquals(listOf(MdInline.Code("**“설정”**을")), Markdown.inline("`**“설정”**을`"))
    }

    @Test fun markdownParsesLinksAndBareUrls() {
        assertEquals(listOf(text("See "), MdInline.Link(listOf(MdInline.Bold(listOf(text("docs")))), "https://example.com/a_(b)"), text(".")),
            Markdown.inline("See [**docs**](https://example.com/a_(b) \"title\")."))
        assertEquals(listOf(text("Go to "), MdInline.Link(listOf(text("https://example.com/x?y=1")), "https://example.com/x?y=1"), text(".")),
            Markdown.inline("Go to https://example.com/x?y=1."))
        assertEquals(listOf(text("("), MdInline.Link(listOf(text("https://a.dev/p")), "https://a.dev/p"), text(")에서 확인")),
            Markdown.inline("(https://a.dev/p)에서 확인"))
        assertEquals(listOf(MdInline.Link(listOf(text("https://a.dev")), "https://a.dev"), text("에서")), Markdown.inline("https://a.dev에서"))
        assertEquals(listOf(MdInline.Link(listOf(text("mailto:a@b.co")), "mailto:a@b.co")), Markdown.inline("<mailto:a@b.co>"))
        assertEquals(listOf(MdInline.Link(listOf(text("logo")), "https://a.dev/l.png")), Markdown.inline("![logo](https://a.dev/l.png)"))
        // The parser keeps the target as written; only http(s) and mailto are made tappable when rendered.
        assertEquals("javascript:alert(1)", (Markdown.inline("[x](javascript:alert(1))").single() as MdInline.Link).url)
        for (literal in listOf("[1] citation", "[a]()", "a < b > c", "xhttps://a.dev"))
            assertEquals(literal, listOf(text(literal)), Markdown.inline(literal))
    }

    @Test fun markdownParsesListsWithNestingNumbersAndTasks() {
        val blocks = Markdown.parse("- one\n  wrapped\n- two\n    * nested **b**\n1. first\n2) second\n\n10. tenth\n- [ ] todo\n- [x] done\n\nafter")
        val items = (blocks[0] as MdBlock.Items).items
        assertEquals(listOf(0, 0, 1, 0, 0, 0, 0, 0), items.map { it.depth })
        assertEquals(listOf(null, null, null, "1.", "2)", "10.", null, null), items.map { it.marker })
        assertEquals(listOf(null, null, null, null, null, null, false, true), items.map { it.checked })
        assertEquals("one\nwrapped", items[0].content.plainText())
        assertEquals(listOf(text("nested "), MdInline.Bold(listOf(text("b")))), items[2].content)
        assertEquals("todo", items[6].content.plainText())
        assertEquals(paragraph(text("after")), blocks[1])
        assertEquals(2, blocks.size)
        // Prose that happens to start with a number does not break a paragraph into a list.
        assertEquals(listOf(paragraph(text("It shipped in\n2024. A good year."))), Markdown.parse("It shipped in\n2024. A good year."))
        assertEquals(listOf(MdBlock.Rule), Markdown.parse("* * *"))
        assertEquals(listOf(paragraph(text("a")), MdBlock.Rule, paragraph(text("b"))), Markdown.parse("a\n---\nb"))
    }

    @Test fun markdownParsesBlockquotesWithNestedBlocks() {
        val quote = Markdown.parse("> **Note**\n> - a\n>\n> > deep\nout").let {
            assertEquals(paragraph(text("out")), it[1])
            it[0] as MdBlock.Quote
        }
        assertEquals(paragraph(MdInline.Bold(listOf(text("Note")))), quote.blocks[0])
        assertEquals("a", (quote.blocks[1] as MdBlock.Items).items.single().content.plainText())
        assertEquals(MdBlock.Quote(listOf(paragraph(text("deep")))), quote.blocks[2])
        // Absurd nesting terminates instead of recursing without bound.
        assertEquals(1, Markdown.parse(">".repeat(500) + " x").size)
    }

    @Test fun markdownParsesPipeTables() {
        val table = Markdown.parse("Intro\n| Name | Qty | Note |\n|:-----|----:|:---:|\n| `a` | 1 | x \\| y |\n| b | 2 |\n\nTail")
        assertEquals(paragraph(text("Intro")), table[0])
        val grid = table[1] as MdBlock.Table
        assertEquals(listOf("Name", "Qty", "Note"), grid.header.map { it.plainText() })
        assertEquals(listOf(MdAlign.Start, MdAlign.End, MdAlign.Center), grid.alignments)
        assertEquals(listOf(listOf("a", "1", "x | y"), listOf("b", "2", "")), grid.rows.map { row -> row.map { it.plainText() } })
        assertEquals(listOf(MdInline.Code("a")), grid.rows[0][0])
        assertEquals(paragraph(text("Tail")), table[2])
        // A pipe in prose, or a delimiter row with the wrong column count, is not a table.
        assertTrue(Markdown.parse("a | b\nc | d").single() is MdBlock.Paragraph)
        assertTrue(Markdown.parse("| a | b |\n|---|").none { it is MdBlock.Table })
    }

    @Test fun markdownKeepsFencedCodeVerbatimIncludingWhileStreaming() {
        val blocks = Markdown.parse("Run:\n```kotlin title=x\nval a = \"**raw**\"\n\n  # not a heading\n```\nDone\n~~~\n```\n~~~")
        assertEquals(paragraph(text("Run:")), blocks[0])
        assertEquals(MdBlock.Code("kotlin", "val a = \"**raw**\"\n\n  # not a heading"), blocks[1])
        assertEquals(paragraph(text("Done")), blocks[2])
        assertEquals(MdBlock.Code("", "```"), blocks[3])
        // The closing fence has not arrived yet: everything so far is still code.
        assertEquals(listOf(paragraph(text("Wait")), MdBlock.Code("sh", "echo 1\n- not a list")), Markdown.parse("Wait\n```sh\necho 1\n- not a list"))
        // A fence indented under a list item is dedented and ends the item.
        val nested = Markdown.parse("1. Install:\n   ```bash\n   brew install x\n   ```\n2. Run")
        assertEquals(MdBlock.Code("bash", "brew install x"), nested[1])
        assertEquals("2.", (nested[2] as MdBlock.Items).items.single().marker)
        assertEquals(listOf(paragraph(MdInline.Code("inline"), text(" text"))), Markdown.parse("```inline``` text"))
        assertEquals(listOf(paragraph(text("a\nb"))), Markdown.parse("a\r\nb\r\n"))
        assertTrue(Markdown.parse("").isEmpty())
    }

    // ---- Presentation rules ------------------------------------------------

    @Test fun onlyAntigravityAutoModeRequiresDangerConfirmation() {
        assertTrue(SettingsRules.isDangerous("auto", Provider.Antigravity))
        assertFalse(SettingsRules.isDangerous("auto", Provider.Claude))
        for (mode in listOf(null, "default", "plan", "accept-edits")) {
            assertFalse(mode.toString(), SettingsRules.isDangerous(mode, Provider.Antigravity))
        }
    }

    @Test fun aKeptEffortRunsAsTheClosestOneTheModelHas() {
        val some = listOf("low", "medium", "high")
        assertEquals("medium", SettingsRules.effectiveEffort("medium", some, "low"))
        assertEquals("low", SettingsRules.effectiveEffort(null, some, "low"))
        assertNull(SettingsRules.effectiveEffort(null, some, null))
        // Down to the next one, and up only when there is nothing below.
        assertEquals("high", SettingsRules.effectiveEffort("ultra", some, "low"))
        assertEquals("medium", SettingsRules.effectiveEffort("high", listOf("medium", "max"), null))
        assertEquals("medium", SettingsRules.effectiveEffort("minimal", listOf("max", "medium"), null))
        assertEquals("low", SettingsRules.effectiveEffort("brand-new", some, "low"))
        assertNull(SettingsRules.effectiveEffort("max", emptyList(), "low"))
    }

    @Test fun dangerousSettingValuesAreFlaggedAndUnknownSlugsGetReadableNames() {
        for (value in listOf("danger-full-access", "never", "bypassPermissions", "dontAsk")) assertTrue(value, SettingsRules.isDangerous(value))
        for (value in listOf(null, "", "workspace-write", "read-only", "on-request", "untrusted", "default", "acceptEdits", "plan", "auto"))
            assertFalse(value.toString(), SettingsRules.isDangerous(value))
        assertEquals("Some new mode", SettingsRules.prettify("some-new_mode"))
        assertEquals("Accept edits", SettingsRules.prettify("acceptEdits"))
        assertEquals("In progress", SettingsRules.prettify("in_progress"))
        assertEquals("GPT Five", SettingsRules.modelName("gpt-5", mapOf("gpt-5" to "GPT Five")))
        assertEquals("Opus", SettingsRules.modelName("opus", emptyMap()))
        assertEquals("custom-model", SettingsRules.modelName("custom-model", emptyMap()))
    }

    @Test fun quotaIdentityNeverShowsAFullEmailAddress() {
        val masked = IdentityMask.mask("alice.smith@example.co.kr")
        assertEquals("al•••@e•••.kr", masked)
        assertFalse(masked.contains("alice.smith"))
        assertFalse(masked.contains("example"))
        assertEquals("a•••@b•••.io", IdentityMask.mask("a@b.io"))
        assertEquals("Work al•••@e•••.invalid (backup bo•••@p•••.test)",
            IdentityMask.mask("Work alice@example.invalid (backup bob+tag@personal.test)"))
        for (label in listOf("Work", "Codex #2", "", "@handle", "trailing@"))
            assertEquals(label, IdentityMask.mask(label))
    }

    @Test fun diffSummaryCountsChangesAndTreatsFileHeadersAsStructure() {
        val diff = listOf(
            "diff --git a/app/Main.kt b/app/Main.kt", "index 1..2 100644", "--- a/app/Main.kt", "+++ b/app/Main.kt",
            "@@ -1,3 +1,3 @@", " keep", "--- looks like a header", "+++ also not a header", " tail",
            "--- a/README.md", "+++ b/README.md", "@@ -1 +1,2 @@", "-old", "+new", "+more",
        ).joinToString("\n")
        val summary = DiffRules.summarize(diff)
        assertEquals(listOf("app/Main.kt", "README.md"), summary.files)
        val files = DiffRules.files(diff)
        assertEquals(summary.files, files.map { it.first })
        assertEquals(diff, files.joinToString("\n") { it.second })
        assertEquals(3, summary.added)
        assertEquals(2, summary.removed)
        assertEquals(5, summary.changed)
        assertEquals(listOf(
            DiffLine.Header, DiffLine.Header, DiffLine.Header, DiffLine.Header,
            DiffLine.Hunk, DiffLine.Context, DiffLine.Removed, DiffLine.Added, DiffLine.Context,
            DiffLine.Header, DiffLine.Header, DiffLine.Hunk, DiffLine.Removed, DiffLine.Added, DiffLine.Added,
        ), summary.kinds)
        // A bare fragment, as approvals sometimes carry, still counts.
        val fragment = DiffRules.summarize("+hello")
        assertEquals(1, fragment.added)
        assertEquals(0, fragment.removed)
        assertTrue(fragment.files.isEmpty())
        assertEquals(listOf("new.txt"), DiffRules.summarize("--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+x").files)
    }

    @Test fun deviceNamesAreFriendlyAndNeverRawEmulatorBuildStrings() {
        assertEquals("Alex's Phone", DeviceNames.friendly(" Alex's Phone ", "samsung", "SM-S900X"))
        assertEquals("Samsung SM-S900X", DeviceNames.friendly(null, "samsung", "SM-S900X"))
        assertEquals("Google Pixel 8", DeviceNames.friendly("", "Google", "Pixel 8"))
        // The maker is not repeated when the model already starts with it.
        assertEquals("Google Pixel 8", DeviceNames.friendly("", "google", "Google Pixel 8"))
        assertEquals("Android Emulator", DeviceNames.friendly(null, "Google", "sdk_gphone64_arm64"))
        assertEquals("Android Emulator", DeviceNames.friendly("sdk_gphone64_arm64", "Google", "sdk_gphone64_arm64"))
        assertEquals("Android", DeviceNames.friendly(null, null, " "))
        assertEquals(40, DeviceNames.friendly("x".repeat(90), null, null).length)
    }

    @Test fun providerChatSkinsShareOneWorkspaceAndStayHighContrastInLightAndDark() {
        val skins = Provider.entries.flatMap { provider -> listOf(false, true).map { providerChatSkin(provider, it) } }
        // One workspace per theme: canvas, bubble, composer, shapes and type are the same whichever provider is open.
        for (dark in listOf(false, true)) {
            val themed = skins.filter { it.dark == dark }
            assertEquals(3, themed.size)
            for (shared in listOf<(com.nocap.mobile.ui.ProviderChatSkin) -> Any?>({ it.canvas }, { it.card },
                { it.userBubble }, { it.userBubbleBorder },
                { it.composer }, { it.composerBorder }, { it.divider }, { it.ink }, { it.userShape }, { it.composerShape }, { it.sendShape },
                { it.titleFont }, { it.latinFont }, { it.userAlignEnd }, { it.userPrompt }, { it.prose })) {
                assertEquals(1, themed.map(shared).distinct().size)
            }
            // Each provider wears its own subtle top bar and micro-accent on the shared crisp reading canvas.
            assertEquals(3, themed.map { it.topBar }.distinct().size)
            assertTrue(themed.all { it.userBubbleBorder != null })
            assertEquals(3, themed.map { it.accent }.distinct().size)
            assertEquals(3, themed.map { it.stepStyle }.distinct().size)
        }
        for (skin in skins) {
            val name = "${skin.provider} dark=${skin.dark}"
            assertEquals(name, skin.dark, relativeLuminance(skin.canvas) < .18)
            // Body text clears WCAG AAA on every surface it sits on.
            for (surface in listOf(skin.canvas, skin.topBar, skin.card, skin.composer, skin.sheet)) {
                assertTrue(name, contrastRatio(skin.ink, surface) >= 7.0)
            }
            assertTrue(name, contrastRatio(skin.userInk, skin.userBubble) >= 7.0)
            assertTrue(name, contrastRatio(skin.codeInk, skin.code) >= 7.0)
            // Secondary text, links and tinted labels clear AA.
            for (tone in listOf(skin.inkMuted, skin.accentInk, skin.link)) {
                assertTrue(name, contrastRatio(tone, skin.canvas) >= 4.5)
            }
            assertTrue(name, contrastRatio(skin.codeMuted, skin.code) >= 4.5)
            // The arrow on the send button is a graphic, which needs 3:1. Buttons with a label need AA.
            assertTrue(name, contrastRatio(skin.onSend, skin.send) >= 3.0)
            assertTrue(name, contrastRatio(skin.onAction, skin.action) >= 4.5)
        }

        val codex = providerChatSkin(Provider.Codex, false)
        val codexDark = providerChatSkin(Provider.Codex, true)
        assertEquals(Color(0xFFFBFBF9), codex.canvas)
        assertEquals(Color(0xFF141413), codexDark.canvas)
        assertEquals(Color(0xFFF6F5F1), codex.card)
        assertEquals(Color(0xFF1B1B19), codexDark.card)
        assertEquals(Color(0xFFF1F0EB), codex.userBubble)
        assertEquals(Color(0xFF232320), codexDark.userBubble)
        assertEquals(Color(0xFFDFDED7), codex.userBubbleBorder)
        assertEquals(Color(0xFF34342F), codexDark.userBubbleBorder)
        assertEquals(15.sp, codex.prose.fontSize)
        assertEquals(25.5.sp, codex.prose.lineHeight)
        assertEquals((-0.006).em, codex.prose.letterSpacing)
        assertEquals(LineBreak.WordBreak.Phrase, codex.prose.lineBreak.wordBreak)
        assertTrue(codex.userAlignEnd)
        assertFalse(codex.userPrompt)
        assertEquals(RoundedCornerShape(18.dp), codex.userShape)
        assertEquals(RoundedCornerShape(18.dp), codex.composerShape)
        assertEquals(CircleShape, codex.sendShape)
        assertEquals(FontFamily.SansSerif, codex.titleFont)
        assertNull(codex.latinFont)
        // Codex is carbon monochrome: ink on stone, and stone on carbon in dark mode.
        assertEquals(Color(0xFF181816) to Color.White, codex.send to codex.onSend)
        assertEquals(Color(0xFFF3F2EC) to Color(0xFF181816), codexDark.send to codexDark.onSend)
        assertEquals(codex.ink, codex.accentInk)
        assertEquals(StepStyle.Inline, codex.stepStyle)

        // Claude is terracotta, deepened where it has to be read as text on warm stone.
        val claude = providerChatSkin(Provider.Claude, false)
        assertEquals(Color(0xFFD96638), claude.accent)
        assertEquals(Color(0xFFD96638), claude.send)
        assertEquals(Color(0xFF974024), claude.accentInk)
        assertEquals(StepStyle.Tree, claude.stepStyle)

        // Antigravity is Gemini blue.
        val antigravity = providerChatSkin(Provider.Antigravity, false)
        val antigravityDark = providerChatSkin(Provider.Antigravity, true)
        assertEquals(Color(0xFF2362DB), antigravity.accent)
        assertEquals(Color(0xFF5B8FFF), antigravityDark.accent)
        assertEquals(antigravity.accent, antigravity.send)
        assertEquals(StepStyle.Card, antigravity.stepStyle)
    }

    @Test fun contrastRatioMatchesWcagReferenceValues() {
        assertEquals(21.0, contrastRatio(Color.Black, Color.White), 1e-6)
        assertEquals(1.0, contrastRatio(Color(0xFFD97757), Color(0xFFD97757)), 1e-9)
        assertEquals(contrastRatio(Color.White, Color(0xFF777777)), contrastRatio(Color(0xFF777777), Color.White), 1e-9)
        // #777777 on white is the textbook near-miss of AA.
        assertEquals(4.48, contrastRatio(Color(0xFF777777), Color.White), .01)
    }

    @Test fun serifSkinRestylesLatinRunsAndLeavesHangulAlone() {
        assertEquals(listOf("Claude" to true, "는 좋아요. " to false, "OK?" to true), ProseRuns.split("Claude는 좋아요. OK?"))
        assertEquals(listOf("안녕 " to false, "world" to true), ProseRuns.split("안녕 world"))
        // Text with no letters takes the Latin face, and nothing is lost in the split.
        assertEquals(listOf("12:30" to true), ProseRuns.split("12:30"))
        assertTrue(ProseRuns.split("").isEmpty())
        val mixed = "한글 English 日本語 かな 123 – end"
        assertEquals(mixed, ProseRuns.split(mixed).joinToString("") { it.first })
    }

    @Test fun toolCallsCollapseToOneReadableArgumentAndResultLine() {
        fun json(text: String) = kotlinx.serialization.json.Json.parseToJsonElement(text)
        assertEquals("src/Main.kt", ToolCallRules.argument(null, json("""{"name":"Read","input":{"file_path":"/Users/me/app/src/Main.kt"}}""")))
        // A command wins over metadata, and only its first line is shown.
        assertEquals("cargo test", ToolCallRules.argument("\ncargo test\n--release", json("""{"input":{"description":"Run tests"}}""")))
        assertEquals("TODO", ToolCallRules.argument(null, json("""{"input":{"path":"src","pattern":"TODO"}}""")))
        assertEquals("nocap status", ToolCallRules.argument(null, json("""{"arguments":{"query":"nocap status"}}""")))
        assertNull(ToolCallRules.argument(null, json("""{"input":{"limit":5,"file_path":"  "}}""")))
        assertNull(ToolCallRules.argument(null, json("[1]")))
        assertNull(ToolCallRules.argument(null, null))
        assertEquals("Main.kt", ToolCallRules.shortPath("Main.kt"))
        assertEquals("ui/Theme.kt", ToolCallRules.shortPath("/a/b/ui/Theme.kt"))
        for ((folder, path, shown) in listOf(
            Triple("/w/shop", "/w/shop/src/a.ts", "src/a.ts"), Triple("/w/shop/", "/w/shop/a.ts", "a.ts"),
            Triple("/w/shop", "/w/shopping/a.ts", "/w/shopping/a.ts"), Triple("/w/shop", "/w/shop", "/w/shop"),
            // Antigravity leaves the first slash out.
            Triple("/w/shop", "w/shop/src/a.ts", "src/a.ts"), Triple("/app", "app/main.py", "app/main.py"),
            Triple("/app", "/app/main.py", "main.py"), Triple("/", "/etc/hosts", "/etc/hosts"), Triple(null, "/w/a.ts", "/w/a.ts"),
            // The chat has the folder as macOS spells it, and the CLI names the file in composed Hangul.
            Triple(java.text.Normalizer.normalize("/w/가게", java.text.Normalizer.Form.NFD), "/w/가게/a.ts", "a.ts"),
        )) assertEquals(shown, ToolCallRules.within(folder, path))
        assertEquals("first" to 2, ToolCallRules.firstLine("\n  first  \n\nsecond\nthird\n"))
        assertNull(ToolCallRules.firstLine(" \n "))
        // Claude nests a finished call under `block`.
        assertEquals("ui/Theme.kt", ToolCallRules.argument(null,
            json("""{"type":"assistant","block":{"type":"tool_use","name":"Edit","input":{"file_path":"/a/b/ui/Theme.kt"}}}""")))
    }

    // ---- Wave 2: transcript, errors, approvals, model names ------------------

    private fun element(text: String) = kotlinx.serialization.json.Json.parseToJsonElement(text)

    private fun chatItem(
        id: String, role: String, kind: String, text: String = "", title: String? = null, status: String? = null,
        toolName: String? = null, diff: String? = null, metadata: String? = null,
    ) = ChatItem(id, role = role, kind = kind, text = text, title = title, status = status, toolName = toolName, diff = diff,
        metadata = metadata?.let(::element), timestamp = "2026-12-05T00:00:00Z")

    @Test fun antigravityEmptyTextRetainsFullCommandLocationSearchOutputAndElapsedTime() {
        val item = chatItem("tool", "assistant", "tool_call", metadata = """{
            "tool_info":{"parameters":{"CommandLine":"echo one\necho two","Path":"/fixture/src/File.kt",
            "StartLine":4,"EndLine":"9","toolSummary":"Inspect fixture","Query":"needle","Pattern":"^hit","Url":"https://example.test"},
            "output":"first line\nsecond line"},"duration_seconds":0.125}""")
        val detail = ToolCallRules.details(item)
        assertEquals("echo one", ToolCallRules.argument(null, item.metadata))
        assertEquals("echo one\necho two", detail.command)
        assertEquals("/fixture/src/File.kt:4–9", detail.location)
        assertEquals("Inspect fixture", detail.summary)
        assertEquals("needle", detail.query)
        assertEquals("^hit", detail.pattern)
        assertEquals("https://example.test", detail.url)
        assertEquals("first line\nsecond line", detail.output)
        assertEquals("0.125", detail.durationSeconds)
    }

    @Test fun toolMetadataAcceptsEncodedParametersAndSparseOrMalformedHistory() {
        val encoded = chatItem("read", "assistant", "tool_call", metadata = """{"tool_info":{
            "parameters":"{\"Path\":\"/fixture/src/File.kt\",\"StartLine\":2}","duration_seconds":0,
            "output":[{"text":"one"},{"text":"two"}]}}""")
        assertEquals("src/File.kt", ToolCallRules.argument(null, encoded.metadata))
        assertEquals("/fixture/src/File.kt:2", ToolCallRules.details(encoded).location)
        assertEquals("one\ntwo", ToolCallRules.details(encoded).output)
        assertEquals("0", ToolCallRules.details(encoded).durationSeconds)
        val named = chatItem("search", "assistant", "tool_call", text = "Searching", metadata = """{"tool_info":{
            "name":"search","parameters":[{"name":"Query","value":"needle"},{"key":"Pattern","value":"[0-9]"}],
            "output":{"content":"match"}}}""")
        assertEquals("search", ToolCallRules.toolName(named))
        assertEquals("needle", ToolCallRules.details(named).query)
        assertEquals("[0-9]", ToolCallRules.details(named).pattern)
        assertEquals("match", ToolCallRules.details(named).output)
        for (meta in listOf("null", "[]", """{"tool_info":{"parameters":"{bad","output":null},"duration_seconds":"NaN"}""")) {
            val detail = ToolCallRules.details(chatItem("old", "assistant", "tool_call", text = "existing output", metadata = meta))
            assertNull(detail.location)
            assertNull(detail.durationSeconds)
            assertEquals("existing output", detail.output)
        }
        val result = chatItem("bash", "assistant", "tool_call", metadata =
            """{"input":{"command":"pwd"},"tool_use_result":{"stdout":"path","stderr":"warning"}}""")
        assertEquals("pwd", ToolCallRules.details(result).command)
        assertEquals("path\nwarning", ToolCallRules.details(result).output)
    }

    @Test fun groupsPreserveStepOrderAndStopAtMessagesNonStepsAndTurnBoundaries() {
        val items = listOf("command", "message", "tool_call", "reasoning", "file_change", "plan", "reasoning", "command")
            .mapIndexed { index, kind -> chatItem(index.toString(), "assistant", kind).copy(turnId = if (index == 7) "b" else "a") }
        val groups = ToolCallRules.groupSteps(items)
        assertEquals(listOf(1, 1, 3, 1, 1, 1), groups.map { it.size })
        assertEquals(items, groups.flatten())
        assertTrue(ToolCallRules.groupSteps(emptyList()).isEmpty())
        assertEquals(listOf(2), ToolCallRules.groupSteps(items.takeLast(2).map { it.copy(turnId = null) }).map { it.size })
    }

    @Test fun groupCountsRecognizeShellToolsAndCountDistinctFilesInsideDiffs() {
        val items = listOf(
            chatItem("shell", "assistant", "command"),
            chatItem("agy", "assistant", "tool_call", metadata = """{"tool_info":{"parameters":{"CommandLine":"pwd"}}}"""),
            chatItem("bash", "assistant", "tool_call", toolName = "Bash"),
            chatItem("patch", "assistant", "file_change", diff = "--- a/a\n+++ b/a\n--- a/b\n+++ b/b"),
            chatItem("read", "assistant", "tool_call", metadata = """{"input":{"file_path":"a"}}"""),
            chatItem("search", "assistant", "tool_call", toolName = "Grep", metadata = """{"input":{"pattern":"x","path":"src"}}"""),
            chatItem("thought", "assistant", "reasoning"),
        )
        assertEquals(ToolCallRules.StepCounts(commands = 3, files = 2), ToolCallRules.countSteps(items))
        // Every one of them but the thought is a step.
        assertEquals(6, StepRules.group(items, running = false, newest = true).count)
    }

    @Test fun subagentsStayInsideTheStepGroupTheyRunIn() {
        val items = listOf("tool_call", "subagent", "reasoning", "subagent", "message", "subagent", "command")
            .mapIndexed { index, kind -> chatItem(index.toString(), "assistant", kind).copy(turnId = "a") }
        val groups = ToolCallRules.groupSteps(items)
        // One run of four up to the message, and one of two after it: a subagent neither ends a run nor stands apart from it.
        assertEquals(listOf(4, 1, 2), groups.map { it.size })
        assertEquals(items, groups.flatten())
        assertEquals(3, StepRules.group(groups.first(), running = false, newest = true).count)
        // A subagent from another turn still starts its own run.
        assertEquals(listOf(1, 1), ToolCallRules.groupSteps(listOf(items[0], items[1].copy(turnId = "b"))).map { it.size })
    }

    @Test fun settingsEditsPreserveApiCreditsButNewChatsDoNotInheritThem() {
        for (provider in Provider.entries) {
            val raw = """{"provider":${WireJson.encodeToString(provider)},"model":"old","api_credit_account_id":"account-1"}"""
            val settings = WireJson.decodeFromString<ProviderSettings>(raw)
            assertEquals("account-1", settings.apiCreditAccountId)
            for (approvals in listOf(true, false)) {
                val edited = when (val scoped = SettingsRules.forApprovalScope(settings, approvals)) {
                    is ProviderSettings.Codex -> scoped.copy(model = "new")
                    is ProviderSettings.Claude -> scoped.copy(model = "new")
                    is ProviderSettings.Antigravity -> scoped.copy(model = "new")
                }
                val encoded = WireJson.encodeToString<ProviderSettings>(edited)
                assertTrue(encoded.contains("\"api_credit_account_id\":\"account-1\""))
                assertEquals(edited, WireJson.decodeFromString<ProviderSettings>(encoded))
            }
            assertFalse(WireJson.encodeToString(provider.defaultSettings()).contains("api_credit_account_id"))
            val parent = live("parent", provider).copy(settings = settings)
            for (question in listOf(null, "why?")) {
                val request = parent.branchMessage("request", true, question)
                assertEquals("old", request.settings?.model)
                assertFalse(request.toWireJson().contains("api_credit_account_id"))
            }
        }
    }

    @Test fun writeOnlyForksAndSideQuestionsKeepTheModelWithoutUnattendedPermissions() {
        val cases = listOf(
            Triple(Provider.Codex, ProviderSettings.Codex(model = "m", approvalPolicy = "never", sandboxMode = "danger-full-access"),
                ProviderSettings.Codex(model = "m")),
            Triple(Provider.Claude, ProviderSettings.Claude(model = "m", permissionMode = "auto", allowedTools = listOf("Bash")),
                ProviderSettings.Claude(model = "m")),
            Triple(Provider.Antigravity, ProviderSettings.Antigravity(model = "m", mode = "auto"),
                ProviderSettings.Antigravity(model = "m", mode = "plan")),
        )
        for ((provider, inherited, expected) in cases) {
            val parent = live("live-id", provider).copy(settings = inherited)
            for (question in listOf(null, "why?")) {
                val create = parent.branchMessage("request", false, question)
                assertEquals(expected, create.settings)
            }
        }
    }

    @Test fun forkAndSideQuestionSeedTheActiveLiveThreadAcrossProviders() {
        for (provider in Provider.entries) {
            val parent = live("live-id", provider, cwd = "/fixture", resume = "native-id")
            for (question in listOf(null, "왜 그런가요?")) {
                val create = parent.branchMessage("request", true, question)
                assertEquals(ContinueFrom(provider, "live-id"), create.continueFrom)
                assertEquals(parent.settings, create.settings)
                assertEquals("/fixture", create.cwd)
                assertEquals(question, create.initialPrompt)
                assertNull(create.resumeId)
                assertEquals(create, WireJson.decodeFromString<WsClientMsg>(create.toWireJson()))
            }
        }
    }

    @Test fun onlyTheCurrentSideCreateCanSelectAThreadAndOnlyOnce() {
        val parent = live("main", Provider.Claude)
        val snapshot = ThreadSnapshot(parent, epoch = parent.epoch, seq = parent.lastSeq)
        val side = SideChatSession(parent, snapshot, "question", createId = "expected")
        val ok = CommandAckState("expected", true, threadId = "side")
        assertNull(side.created(CommandAckState("other", true, threadId = "unrelated"), null))
        assertNull(side.created(CommandAckState("expected", false), null))
        assertNull(side.created(CommandAckState("expected", true), null))
        assertNull(side.copy(returning = true).created(ok, null))
        val newest = snapshot.copy(seq = parent.lastSeq + 1uL)
        val selected = side.created(ok, newest)!!
        assertEquals("side", selected.threadId)
        assertEquals(newest, selected.parentSnapshot)
        assertNull(selected.created(ok, null))
        assertEquals(snapshot, side.created(ok, newest.copy(thread = live("other", Provider.Claude)))?.parentSnapshot)
    }

    @Test fun bookkeepingItemsNeverReachTheTranscript() {
        // What the Mac publishes for Claude's init, a Claude turn result and Antigravity's init.
        assertFalse(TranscriptRules.visible(chatItem("session:x", "system", "artifact", metadata = """{"type":"system","subtype":"init"}""")))
        assertFalse(TranscriptRules.visible(chatItem("result:t1", "system", "artifact", metadata = """{"type":"result"}""")))
        assertFalse(TranscriptRules.visible(chatItem("init", "system", "artifact")))
        // System errors remain readable alongside ordinary messages.
        assertTrue(TranscriptRules.visible(chatItem("error", "system", "error", text = "Turn failed")))
        assertFalse(TranscriptRules.visible(chatItem("s1", "system", "message", text = "internal note")))
        assertFalse(TranscriptRules.visible(chatItem("a0", "assistant", "artifact", text = "  \n", title = " ", metadata = """{"type":"new_block"}""")))

        assertTrue(TranscriptRules.visible(chatItem("a1", "assistant", "artifact", text = "report.pdf")))
        assertTrue(TranscriptRules.visible(chatItem("a2", "assistant", "artifact", title = "Screenshot")))
        assertTrue(TranscriptRules.visible(chatItem("u1", "user", "message", text = "안녕")))
        assertTrue(TranscriptRules.visible(chatItem("m1", "assistant", "message", text = "hi")))
        // Only artifacts are judged by their content: a tool call with no output yet is still a step.
        assertTrue(TranscriptRules.visible(chatItem("t1", "assistant", "tool_call", toolName = "Read")))
        assertTrue(TranscriptRules.visible(chatItem("e1", "assistant", "error")))
        assertTrue(TranscriptRules.visible(chatItem("r1", "assistant", "reasoning")))
    }

    @Test fun focusBelongsToTheLiveBarOfItsTurnAndNotToTheTranscript() {
        val old = chatItem("f1", "assistant", "artifact", "Old focus", "focus").copy(turnId = "one")
        val first = old.copy(id = "f2", turnId = "two", text = "First focus")
        val last = first.copy(id = "f3", text = " Latest focus\nFurther detail ")
        val items = listOf(old, first, last)
        assertFalse(items.any(TranscriptRules::visible))
        assertEquals("Latest focus", LiveDirectionRules.direction(items, Provider.Antigravity, "two").goal)
        assertNull(LiveDirectionRules.direction(items, Provider.Antigravity, "three").goal)
    }

    @Test fun antigravityItemStatusesIgnoreCase() {
        for (status in listOf("ACTIVE", "running", "inProgress", "IN_PROGRESS")) assertTrue(isRunningStatus(status))
        assertFalse(isRunningStatus("DONE"))
        assertFalse(isRunningStatus(null))
    }

    @Test fun writeOnlyPairingsUsePlanForNewAndExistingAntigravitySettings() {
        val defaults = ProviderSettings.Antigravity()
        val existing = defaults.copy(mode = "auto", model = "fixture", effort = "high")
        for (settings in listOf(defaults, existing)) {
            assertEquals(settings.copy(mode = "plan"), SettingsRules.forApprovalScope(settings, false))
            assertEquals(settings, SettingsRules.forApprovalScope(settings, true))
        }
        val claude = ProviderSettings.Claude()
        assertEquals(claude, SettingsRules.forApprovalScope(claude, false))
        assertEquals(ProviderSettings.Antigravity(mode = "auto"), Provider.Antigravity.defaultSettings())
        assertEquals(ProviderSettings.Claude(permissionMode = "bypassPermissions"), Provider.Claude.defaultSettings())
        assertEquals(ProviderSettings.Codex(approvalPolicy = "never", sandboxMode = "danger-full-access"), Provider.Codex.defaultSettings())
        assertEquals(ProviderSettings.Claude(permissionMode = null), SettingsRules.forApprovalScope(Provider.Claude.defaultSettings(), false))
        assertEquals(ProviderSettings.Codex(), SettingsRules.forApprovalScope(Provider.Codex.defaultSettings(), false))
    }

    @Test fun everyWireErrorCodeHasASentence() {
        val expected = mapOf(
            "switched_session_unavailable" to R.string.error_session_unavailable,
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
            "no_active_turn" to R.string.error_no_active_turn,
            "invalid_message" to R.string.error_invalid_message,
            "dispatch_cancelled" to R.string.error_dispatch_cancelled,
            "approval_not_pending" to R.string.error_approval_expired,
            "cli_missing" to R.string.error_cli_missing,
            "agy_login_required" to R.string.error_agy_login_required,
            "repair_required" to R.string.connection_repair_required,
            "Could not reach pairing endpoint" to R.string.pairing_error_unreachable,
            "agy exited during startup" to R.string.error_agy_login_required,
            "transport_closed" to R.string.error_mac_restarting,
            "tls_verification_failed" to R.string.error_tls_verification_failed,
            "pairing_rejected" to R.string.error_pairing_rejected,
        )
        for ((code, id) in expected) {
            assertEquals(code, id, ErrorRules.resId(code))
            // The Mac appends detail after ": ", and stray whitespace must not unmap a code.
            assertEquals(code, id, ErrorRules.resId("$code: detail from stderr"))
            assertEquals(code, id, ErrorRules.resId("  $code\n"))
            assertNull(code, ErrorRules.unknownCode(code))
        }
        // Codes the app already had sentences for keep them.
        for (code in listOf("thread_not_found", "turn_active", "turn_mismatch", "thread_initializing", "thread_already_open",
            "session_unavailable", "resume_id_mismatch", "unsupported_provider", "settings_provider_mismatch", "steer_unsupported",
            "interrupt_unsupported", "approval_expired", "invalid_answers", "missing_answers", "permission_denied", "forbidden",
            "unrequested_permissions", "rpc_timeout", "shutdown", "restart_required", "command_id_conflict", "invalid_command",
            "invalid_approval_decision", "control_error")) assertNotNull(code, ErrorRules.resId(code))
        assertEquals(R.string.error_mac_restarting, ErrorRules.resId("transport_closed: Broken pipe (os error 32)"))
    }

    @Test fun unknownWireCodesAreNamedInAGenericSentenceAndProsePassesThrough() {
        assertNull(ErrorRules.resId("brand_new_code"))
        assertEquals("brand_new_code", ErrorRules.unknownCode("brand_new_code"))
        assertEquals("e42", ErrorRules.unknownCode(" e42 "))
        assertEquals("brand_new_code", ErrorRules.unknownCode("brand_new_code: something broke"))
        // Sentences, in either language, are shown as they are.
        for (prose in listOf("Mac에서 요청을 처리하지 못했습니다.", "The Mac did not answer.", "error: disk full", "Not_A_Code", "")) {
            assertNull(prose, ErrorRules.resId(prose))
            assertNull(prose, ErrorRules.unknownCode(prose))
        }
    }

    @Test fun approvalInputBecomesACommandOrADiff() {
        assertEquals(ToolView(command = "cargo test --release", note = "Run the tests"),
            ToolCallRules.approvalView("Bash", element("""{"command":"cargo test --release","description":"Run the tests","timeout":60000}""")))
        assertEquals(ToolView(command = "bash -lc ls"), ToolCallRules.approvalView("shell", element("""{"command":["bash","-lc","ls"]}""")))

        val edit = ToolCallRules.approvalView("Edit",
            element("""{"file_path":"/repo/src/Main.kt","old_string":"val a = 1\nval b = 2\n","new_string":"val a = 10\nval b = 2\nval c = 3\n"}"""))!!
        assertNull(edit.command)
        assertEquals(listOf("--- /repo/src/Main.kt", "+++ /repo/src/Main.kt", "@@ -1,2 +1,3 @@", "-val a = 1", "-val b = 2",
            "+val a = 10", "+val b = 2", "+val c = 3"), edit.diff!!.split('\n'))
        val summary = DiffRules.summarize(edit.diff!!)
        assertEquals(listOf("/repo/src/Main.kt"), summary.files)
        assertEquals(3 to 2, summary.added to summary.removed)

        val write = ToolCallRules.approvalView("Write", element("""{"file_path":"/repo/NOTES.md","content":"# 메모\n\n첫 줄\n"}"""))!!
        assertEquals(listOf("--- /repo/NOTES.md", "+++ /repo/NOTES.md", "@@ -0,0 +1,3 @@", "+# 메모", "+", "+첫 줄"), write.diff!!.split('\n'))
        assertEquals(3 to 0, DiffRules.summarize(write.diff!!).let { it.added to it.removed })

        val multi = ToolCallRules.approvalView("MultiEdit",
            element("""{"file_path":"a.sql","edits":[{"old_string":"-- old note","new_string":"++ new note"},{"old_string":"x","new_string":""}]}"""))!!
        assertEquals(listOf("--- a.sql", "+++ a.sql", "@@ -1,1 +1,1 @@", "--- old note", "+++ new note", "@@ -1,1 +1,0 @@", "-x"), multi.diff!!.split('\n'))
        // Changed lines that look like file headers are still counted as changes of the one file.
        val multiSummary = DiffRules.summarize(multi.diff!!)
        assertEquals(listOf("a.sql"), multiSummary.files)
        assertEquals(1 to 2, multiSummary.added to multiSummary.removed)

        // Anything else keeps its raw input: another tool, an edit with no path, an edit that changes nothing.
        assertNull(ToolCallRules.approvalView("Read", element("""{"file_path":"/repo/a.kt"}""")))
        assertNull(ToolCallRules.approvalView("WebFetch", element("""{"command":"not a shell"}""")))
        assertNull(ToolCallRules.approvalView("Edit", element("""{"old_string":"a","new_string":"b"}""")))
        assertNull(ToolCallRules.approvalView("Edit", element("""{"file_path":"a.kt"}""")))
        assertNull(ToolCallRules.approvalView("Bash", element("""{"command":"  "}""")))
        assertNull(ToolCallRules.approvalView("Bash", element("null")))
        assertNull(ToolCallRules.approvalView(null, null))
    }

    @Test fun claudeEditResultsBecomeUnifiedDiffs() {
        val result = """{"tool_use_result":{"filePath":"/repo/src/Main.kt","structuredPatch":[
            {"oldStart":3,"oldLines":2,"newStart":3,"newLines":3,"lines":[" fun main() {","-  old()","+  new()","+  more()"]},
            {"oldStart":20,"oldLines":1,"newStart":21,"newLines":0,"lines":["-gone"]}]}}"""
        val patch = ToolCallRules.claudePatch(element(result))!!
        assertEquals(listOf("--- /repo/src/Main.kt", "+++ /repo/src/Main.kt", "@@ -3,2 +3,3 @@", " fun main() {", "-  old()", "+  new()",
            "+  more()", "@@ -20,1 +21,0 @@", "-gone"), patch.split('\n'))
        assertEquals(2 to 2, DiffRules.summarize(patch).let { it.added to it.removed })

        assertNull(ToolCallRules.claudePatch(null))
        assertNull(ToolCallRules.claudePatch(element("""{"tool_use_result":null}""")))
        assertNull(ToolCallRules.claudePatch(element("""{"tool_use_result":{"filePath":"a.kt"}}""")))
        assertNull(ToolCallRules.claudePatch(element("""{"tool_use_result":{"filePath":"a.kt","structuredPatch":[]}}""")))
        assertNull(ToolCallRules.claudePatch(element("""{"tool_use_result":{"structuredPatch":[{"lines":["+x"]}]}}""")))

        // A finished edit shows what it changed; one with no hunks yet, or a new file, shows what it was asked to write.
        assertEquals(patch, ToolCallRules.itemDiff(chatItem("t1", "assistant", "tool_call", toolName = "Edit", status = "completed", metadata = result)))
        val asked = """{"block":{"type":"tool_use","name":"Write","input":{"file_path":"new.txt","content":"hello"}}}"""
        assertEquals("--- new.txt\n+++ new.txt\n@@ -0,0 +1,1 @@\n+hello",
            ToolCallRules.itemDiff(chatItem("t2", "assistant", "tool_call", toolName = "Write", status = "completed", metadata = asked)))
        // A refused or failed edit changed nothing, and other tools are not changes.
        assertNull(ToolCallRules.itemDiff(chatItem("t3", "assistant", "tool_call", toolName = "Write", status = "failed", metadata = asked)))
        assertNull(ToolCallRules.itemDiff(chatItem("t4", "assistant", "tool_call", toolName = "Read", metadata = """{"input":{"file_path":"a.kt"}}""")))
        assertEquals("+a", ToolCallRules.itemDiff(chatItem("d1", "assistant", "file_change", text = "ignored", diff = "+a")))
        assertNull(ToolCallRules.itemDiff(chatItem("d2", "assistant", "diff", text = " ")))
        assertNull(ToolCallRules.itemDiff(chatItem("m1", "assistant", "message", text = "+a")))
    }

    @Test fun claudeModelNamesArePrettifiedAndListedOnce() {
        // The Mac advertises Claude models with the id as the display name.
        assertEquals("Opus", SettingsRules.modelName("opus", mapOf("opus" to "opus")))
        assertEquals("Fable", SettingsRules.modelName("fable", mapOf("fable" to "fable")))
        assertEquals("Fable 5.2", SettingsRules.modelName("claude-fable-5-2", mapOf("claude-fable-5-2" to "claude-fable-5-2")))
        assertEquals("Opus 5.5", SettingsRules.modelName("claude-opus-5-5", emptyMap()))
        // A real display name still wins, and a running model the table has not met is still readable.
        assertEquals("Opus (latest)", SettingsRules.modelName("opus", mapOf("opus" to "Opus (latest)")))
        assertEquals("Sonnet 6.0", SettingsRules.modelName("claude-sonnet-6-0", emptyMap()))
        assertEquals("Opus 5.5 (1M)", SettingsRules.modelName("claude-opus-5-5[1m]", emptyMap()))
        assertEquals("Haiku 5.5", SettingsRules.modelName("claude-haiku-5-5-20261001", emptyMap()))
        assertEquals("gpt-5.2-codex", SettingsRules.modelName("gpt-5.2-codex", emptyMap()))

        // What the Mac sends plus the app's own aliases: one row per model.
        val advertised = listOf("fable", "opus", "sonnet", "claude-fable-5-2", "claude-opus-5-5", "fable", "opus", "sonnet")
        assertEquals(listOf("fable", "opus", "sonnet"), SettingsRules.dedupeModels(advertised))
        // The selected value always keeps its row, so the sheet can check it.
        assertEquals(listOf("opus", "sonnet", "claude-fable-5-2"), SettingsRules.dedupeModels(advertised, "claude-fable-5-2"))
        assertEquals(listOf("fable", "opus", "sonnet"), SettingsRules.dedupeModels(advertised, "opus"))
        // No alias to fold into, several versions of one family, and other providers' ids are left alone.
        assertEquals(listOf("claude-opus-5-5", "sonnet"), SettingsRules.dedupeModels(listOf("claude-opus-5-5", "sonnet")))
        assertEquals(listOf("opus", "claude-opus-5-5", "claude-opus-4-8"), SettingsRules.dedupeModels(listOf("opus", "claude-opus-5-5", "claude-opus-4-8")))
        assertEquals(listOf("gpt-5", "gpt-5-codex"), SettingsRules.dedupeModels(listOf("gpt-5", "gpt-5-codex", "gpt-5")))

        // A live catalog names each alias with its version: only a full id with the same name is its twin.
        val live = linkedMapOf(
            "fable" to "Fable 5.2", "claude-fable-5-2" to "Fable 5.2", "claude-fable-5-1" to "Fable 5.1",
            "opus" to "Opus 5.5", "claude-opus-5-5" to "Opus 5.5",
            "sonnet" to "Sonnet 5.5", "claude-sonnet-5" to "Sonnet 5",
            "haiku" to "Haiku 5.5", "claude-haiku-4-5-20251001" to "Haiku 4.5",
        )
        assertEquals(
            listOf("fable", "claude-fable-5-1", "opus", "sonnet", "claude-sonnet-5", "haiku", "claude-haiku-4-5-20251001"),
            SettingsRules.dedupeModels(live.keys.toList(), advertised = live),
        )
        // Older versions are kept even when the alias is the only other row in its family.
        assertEquals(
            listOf("sonnet", "claude-sonnet-5", "haiku", "claude-haiku-4-5-20251001"),
            SettingsRules.dedupeModels(listOf("sonnet", "claude-sonnet-5", "haiku", "claude-haiku-4-5-20251001"), null, live),
        )
        // Matching names still fold, case-insensitively, and the selected full id keeps its row.
        assertEquals(listOf("opus"), SettingsRules.dedupeModels(listOf("opus", "claude-opus-5-5"), null, live))
        assertEquals(listOf("claude-opus-5-5"), SettingsRules.dedupeModels(listOf("opus", "claude-opus-5-5"), "claude-opus-5-5", live))
        assertEquals(listOf("opus"), SettingsRules.dedupeModels(listOf("opus", "claude-opus-5-5"), null, mapOf("opus" to "OPUS 5.5", "claude-opus-5-5" to "Opus 5.5")))
        // A bare alias name falls back to matching by family.
        assertEquals(listOf("sonnet"), SettingsRules.dedupeModels(listOf("sonnet", "claude-sonnet-5"), null, mapOf("sonnet" to "Sonnet", "claude-sonnet-5" to "Sonnet 5")))
        assertEquals(listOf("opus"), SettingsRules.dedupeModels(listOf("opus", "claude-opus-5-5"), null, mapOf("opus" to "opus", "claude-opus-5-5" to "claude-opus-5-5")))
    }

    @Test fun rateLimitAndUnavailableReasonsResolveToStrings() {
        assertEquals(R.string.rate_limit_allowed, RateLimitRules.statusResId("allowed"))
        assertEquals(R.string.rate_limit_warning, RateLimitRules.statusResId("allowed_warning"))
        assertEquals(R.string.rate_limit_rejected, RateLimitRules.statusResId("rejected"))
        assertNull(RateLimitRules.statusResId("some_new_state"))
        assertEquals("5h", RateLimitRules.windowLabel("five_hour"))
        assertEquals("7d", RateLimitRules.windowLabel("seven_day"))
        assertEquals("7d Opus", RateLimitRules.windowLabel("seven_day_opus"))
        assertEquals("Overage", RateLimitRules.windowLabel("overage"))
        assertEquals(R.string.unavailable_hint_cli_missing, SettingsRules.unavailableHintResId("cli_missing"))
        for (reason in listOf(null, "", "version_probe_failed", "anything else"))
            assertEquals(reason.toString(), R.string.unavailable_hint_default, SettingsRules.unavailableHintResId(reason))
    }

    @Test fun longDiffsFoldPastFortyLines() {
        assertEquals(40, DiffRules.FOLD_LINES)
        assertEquals(0, DiffRules.hidden(0))
        assertEquals(0, DiffRules.hidden(40))
        assertEquals(1, DiffRules.hidden(41))
        assertEquals(460, DiffRules.hidden(500))
    }

    // ---- Inbox and projects ------------------------------------------------

    private fun live(
        id: String, provider: Provider, status: String = "idle", cwd: String? = null, approvals: ULong = 0uL,
        updatedAt: String = time, turn: String? = null, resume: String? = null,
    ) = HarnessThreadSummary(threadId = id, nativeResumeId = resume, provider = provider, title = "작업 $id", cwd = cwd, status = status,
        activeTurnId = turn, settings = provider.defaultSettings(), pendingApprovalCount = approvals, epoch = "a", lastSeq = 1uL,
        updatedAt = updatedAt)

    private fun ids(rows: List<HarnessThreadSummary>) = rows.map { it.threadId }

    @Test fun inboxPartitionsLiveThreadsByUrgency() {
        val threads = listOf(
            live("idle", Provider.Codex),
            live("done", Provider.Claude),
            live("run", Provider.Antigravity, status = "running", turn = "t1"),
            // An approval outranks the running turn that is waiting on it, and an unread mark.
            live("ask", Provider.Claude, status = "running", approvals = 2uL, turn = "t2"),
            live("ask-status", Provider.Codex, status = "needs_approval"),
            // An active turn counts as working even before the status catches up.
            live("turn", Provider.Codex, status = "unknown", turn = "t3"),
        )
        val unread = setOf("done", "ask", "run")
        assertEquals(AgentInboxStatus.NeedsYou, InboxRules.statusOf(threads[3], unread))
        assertEquals(AgentInboxStatus.Working, InboxRules.statusOf(threads[2], unread))
        assertEquals(AgentInboxStatus.DoneUnread, InboxRules.statusOf(threads[1], unread))
        assertEquals(AgentInboxStatus.Idle, InboxRules.statusOf(threads[1], emptySet()))
        assertEquals(listOf(AgentInboxStatus.NeedsYou, AgentInboxStatus.Working, AgentInboxStatus.DoneUnread, AgentInboxStatus.Idle),
            AgentInboxStatus.entries.sorted())

        val sections = InboxRules.partition(threads, unread)
        assertEquals(setOf("ask", "ask-status"), ids(sections.needsYou).toSet())
        assertEquals(setOf("run", "turn"), ids(sections.working).toSet())
        assertEquals(listOf("done"), ids(sections.doneUnread))
        assertEquals(listOf("idle"), ids(sections.idleLive))
        assertFalse(sections.isEmpty)
        assertTrue(InboxRules.partition(emptyList(), unread).isEmpty)
    }

    @Test fun inboxSectionsAreNewestFirstAndNarrowByProviderAndSearch() {
        val threads = listOf(
            live("old", Provider.Codex, status = "running", updatedAt = "2026-12-01T00:00:00Z"),
            live("new", Provider.Claude, status = "running", cwd = "/Users/me/dev/app/.nocap-worktrees/fix-login",
                updatedAt = "2026-12-05T09:00:00+09:00"),
            live("mid", Provider.Codex, status = "running", cwd = "/Users/me/dev/site", updatedAt = "2026-12-03T00:00:00Z"),
        )
        assertEquals(listOf("new", "mid", "old"), ids(InboxRules.partition(threads, emptySet()).working))
        assertEquals(listOf("mid", "old"), ids(InboxRules.partition(threads, emptySet(), providerFilter = Provider.Codex).working))
        // The search reads the title, the folder, the worktree and the provider.
        assertEquals(listOf("new"), ids(InboxRules.partition(threads, emptySet(), query = " Fix-Login ").working))
        assertEquals(listOf("mid"), ids(InboxRules.partition(threads, emptySet(), query = "site").working))
        assertEquals(listOf("new"), ids(InboxRules.partition(threads, emptySet(), query = "claude").working))
        assertTrue(InboxRules.partition(threads, emptySet(), query = "site", providerFilter = Provider.Claude).isEmpty)
    }

    @Test fun worktreeBadgeNamesTheSlugAndProjectRootIsTheRepository() {
        assertEquals("fix-login", InboxRules.worktreeBadge("/Users/me/dev/app/.nocap-worktrees/fix-login"))
        assertEquals("fix-login", InboxRules.worktreeBadge("/Users/me/dev/app/.nocap-worktrees/fix-login/src/ui"))
        assertEquals("feat-x", InboxRules.worktreeBadge("/Users/me/dev/app/.claude/worktrees/feat-x"))
        assertNull(InboxRules.worktreeBadge("/Users/me/dev/app"))
        assertNull(InboxRules.worktreeBadge("/Users/me/dev/app/.nocap-worktrees/"))
        assertNull(InboxRules.worktreeBadge(null))
        assertEquals("/Users/me/dev/app", InboxRules.projectRoot("/Users/me/dev/app/.nocap-worktrees/fix-login/src"))
        assertEquals("/Users/me/dev/app", InboxRules.projectRoot("/Users/me/dev/app/"))
        assertEquals("app", InboxRules.folderName(InboxRules.projectRoot("/Users/me/dev/app/.claude/worktrees/feat-x")))
    }

    private fun recent(id: String, provider: String, cwd: String?, project: String? = null, resumable: Boolean = true) =
        RemoteRecentSession(id = id, provider = provider, title = "기록 $id", cwd = cwd, project = project,
            updatedAt = "2026-12-02T00:00:00Z", resumeId = "r-$id", cliResumable = resumable)

    @Test fun projectsMergeEveryProviderUnderOneNameAndRollUpTheMostUrgentStatus() {
        val app = "/Users/me/dev/app"
        val threads = listOf(
            live("codex", Provider.Codex, cwd = app),
            // A worktree belongs to the repository it was cut from.
            live("claude", Provider.Claude, status = "running", cwd = "$app/.nocap-worktrees/fix-login", turn = "t"),
            live("site", Provider.Claude, cwd = "/Users/me/dev/site", approvals = 1uL),
            live("docs", Provider.Codex, cwd = "/Users/me/dev/docs", resume = "r-twin"),
        )
        val recents = listOf(
            recent("agy", "antigravity", app, project = "nocap", resumable = false),
            // Already open as the live "docs" thread: listed once, live.
            recent("twin", "codex", "/Users/me/dev/docs"),
            recent("loose", "claude", null),
        )
        val workspaces = listOf(RecentWorkspace("/Users/me/dev/empty", "empty", "codex"))
        val groups = ProjectGroupRules.build(threads, recents, workspaces, unreadDoneIds = setOf("codex", "docs"))
        assertEquals(listOf("site", "nocap", "docs", "", "empty"), groups.map { it.name })
        assertEquals(listOf(AgentInboxStatus.NeedsYou, AgentInboxStatus.Working, AgentInboxStatus.DoneUnread, AgentInboxStatus.Idle,
            AgentInboxStatus.Idle), groups.map { it.status })

        val merged = groups[1]
        assertEquals(app, merged.cwd)
        assertEquals(setOf(Provider.Codex, Provider.Claude, Provider.Antigravity), merged.providers)
        assertEquals(setOf("codex", "claude"), ids(merged.liveThreads).toSet())
        assertEquals(listOf("agy"), merged.recentSessions.map { it.id })

        val docs = groups[2]
        assertEquals(listOf("docs"), ids(docs.liveThreads))
        assertTrue(docs.recentSessions.isEmpty())
        // Chats with no folder share one unnamed group, and a workspace with no chats is still a project.
        assertNull(groups[3].cwd)
        assertEquals(listOf("loose"), groups[3].recentSessions.map { it.id })
        assertEquals("/Users/me/dev/empty", groups[4].cwd)
        assertTrue(groups[4].liveThreads.isEmpty() && groups[4].recentSessions.isEmpty())

        // Without the unread mark the docs project is idle; a provider filter keeps only that provider's chats.
        assertEquals(AgentInboxStatus.Idle, ProjectGroupRules.build(threads, recents, workspaces, emptySet()).first { it.name == "docs" }.status)
        val claudeOnly = ProjectGroupRules.build(threads, recents, workspaces, emptySet(), providerFilter = Provider.Claude)
        assertEquals(listOf("site", "nocap", ""), claudeOnly.map { it.name })
        assertEquals(setOf(Provider.Claude), claudeOnly[1].providers)
        assertEquals(listOf("nocap"), ProjectGroupRules.build(threads, recents, workspaces, emptySet(), query = "fix-login").map { it.name })
    }

    @Test fun removingTheWorktreeFolderCannotSilentlyStartAnOrdinaryChat() {
        val form = CreateDialogState(null, false, null)
        assertTrue(form.folderRequired("   ", true))
        assertFalse(form.folderRequired("", false))
        assertFalse(form.folderRequired("/repo", true))
    }

    @Test fun createThreadCarriesTheWorktreeRequestOnlyWhenAsked() {
        assertWire("""{"op":"create_thread","command_id":"w","provider":"codex","cwd":"/work/app","create_worktree":true}""",
            WsClientMsg.CreateThread("w", Provider.Codex, "/work/app", createWorktree = true))
        assertWire("""{"op":"create_thread","command_id":"w2","provider":"claude","cwd":"/work/app","create_worktree":true,
            "initial_prompt":"시작","settings":{"provider":"claude","permission_mode":"plan"}}""",
            WsClientMsg.CreateThread("w2", Provider.Claude, "/work/app", createWorktree = true,
                settings = ProviderSettings.Claude(permissionMode = "plan"), initialPrompt = "시작"))
        assertFalse(WsClientMsg.CreateThread("w3", Provider.Codex, "/work/app").toWireJson().contains("create_worktree"))
        assertFalse(WireJson.decodeFromString<WsClientMsg>("""{"op":"create_thread","command_id":"w4","provider":"codex"}""")
            .let { it as WsClientMsg.CreateThread }.createWorktree)
    }

    @Test fun finishedTurnsAreUnreadUntilTheirChatIsOpened() {
        val running = listOf(live("a", Provider.Codex, status = "running"), live("b", Provider.Claude, status = "running"),
            live("c", Provider.Antigravity))
        val finished = listOf(live("a", Provider.Codex), live("b", Provider.Claude), live("c", Provider.Antigravity))
        // The chat on screen is read as it finishes; an idle thread that stays idle is not news.
        assertEquals(setOf("a"), UnreadRules.advance(emptySet(), running, finished, openThreadId = "b"))
        assertEquals(setOf("a", "b"), UnreadRules.advance(emptySet(), running, finished, openThreadId = null))
        // Still running, waiting on an approval, or new to the list: nothing finished.
        assertTrue(UnreadRules.advance(emptySet(), running, running, null).isEmpty())
        assertTrue(UnreadRules.advance(emptySet(), running, listOf(live("a", Provider.Codex, status = "needs_approval")), null).isEmpty())
        assertTrue(UnreadRules.advance(emptySet(), emptyList(), finished, null).isEmpty())
        // Marks last until the chat is opened or closed on the Mac.
        val marks = setOf("a", "b")
        assertSame(marks, UnreadRules.advance(marks, finished, finished, null))
        assertEquals(setOf("b"), UnreadRules.advance(marks, finished, finished, openThreadId = "a"))
        assertEquals(setOf("a"), UnreadRules.advance(marks, finished, finished.take(1), null))
    }

    private fun approval(id: String) = ApprovalRequest(id, "thread", provider = Provider.Claude, kind = "user_input",
        title = id, revision = 1uL, createdAt = time)

    @Test fun onlyDecliningAClaudePlanSendsOptionalFeedback() {
        val request = approval("plan").copy(toolName = "ExitPlanMode")
        assertEquals(mapOf("feedback" to listOf("Keep the tests")), request.wireAnswers("decline", emptyMap(), " Keep the tests "))
        assertNull(request.wireAnswers("decline", emptyMap(), "  "))
        assertNull(request.wireAnswers("accept", emptyMap(), "Keep the tests"))
        assertNull(request.wireAnswers("cancel", emptyMap(), "Keep the tests"))
        assertNull(request.copy(toolName = "Edit").wireAnswers("decline", emptyMap(), "Keep the tests"))
        assertNull(request.copy(provider = Provider.Codex).wireAnswers("decline", emptyMap(), "Keep the tests"))
    }

    @Test fun approvalSuccessRequiresAnotherExplicitSelectionEvenWhenTheIndexIsLate() {
        val first = approval("a")
        val next = approval("b")
        val ok = CommandAckState("cmd", true)
        for (pending in listOf(listOf(first, next), listOf(next))) {
            for (selected in listOf(null, first.approvalId)) {
                val choices = ApprovalChoices(pending, selected, first, ok)
                assertNull(choices.request)
                assertEquals(listOf(next), choices.remaining)
            }
            assertEquals(next, ApprovalChoices(pending, next.approvalId, first, ok).request)
        }
    }

    @Test fun expiredApprovalErrorsStayVisibleAlongsideTheLiveRequests() {
        val stale = approval("stale")
        val current = approval("valid")
        val refused = CommandAckState("cmd", false, "approval_expired")
        val choices = ApprovalChoices(listOf(current), stale.approvalId, stale, refused)
        assertEquals(current, choices.request)
        assertEquals(stale, choices.rejected)
        assertEquals(listOf(current), choices.remaining)
        val none = ApprovalChoices(emptyList(), null, stale, refused)
        assertNull(none.request)
        assertEquals(stale, none.rejected)
        assertNull(ApprovalChoices(listOf(current), "missing-link-target", null, null).request)
    }

    @Test fun claudeChoiceLabelsReachTheWireVerbatimAndFreeTextIsTrimmed() {
        val choice = UserInputQuestion("q", "", "", options = listOf(UserInputOption(" 가 "), UserInputOption("가")))
        val labels = choice.options.map { it.label }
        assertEquals(labels, choice.wireAnswers(labels))
        val text = choice.copy(options = emptyList())
        assertEquals(listOf("가"), text.wireAnswers(listOf(" 가 ", "   ")))
        val sent = WsClientMsg.ResolveApproval("c", "a", ApprovalResolution("accept", mapOf("q" to choice.wireAnswers(labels))))
        assertEquals(labels, (WireJson.decodeFromString<WsClientMsg>(sent.toWireJson()) as WsClientMsg.ResolveApproval).resolution.answers?.get("q"))
    }

    @Test fun newChatFormLocksDuringSubmissionAndShowsAnImmediateLocalRefusal() {
        val refused = CommandAckState("attempt", false, "That message is too large to send.")
        assertFalse(CreateDialogState("attempt", true, null).editable)
        val local = CreateDialogState("attempt", false, refused)
        assertTrue(local.editable)
        assertEquals(refused, local.result)
        val success = CommandAckState("other", true)
        assertNull(CreateDialogState("attempt", false, success).result)
        assertFalse(CreateDialogState("other", false, success).editable)
    }

    @Test fun workspacePickerMatchesBothHangulFormsAndKeepsTheMacPath() {
        val nfc = "/work/프로젝트"
        val raw = java.text.Normalizer.normalize(nfc, java.text.Normalizer.Form.NFD)
        val mac = RecentWorkspace(raw, "Work", "claude")
        val merged = WorkspaceRules.merge(listOf(mac), listOf(live("t", Provider.Claude, cwd = nfc)),
            listOf(recent("r", "codex", nfc)))
        assertEquals(2, merged.size)
        assertEquals(raw, WorkspaceRules.forProvider(merged, Provider.Claude).single().path)
        assertEquals(nfc, WorkspaceRules.forProvider(merged, Provider.Codex).single().path)
        assertTrue(WorkspaceRules.matches(mac, "프로"))
        assertTrue(WorkspaceRules.matches(RecentWorkspace("/other", "프로젝트", "codex"), raw.substringAfterLast('/')))
    }

    @Test fun identicallyNamedRepositoriesKeepSeparateLaunchPathsAndProviderScopedArchives() {
        val first = "/client-a/app"
        val second = "/client-b/app"
        val live = live("id", Provider.Codex, cwd = "$first/.nocap-worktrees/branch", resume = "r-id")
        val sharedArchive = recent("id", "claude", first)
        val groups = ProjectGroupRules.build(listOf(live), listOf(sharedArchive, recent("id", "codex", first)),
            listOf(RecentWorkspace(second, "app", "codex")), emptySet())
        assertEquals(setOf(first, second), groups.map { it.cwd }.toSet())
        assertEquals(2, groups.distinctBy { it.key }.size)
        assertTrue(groups.single { it.cwd == first }.name.contains("client-a"))
        assertTrue(groups.single { it.cwd == second }.name.contains("client-b"))
        assertEquals(listOf(sharedArchive), groups.single { it.cwd == first }.recentSessions)
        val composed = "/work/프로젝트"
        val raw = java.text.Normalizer.normalize(composed, java.text.Normalizer.Form.NFD)
        val project = ProjectGroupRules.build(listOf(live.copy(cwd = "$raw/.nocap-worktrees/branch")), emptyList(),
            listOf(RecentWorkspace(composed, "Project", "codex")), emptySet()).single()
        assertEquals(raw, project.cwd)
        assertEquals("Project", project.name)
    }

    @Test fun threadLinksUseExtrasOrOneEncodedPathSegmentAndWaitForTheMatchingSnapshot() {
        val target = ThreadLink("thread", "b")
        assertEquals(target, ThreadLink.parse("thread", "b", null))
        assertEquals(target, ThreadLink.parse(null, "b", "nocap://thread/thread"))
        assertEquals(ThreadLink("a b"), ThreadLink.parse(null, null, "nocap://thread/a%20b"))
        for (url in listOf("nocap://pair?code=x", "nocap://thread/", "nocap://thread/a/b", "https://thread/a")) {
            assertNull(ThreadLink.parse(null, null, url))
        }
        val head = live("thread", Provider.Claude, approvals = 2uL)
        val pending = listOf(approval("a"), approval("b"))
        val snapshot = ThreadSnapshot(head, pendingApprovals = pending, epoch = head.epoch, seq = head.lastSeq)
        val cold = MobileUiState(threads = listOf(head), selectedThreadId = "thread")
        assertNull(target.readySnapshot(cold))
        val warm = cold.copy(activeSnapshot = snapshot)
        assertNull(target.readySnapshot(warm.copy(selectedThreadId = "other")))
        assertNull(target.readySnapshot(warm.copy(activeSnapshot = snapshot.copy(seq = 0uL))))
        assertNull(target.readySnapshot(warm.copy(activeSnapshot = snapshot.copy(pendingApprovals = pending.take(1)))))
        assertSame(snapshot, target.readySnapshot(warm))
        assertEquals("b", ApprovalChoices(snapshot.pendingApprovals, target.approvalId, null, null).request?.approvalId)
        assertSame(snapshot, ThreadLink("thread").readySnapshot(warm))
        assertNull(ThreadLink("thread").readySnapshot(warm.copy(activeSnapshot = snapshot.copy(pendingApprovals = emptyList()))))
    }

    @Test fun createAcknowledgementsCanNavigateOnlyFromTheCurrentRequest() {
        val nav = CreateNavigation()
        val old = CommandAckState("old", true, threadId = "created")
        nav.commandId = "old"
        nav.commandId = null // dismiss or choose another chat
        assertFalse(nav.consume(old))
        nav.commandId = "new"
        assertFalse(nav.consume(old))
        val resumed = CommandAckState("new", false, "thread_already_open")
        assertTrue(nav.consume(resumed))
        assertFalse(nav.consume(resumed))
    }

    @Test fun idleCompletionsSurviveProcessRecreationUntilReadAndRespectEpochAndPairing() {
        val thread = live("t", Provider.Codex)
        assertNotEquals(UnreadRules.preferencesName("https://one.invalid", "device"),
            UnreadRules.preferencesName("https://two.invalid", "device"))
        assertNotEquals(UnreadRules.preferencesName("https://one.invalid", "device"),
            UnreadRules.preferencesName("https://one.invalid", "new-device"))
        val first = thread.copy(lastCompletedSeq = 4uL)
        val finished = first.copy(lastCompletedSeq = 9uL)
        val saved = mutableMapOf<String, ULong>()
        fun afterRestart(head: HarnessThreadSummary, positions: MutableMap<String, ULong>, open: String? = null) =
            UnreadRules.advance(emptySet(), emptyList(), listOf(head), open, positions::get) { key, seq -> positions[key] = seq }
        assertTrue(afterRestart(first, saved).isEmpty())
        assertEquals(setOf("t"), afterRestart(finished, saved))
        assertEquals(setOf("t"), afterRestart(finished, saved.toMutableMap()))
        assertTrue(afterRestart(finished, mutableMapOf()).isEmpty()) // another pairing
        assertTrue(afterRestart(finished, saved, "t").isEmpty())
        assertTrue(afterRestart(finished, saved.toMutableMap()).isEmpty())
        assertTrue(afterRestart(thread.copy(epoch = "b"), saved).isEmpty())
        assertEquals(setOf("t"), afterRestart(thread.copy(epoch = "b", lastCompletedSeq = 1uL), saved))
    }

    @Test fun recentPreviewMeetsLightModeContrastAndRepairRequiresAnEndpointDiagnosis() {
        assertEquals(1f, Day.recentChatPreviewColor.alpha, 0f)
        assertTrue(contrastRatio(Day.recentChatPreviewColor, Day.surface) >= 4.5)
        assertTrue(DrawerRules.needsRepair(ConnectionStatus("repair_required")))
        assertTrue(DrawerRules.needsRepair(ConnectionStatus("error", message = "endpoint_gone")))
        assertFalse(DrawerRules.needsRepair(ConnectionStatus("error", message = "tls_verification_failed")))
        assertFalse(DrawerRules.needsRepair(ConnectionStatus("reconnecting", attempt = 100u)))
    }

    @Test fun theInboxIsTheFirstScreen() {
        val launch = SessionUi()
        assertTrue(launch.homeVisible)
        assertTrue(launch.unreadDoneIds.isEmpty())
        assertNull(launch.previewSource)
    }

    @Test fun remoteRecentSessionDecodesLiveActivityAndAcceptsLegacyPayloads() {
        val active = WireJson.decodeFromString<RemoteRecentSession>("""{
            "id":"recent","provider":"antigravity","title":"Mac chat","resume_id":"native-recent",
            "status":"active","live_activity":"Checking files","updated_at":"$time"
        }""")
        assertEquals("active", active.status)
        assertTrue(active.isActive)
        assertEquals("Checking files", active.liveActivity)
        assertEquals(time, active.updatedAt)

        val legacy = WireJson.decodeFromString<RemoteRecentSession>("""{
            "id":"recent","provider":"antigravity","title":"Mac chat","resume_id":"native-recent"
        }""")
        assertFalse(legacy.isActive)
        assertNull(legacy.liveActivity)
        assertNull(legacy.updatedAt)
    }

    @Test fun remoteSessionTranscriptDecodesLiveActivityAndAcceptsLegacyPayloads() {
        val active = WireJson.decodeFromString<RemoteSessionTranscript>("""{
            "id":"transcript","provider":"claude","title":"Mac chat",
            "status":"active","live_activity":"Running tests","updated_at":"$time"
        }""")
        assertEquals("active", active.status)
        assertTrue(active.isActive)
        assertEquals("Running tests", active.liveActivity)
        assertEquals(time, active.updatedAt)

        val legacy = WireJson.decodeFromString<RemoteSessionTranscript>("""{
            "id":"transcript","provider":"claude","title":"Mac chat"
        }""")
        assertFalse(legacy.isActive)
        assertNull(legacy.liveActivity)
        assertNull(legacy.updatedAt)

        val completed = WireJson.decodeFromString<RemoteSessionTranscript>("""{
            "id":"transcript","provider":"antigravity","title":"Mac chat",
            "status":"active","turn_completed":true,"revision":42,
            "latest_plan":[{"step":"Verify","status":"completed"}]
        }""")
        assertFalse(completed.isActive)
        assertEquals(42uL, completed.revision)
        assertEquals(1, completed.latestPlan.size)

        val ui = WireJson.decodeFromString<MobileUiState>("""{
            "version":5,"watched_session":{"id":"conv-1","provider":"antigravity","title":"AG","status":"recent","turn_completed":true,"revision":9}
        }""")
        assertEquals("conv-1", ui.watchedSession?.id)
        assertEquals(9uL, ui.watchedSession?.revision)
        assertFalse(ui.watchedSession?.isActive == true)
    }

    @Test fun inboxPromotesOnlyActiveSameProviderTwinsAndKeepsApprovalsFirst() {
        val byResume = live("harness", Provider.Claude, resume = "r-native")
        val byThread = live("native-thread", Provider.Antigravity)
        val awaitingApproval = live("approval", Provider.Claude, approvals = 1uL)
        val wrongProvider = live("wrong-provider", Provider.Codex)
        val archived = live("archived", Provider.Claude)
        val threads = listOf(byResume, byThread, awaitingApproval, wrongProvider, archived)
        val resumeTwin = recent("native", "claude", null).copy(status = "active")
        val threadTwin = recent("native-thread", "antigravity", null).copy(status = "active")
        val approvalTwin = recent("approval", "claude", null).copy(status = "active")
        val macActive = InboxRules.macActiveThreads(threads, listOf(
            resumeTwin, threadTwin, approvalTwin,
            recent("wrong-provider", "claude", null).copy(status = "active"),
            recent("archived", "claude", null),
        ))
        assertEquals(mapOf(byResume.threadId to resumeTwin, byThread.threadId to threadTwin,
            awaitingApproval.threadId to approvalTwin), macActive)

        assertEquals(AgentInboxStatus.Working, InboxRules.statusOf(byResume, emptySet(), macActive.keys))
        assertEquals(AgentInboxStatus.Working, InboxRules.statusOf(byThread, emptySet(), macActive.keys))
        assertEquals(AgentInboxStatus.NeedsYou, InboxRules.statusOf(awaitingApproval, emptySet(), macActive.keys))
        val sections = InboxRules.partition(threads, emptySet(), macActiveThreadIds = macActive.keys)
        assertEquals(listOf(awaitingApproval), sections.needsYou)
        assertEquals(setOf(byResume.threadId, byThread.threadId), ids(sections.working).toSet())
        assertTrue(sections.doneUnread.isEmpty())
        assertEquals(setOf(wrongProvider.threadId, archived.threadId), ids(sections.idleLive).toSet())
    }

    @Test fun macOnlyActiveSessionMakesItsProjectWorkAndSortAheadOfNewerIdleProjects() {
        val active = recent("mac", "antigravity", "/work/active", resumable = false)
            .copy(status = "active", liveActivity = "Indexing sources")
        val newerIdle = recent("idle", "claude", "/work/idle").copy(updatedAt = time)
        val groups = ProjectGroupRules.build(emptyList(), listOf(newerIdle, active), emptyList(), emptySet())

        assertEquals(listOf("/work/active", "/work/idle"), groups.map { it.cwd })
        assertEquals(listOf(AgentInboxStatus.Working, AgentInboxStatus.Idle), groups.map { it.status })
        val working = groups.first()
        assertEquals(1, working.workingCount)
        assertEquals(Provider.Antigravity, working.activeProvider)
        assertTrue(working.activeHeadline.orEmpty().contains("Indexing sources"))
        assertTrue(working.liveThreads.isEmpty())
        assertEquals(listOf(active), working.recentSessions)
    }

    @Test fun projectCountsAnIdleHarnessThreadWithAnActiveMacTwinOnce() {
        val cwd = "/work/app"
        val thread = live("harness", Provider.Claude, cwd = cwd, resume = "r-twin")
        val twin = recent("twin", "claude", cwd).copy(status = "active", liveActivity = "Running tests")
        val group = ProjectGroupRules.build(listOf(thread), listOf(twin), emptyList(), emptySet()).single()

        assertEquals(AgentInboxStatus.Working, group.status)
        assertEquals(1, group.workingCount)
        assertEquals(mapOf(thread.threadId to twin), group.macActiveByThreadId)
        assertEquals(listOf(thread), group.liveThreads)
        assertTrue(group.recentSessions.isEmpty())
    }

    @Test fun macLivenessAndActivityFollowTheNewestRevisionWithTranscriptWinningTies() {
        val row = recent("chat", "codex", null).copy(status = "active", liveActivity = "list step")
        val transcript = RemoteSessionTranscript("chat", Provider.Codex, "Chat", status = "active", liveActivity = "watched step")
        assertFalse(resolveMacLiveness(null, null))
        assertTrue(resolveMacLiveness(row, null))
        assertTrue(resolveMacLiveness(null, transcript))
        for (rowRevision in listOf(1uL, 2uL)) for (transcriptRevision in listOf(1uL, 2uL)) {
            for (rowDone in listOf(false, true)) for (transcriptDone in listOf(false, true)) {
                val r = row.copy(revision = rowRevision, turnCompleted = rowDone)
                val t = transcript.copy(revision = transcriptRevision, turnCompleted = transcriptDone)
                val useRow = rowRevision > transcriptRevision
                assertEquals(if (useRow) !rowDone else !transcriptDone, resolveMacLiveness(r, t))
                assertEquals(if (useRow) r.liveActivity else t.liveActivity, resolveMacActivity(r, t))
            }
        }
    }

    @Test fun legacyMacCompletionRequiresAnEqualOrNewerListTimestamp() {
        val row = recent("chat", "codex", null).copy(status = "active", turnCompleted = true, updatedAt = time)
        val transcript = RemoteSessionTranscript("chat", Provider.Codex, "Chat", status = "active", updatedAt = time,
            liveActivity = "old step")
        for ((rowRev, transcriptRev) in listOf(0uL to 0uL, 1uL to 0uL, 0uL to 1uL)) {
            val r = row.copy(revision = rowRev)
            val t = transcript.copy(revision = transcriptRev)
            assertFalse(resolveMacLiveness(r, t))
            assertNull(resolveMacActivity(r, t))
            assertFalse(resolveMacLiveness(r.copy(updatedAt = "2026-12-06T00:00:00Z"), t))
            assertTrue(resolveMacLiveness(r.copy(updatedAt = "2026-12-04T00:00:00Z"), t))
            assertFalse(resolveMacLiveness(r.copy(turnCompleted = false), t.copy(turnCompleted = true)))
        }
    }

    @Test fun endedWatchHandsEqualRevisionOverToHttp() {
        val ws = RemoteSessionTranscript("s", Provider.Codex, "Chat", status = "active", revision = 7uL)
        val http = ws.copy(turnCompleted = true)
        assertSame(ws, freshestMacTranscript(ws, http, watchEnded = false))
        assertSame(http, freshestMacTranscript(ws, http, watchEnded = true))
        assertSame(ws, freshestMacTranscript(ws, http.copy(revision = 6uL), watchEnded = true))
        assertSame(http, freshestMacTranscript(ws.copy(revision = 6uL), http, watchEnded = false))
    }

    @Test fun readsWatchTerminationRunAndListRevisionWithLegacyDefaults() {
        val ui = WireJson.decodeFromString<MobileUiState>("""{
            "watched_session_ended":true,
            "recent_sessions":[{"id":"s","provider":"codex","title":"Chat","resume_id":"s","revision":31}],
            "watched_session":{"id":"s","provider":"codex","title":"Chat","active_run":true}
        }""")
        assertTrue(ui.watchedSessionEnded)
        assertEquals(31uL, ui.recentSessions.single().revision)
        assertTrue(ui.watchedSession!!.activeRun)
        assertFalse(WireJson.decodeFromString<MobileUiState>("{}").watchedSessionEnded)
        assertEquals(0uL, recent("s", "codex", null).revision)
        assertFalse(RemoteSessionTranscript("s", Provider.Codex, "Chat").activeRun)
    }

    @Test fun explicitIdleAndErrorIgnoreDanglingTurnIds() {
        for (status in listOf("idle", "error")) {
            val thread = live("thread", Provider.Codex, status = status, turn = "old")
            assertEquals(AgentInboxStatus.Idle, InboxRules.statusOf(thread, emptySet()))
            assertEquals(AgentInboxStatus.DoneUnread, InboxRules.statusOf(thread, setOf("thread")))
        }
    }

    @Test fun previewOwnsTheWatchUntilClosedAndHomeReleasesIt() {
        val linked = MacSessionWatch(Provider.Codex, "native", "thread", "epoch")
        val chat = SessionUi(homeVisible = false, syncedMacKey = linked)
        val preview = chat.copy(previewSource = recent("preview", "claude", null))
        val remapped = preview.copy(syncedMacKey = linked.copy(sessionId = "other", epoch = "next"))
        assertEquals(linked, chat.desiredWatch)
        assertEquals(MacSessionWatch(Provider.Claude, "preview"), preview.desiredWatch)
        assertEquals(preview.desiredWatch, remapped.desiredWatch)
        assertEquals(remapped.syncedMacKey, remapped.copy(previewSource = null).desiredWatch)
        assertNull(preview.copy(homeVisible = true).desiredWatch)
    }

    @Test fun macHistoryAppendsLaterTurnsEvenWhenTheAnchorReplyRepeats() {
        val thread = live("thread", Provider.Codex)
        val macItems = (1..3).flatMap { n -> listOf(
            chatItem("u$n", "user", "message", text = "Prompt $n"),
            chatItem("a$n", "assistant", "message", text = "OK"),
        ) }
        val mac = RemoteSessionTranscript("native", Provider.Codex, "Chat", items = macItems, updatedAt = "2026-12-06T00:00:00Z")
        for (count in listOf(2, 4)) {
            val local = macItems.take(count).map { it.copy(id = "local:" + it.id) }
            val snapshot = ThreadSnapshot(thread, items = local, epoch = thread.epoch, seq = thread.lastSeq)
            val merged = snapshot.withMacHistory(mac)
            assertEquals(local, merged.items.take(count))
            assertEquals(macItems.map { it.text }, merged.items.map { it.text })
            val unmatched = snapshot.copy(items = listOf(local.last().copy(text = "Different reply")))
            assertEquals(macItems, unmatched.withMacHistory(mac).items)
        }
    }

    @Test fun lockedCodexForkUsesReadableHistoryAndNeverResumesOrSends() {
        val parent = live("live", Provider.Codex, cwd = "/project", resume = "locked")
        val archive = recent("saved", "codex", "/project")
        for ((source, request) in listOf(
            "live" to parent.branchMessage("a", false),
            "saved" to archive.writerBranch("b", false),
        )) {
            assertEquals(ContinueFrom(Provider.Codex, source), request.continueFrom)
            assertEquals(Provider.Codex, request.provider)
            assertEquals("/project", request.cwd)
            assertNull(request.resumeId)
            assertNull(request.initialPrompt)
            assertFalse(request.createWorktree)
            assertFalse(request.toWireJson().contains("danger-full-access"))
        }
    }

    @Test fun recognizesCodexActiveWriterConflicts() {
        assertTrue(isCodexActiveWriterError("thread 01a27000-0000-7000-8000-000000000001 already has an active writer"))
        assertTrue(isCodexActiveWriterError("thread 01a27 already has active writer"))
        assertEquals(R.string.codex_writer_locked, com.nocap.mobile.ui.ErrorRules.resId("thread 01a27 already has an active writer"))
        assertTrue(isCodexActiveWriterError("thread-store conflict: busy"))
        assertTrue(isCodexActiveWriterError("CODEX_ACTIVE_WRITER: open in Desktop"))
        assertFalse(isCodexActiveWriterError("thread_already_open"))
        assertFalse(isCodexActiveWriterError("network timeout"))
        assertFalse(isCodexActiveWriterError(null))
    }

    @Test
    fun aTabWithACountTakesRoomFromShortTabsInsteadOfCuttingItsLabel() {
        // Inbox, Projects with a count, Quotas, Bots
        val needs = listOf(70, 101, 48, 48)
        assertEquals(listOf(90, 90, 90, 90), TabWidthRules.widths(listOf(48, 58, 48, 48), 360, slack = 8))
        assertEquals(listOf(84, 109, 84, 83), TabWidthRules.widths(needs, 360, slack = 8))
        assertEquals("no room for slack", listOf(70, 101, 60, 59), TabWidthRules.widths(needs, 290, slack = 8))
        assertEquals("too narrow for all", listOf(52, 75, 35, 35), TabWidthRules.widths(needs, 200, slack = 8))
        for (space in 0..700) {
            val widths = TabWidthRules.widths(needs, space, slack = 8)
            if (space < needs.sum()) assertTrue("$space", widths.sum() <= space)
            else assertTrue("$space", widths.sum() == space && widths.zip(needs).all { (width, need) -> width >= need })
        }
        assertEquals(emptyList<Int>(), TabWidthRules.widths(emptyList(), 100, slack = 8))
    }
}

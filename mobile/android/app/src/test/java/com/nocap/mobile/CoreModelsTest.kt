package com.nocap.mobile

import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.ComposerRules
import com.nocap.mobile.ui.DeviceNames
import com.nocap.mobile.ui.DiffLine
import com.nocap.mobile.ui.DiffRules
import com.nocap.mobile.ui.ErrorRules
import com.nocap.mobile.ui.IdentityMask
import com.nocap.mobile.ui.Markdown
import com.nocap.mobile.ui.MdAlign
import com.nocap.mobile.ui.MdBlock
import com.nocap.mobile.ui.MdInline
import com.nocap.mobile.ui.ProseRuns
import com.nocap.mobile.ui.RateLimitRules
import com.nocap.mobile.ui.SessionUi
import com.nocap.mobile.ui.SettingsRules
import com.nocap.mobile.ui.StepStyle
import com.nocap.mobile.ui.ToolCallRules
import com.nocap.mobile.ui.ToolView
import com.nocap.mobile.ui.TranscriptRules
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
    @Test fun parsesEncodedPairingLinkExactlyOnce() {
        val invite = PairingUriParser.parse("nocap://pair?v=1&endpoint=https%3A%2F%2Fmac.ts.net%2Fa%2520b%2F&code=a%2Bb")
        assertEquals("https://mac.ts.net/a%20b", invite.endpoint)
        assertEquals("a+b", invite.code)
        val ip = PairingUriParser.parse("nocap://pair?code=test&v=1&endpoint=http://100.127.255.255:4748")
        assertEquals("http://100.127.255.255:4748", ip.endpoint)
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
        assertEquals(listOf("/compact", "/init", "/review"), ComposerRules.slashSuggestions("/", commands))
        assertEquals(listOf("/compact"), ComposerRules.slashSuggestions("/co", commands))
        assertEquals(listOf("/init", "/review"), ComposerRules.slashSuggestions("/i", commands))
        assertEquals(listOf("/review"), ComposerRules.slashSuggestions("/RE", commands))
        for (draft in listOf("", "hello", "/compact now", " /co", "a/co", "/co\n"))
            assertEquals(draft, emptyList<String>(), ComposerRules.slashSuggestions(draft, commands))
        // Nothing left to suggest once the command is typed in full.
        assertEquals(emptyList<String>(), ComposerRules.slashSuggestions("/init", commands))
        assertEquals(emptyList<String>(), ComposerRules.slashSuggestions("/", emptyList()))
    }

    @Test fun steerRequiresAnActiveRunningCodexTurnAndCapability() {
        assertTrue(ComposerRules.canSteer(Provider.Codex, "running", "turn", true))
        for (status in listOf("idle", "needs_approval", "stopping", "error"))
            assertFalse(ComposerRules.canSteer(Provider.Codex, status, "turn", true))
        assertFalse(ComposerRules.canSteer(Provider.Codex, "running", null, true))
        assertFalse(ComposerRules.canSteer(Provider.Codex, "running", "turn", false))
        assertFalse(ComposerRules.canSteer(Provider.Claude, "running", "turn", true))
    }

    @Test fun pairingRecordPreservesIndependentGrantsAndReadsLegacyRecordsAsReadOnly() {
        val legacy = WireJson.decodeFromString<PairingRecord>(
            """{"endpoint":"https://mac.example","deviceId":"test","bearerToken":"fixture"}""")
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

    @Test fun providerChatSkinsAreDistinctAndHighContrastInLightAndDark() {
        val skins = Provider.entries.flatMap { provider -> listOf(false, true).map { providerChatSkin(provider, it) } }
        // Six palettes, six canvases: no two chats can be mistaken for each other on either theme.
        assertEquals(6, skins.map { it.canvas }.distinct().size)
        assertEquals(6, skins.map { it.userBubble }.distinct().size)
        assertEquals(6, skins.map { it.composerBorder }.distinct().size)
        for (skin in skins) {
            val name = "${skin.provider} dark=${skin.dark}"
            assertEquals(name, skin.dark, relativeLuminance(skin.canvas) < .18)
            assertEquals(name, skin.canvas, skin.topBar)
            // Body text clears WCAG AAA on every surface it sits on.
            for (surface in listOf(skin.canvas, skin.card, skin.composer, skin.sheet)) {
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

        // The signature colours and shapes of each app.
        val codex = providerChatSkin(Provider.Codex, false)
        val codexDark = providerChatSkin(Provider.Codex, true)
        assertEquals(Color.White, codex.canvas)
        assertEquals(Color(0xFF212121), codexDark.canvas)
        assertEquals(Color(0xFFF4F4F4), codex.userBubble)
        assertEquals(Color(0xFF2F2F2F), codexDark.userBubble)
        assertNull(codex.userBubbleBorder)
        assertTrue(codex.userAlignEnd)
        assertEquals(300.dp, codex.userMaxWidth)
        assertEquals(RoundedCornerShape(22.dp), codex.userShape)
        assertEquals(RoundedCornerShape(26.dp), codex.composerShape)
        assertEquals(Color(0xFF0D0D0D) to Color.White, codex.send to codex.onSend)
        assertEquals(Color.White to Color(0xFF0D0D0D), codexDark.send to codexDark.onSend)
        assertEquals(CircleShape, codex.sendShape)
        assertEquals(Color(0xFF171717), codex.code)
        assertEquals(StepStyle.Inline, codex.stepStyle)

        val claude = providerChatSkin(Provider.Claude, false)
        val claudeDark = providerChatSkin(Provider.Claude, true)
        assertEquals(Color(0xFFFAF9F5), claude.canvas)
        assertEquals(Color(0xFF262624), claudeDark.canvas)
        assertEquals(Color(0xFFE8E4D9), claude.divider)
        assertEquals(Color(0xFFF0EEE6), claude.userBubble)
        assertEquals(Color(0xFF1E1E1C), claudeDark.userBubble)
        assertFalse(claude.userAlignEnd)
        assertTrue(claude.userPrompt)
        assertEquals(Color(0xFFD97757), claude.send)
        assertEquals(Color(0xFFD97757), claudeDark.accent)
        assertEquals(RoundedCornerShape(12.dp), claude.sendShape)
        assertEquals(RoundedCornerShape(20.dp), claude.composerShape)
        assertEquals(FontFamily.Serif, claude.titleFont)
        assertEquals(FontFamily.Serif, claude.latinFont)
        assertEquals(StepStyle.Tree, claude.stepStyle)

        val antigravity = providerChatSkin(Provider.Antigravity, false)
        val antigravityDark = providerChatSkin(Provider.Antigravity, true)
        assertEquals(Color(0xFFF8FAFD), antigravity.canvas)
        assertEquals(Color(0xFF13161C), antigravityDark.canvas)
        assertEquals(Color(0xFFE8F0FE), antigravity.userBubble)
        assertEquals(Color(0xFF17305A), antigravity.userInk)
        assertEquals(Color(0xFF1E2B45), antigravityDark.userBubble)
        assertTrue(antigravity.userAlignEnd)
        assertEquals(RoundedCornerShape(topStart = 20.dp, topEnd = 6.dp, bottomEnd = 20.dp, bottomStart = 20.dp), antigravity.userShape)
        assertEquals(Color(0xFF1A73E8), antigravity.send)
        assertEquals(Color(0xFF4C8DF6), antigravityDark.send)
        assertEquals(CircleShape, antigravity.sendShape)
        assertEquals(RoundedCornerShape(22.dp), antigravity.composerShape)
        assertEquals(StepStyle.Card, antigravity.stepStyle)
        assertNull(antigravity.latinFont)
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

    @Test fun bookkeepingItemsNeverReachTheTranscript() {
        // What the Mac publishes for Claude's init, a Claude turn result and Antigravity's init.
        assertFalse(TranscriptRules.visible(chatItem("session:x", "system", "artifact", metadata = """{"type":"system","subtype":"init"}""")))
        assertFalse(TranscriptRules.visible(chatItem("result:t1", "system", "artifact", metadata = """{"type":"result"}""")))
        assertFalse(TranscriptRules.visible(chatItem("init", "system", "artifact")))
        // A system item is bookkeeping whatever it carries, and an artifact with nothing to read is an empty card.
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

    @Test fun everyWireErrorCodeHasASentence() {
        val expected = mapOf(
            "antigravity_desktop_only" to R.string.error_antigravity_desktop_only,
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
}

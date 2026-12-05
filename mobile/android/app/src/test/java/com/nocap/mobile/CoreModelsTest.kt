package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.ComposerRules
import com.nocap.mobile.ui.DeviceNames
import com.nocap.mobile.ui.DiffLine
import com.nocap.mobile.ui.DiffRules
import com.nocap.mobile.ui.IdentityMask
import com.nocap.mobile.ui.Markdown
import com.nocap.mobile.ui.MdAlign
import com.nocap.mobile.ui.MdBlock
import com.nocap.mobile.ui.MdInline
import com.nocap.mobile.ui.SessionUi
import com.nocap.mobile.ui.SettingsRules
import com.nocap.mobile.ui.plainText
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
}

package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.ComposerRules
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

    @Test fun tapToSendRequiresCommittedNonblankText() {
        assertFalse(ComposerRules.canSubmit("ㅎ", composing = true))
        assertTrue(ComposerRules.canSubmit("한", composing = false))
        assertFalse(ComposerRules.canSubmit(" ", composing = false))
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
                 "questions":[{"id":"q","header":"대상","question":"어디에?","is_secret":true,"options":[{"label":"작업 공간"}]}],
                 "options":[{"id":"accept","label":"Allow","style":"primary"}],"created_at":"$time"}],
               "latest_diff":"+hello","latest_plan":[{"step":"검토","status":"inProgress"}],
               "token_usage":{"input_tokens":3,"output_tokens":5,"total_tokens":8},
               "rate_limit":{"status":"allowed","window_label":"5h","utilization":0.4},"epoch":"a","seq":9},
             "last_command_ack":{"command_id":"cmd","ok":true,"error":null,"thread_id":"t","turn_id":null},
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
        assertEquals("작업 공간", snapshot.pendingApprovals.single().questions.single().options.single().label)
        assertEquals("+hello", snapshot.latestDiff)
        assertEquals(8uL, snapshot.tokenUsage!!.totalTokens)
        assertEquals("allowed", snapshot.rateLimit!!.status)
        assertEquals("cmd", state.lastCommandAck!!.commandId)
    }

    @Test fun readsEveryTaggedConnectionStatus() {
        for (status in listOf("disconnected", "connecting", "connected", "auth_revoked", "error", "reconnecting")) {
            val extras = when (status) {
                "error" -> ""","message":"TLS failed""""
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
        assertWire("""{"op":"send_turn","command_id":"3","thread_id":"t","prompt":"안녕","settings":{"provider":"antigravity","mode":"fast"}}""",
            WsClientMsg.SendTurn("3", "t", "안녕", ProviderSettings.Antigravity(mode = "fast")))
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
}

@file:OptIn(kotlinx.serialization.ExperimentalSerializationApi::class)

package com.nocap.mobile.core

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonClassDiscriminator

@Serializable
data class AttachmentRef(
    val path: String,
    val mime: String? = null,
)

@Serializable
@JsonClassDiscriminator("op")
sealed interface WsClientMsg {
    @Serializable @SerialName("create_thread")
    data class CreateThread(
        @SerialName("command_id") val commandId: String,
        val provider: Provider,
        val cwd: String? = null,
        @SerialName("resume_id") val resumeId: String? = null,
        @SerialName("continue_from") val continueFrom: ContinueFrom? = null,
        @SerialName("create_worktree") val createWorktree: Boolean = false,
        val settings: ProviderSettings? = null,
        @SerialName("initial_prompt") val initialPrompt: String? = null,
    ) : WsClientMsg

    @Serializable @SerialName("close_thread")
    data class CloseThread(
        @SerialName("command_id") val commandId: String,
        @SerialName("thread_id") val threadId: String,
    ) : WsClientMsg

    @Serializable @SerialName("close_empty_thread")
    data class CloseEmptyThread(
        @SerialName("command_id") val commandId: String,
        @SerialName("thread_id") val threadId: String,
        val epoch: String,
    ) : WsClientMsg

    @Serializable @SerialName("send_turn")
    data class SendTurn(
        @SerialName("command_id") val commandId: String,
        @SerialName("thread_id") val threadId: String,
        val prompt: String,
        val settings: ProviderSettings? = null,
        val attachments: List<AttachmentRef> = emptyList(),
    ) : WsClientMsg

    @Serializable @SerialName("steer_turn")
    data class SteerTurn(
        @SerialName("command_id") val commandId: String,
        @SerialName("thread_id") val threadId: String,
        @SerialName("expected_turn_id") val expectedTurnId: String,
        val prompt: String,
    ) : WsClientMsg

    @Serializable @SerialName("interrupt_turn")
    data class InterruptTurn(
        @SerialName("command_id") val commandId: String,
        @SerialName("thread_id") val threadId: String,
        @SerialName("turn_id") val turnId: String? = null,
    ) : WsClientMsg

    @Serializable @SerialName("update_settings")
    data class UpdateSettings(
        @SerialName("command_id") val commandId: String,
        @SerialName("thread_id") val threadId: String,
        val settings: ProviderSettings,
    ) : WsClientMsg

    @Serializable @SerialName("resolve_approval")
    data class ResolveApproval(
        @SerialName("command_id") val commandId: String,
        @SerialName("approval_id") val approvalId: String,
        val resolution: ApprovalResolution,
    ) : WsClientMsg
}

fun WsClientMsg.toWireJson(): String = WireJson.encodeToString<WsClientMsg>(this)

package com.nocap.mobile.ui

import com.nocap.mobile.core.CommandAckState

/** A 200 with no entry is not a refusal. An older Mac without the route can only supply its transcript. */
internal enum class ReceiptStatus {
    Checking, Accepted, Rejected, Unknown, Legacy;

    companion object {
        fun fromResponse(code: Int, status: String?) = when {
            code == 404 || code == 405 -> Legacy
            code != 200 -> Unknown
            status == "accepted" -> Accepted
            status == "rejected" -> Rejected
            else -> Unknown
        }
    }
}

internal class ReceiptCheck(val commandId: String, val status: ReceiptStatus)

/** No navigation or mutation of a newer command, even if the older request was still on the network. */
internal fun TrackedCommand.receiptResult(check: ReceiptCheck, rejection: String): TrackedCommand? {
    val turn = message.userTurn ?: return null
    if (!uncertain || check.commandId != id || check.status !in setOf(ReceiptStatus.Accepted, ReceiptStatus.Rejected)) return null
    val accepted = check.status == ReceiptStatus.Accepted
    return copy(ack = CommandAckState(id, accepted, rejection.takeUnless { accepted }, turn.threadId),
        uncertain = false, awaitingSnapshot = false)
}

package com.nocap.mobile.ui

import androidx.compose.runtime.MutableState
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import com.nocap.mobile.core.AttachmentRef
import com.nocap.mobile.core.WireJson
import com.nocap.mobile.core.WsClientMsg
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.decodeFromJsonElement

/** A message that has left the field, kept until the Mac says how it fared. */
@Serializable
internal data class SentDraft(
    /** As typed, which can differ from the prompt in [message]. */
    val text: String,
    val message: WsClientMsg,
    val attachments: List<PendingAttachment> = emptyList(),
    val sentAtMs: Long = 0L,
    val knownItemIds: Set<String> = emptySet(),
)

/** The last try at queueing [prompt] into a Mac session. The same text goes out again under the same id. */
@Serializable
internal data class QueueAttempt(val prompt: String, val commandId: String)

@Serializable
internal data class SavedDraft(
    val text: String = "",
    val attachments: List<PendingAttachment> = emptyList(),
    val sent: SentDraft? = null,
    val queued: QueueAttempt? = null,
    val updatedAtMs: Long = 0L,
) {
    val isEmpty get() = text.isEmpty() && attachments.isEmpty() && sent == null
}

/** What one chat has not sent yet: the state of its text field, the files on it, and the message on its way. */
@Stable
internal class Draft(initial: SavedDraft, private val onChange: () -> Unit) : MutableState<TextFieldValue> {
    private var entered by mutableStateOf(atEnd(initial.text))
    private var files by mutableStateOf(initial.attachments)
    private var updatedAtMs = initial.updatedAtMs
    var sent by mutableStateOf(initial.sent)
        private set
    private var queued = initial.queued
    var queueing by mutableStateOf(false)
        private set
    private var moveAfterQueue: Draft? = null
    /** A given-up message's text as it was put back, for as long as it still leads the field untouched. */
    private var restored: String? = null

    override var value: TextFieldValue
        get() = entered
        set(next) {
            // Moving the cursor or composing the same text leaves nothing new to save.
            val edited = next.text != entered.text
            entered = next
            if (!edited) return
            restored = restored?.takeIf { next.text == it || next.text.startsWith(it + "\n") }
            onChange()
        }

    override fun component1() = value
    override fun component2(): (TextFieldValue) -> Unit = { value = it }

    var text: String
        get() = entered.text
        set(next) { value = atEnd(next) }

    /** [text] as the state of a field that keeps its own cursor. */
    val plainText = object : MutableState<String> {
        override var value: String
            get() = text
            set(next) { text = next }

        override fun component1() = value
        override fun component2(): (String) -> Unit = { value = it }
    }

    var attachments: List<PendingAttachment>
        get() = files
        set(next) {
            if (next == files) return
            files = next
            onChange()
        }

    /** Changes the files on the field and those of the message on its way. */
    fun updateAttachments(change: (PendingAttachment) -> PendingAttachment) {
        attachments = attachments.map(change)
        val waiting = sent ?: return
        val next = waiting.copy(attachments = waiting.attachments.map(change))
        if (next != waiting) {
            sent = next
            onChange()
        }
    }

    /** [message] is on its way, so its text and files leave the field. */
    fun send(message: SentDraft) {
        sent = message
        restored = null
        files = files - message.attachments.toSet()
        text = ""
        onChange()
    }

    /** The message did not arrive: puts it back, above anything written since. */
    fun restoreSent() {
        val lost = sent ?: return
        sent = null
        if (lost.text.isNotEmpty()) {
            text = if (text.isBlank()) lost.text else lost.text + "\n" + text
            restored = lost.text
        }
        val kept = files.mapTo(HashSet()) { it.localId }
        files = lost.attachments.filter { it.localId !in kept } + files
        onChange()
    }

    fun refused(error: String?, sentFiles: List<AttachmentRef>, uploadAgain: String) {
        restoreSent()
        if (ErrorRules.head(error.orEmpty()) != "attachment_not_found") return
        // A late refusal can arrive after the message was put back. Only its original upload IDs have expired.
        attachments = files.map {
            if (it.toRef() in sentFiles) it.copy(uploading = false, remoteId = null, error = uploadAgain) else it
        }
    }

    /** The message arrived. If it had been given up on, and so put back, it must not go out a second time. */
    fun delivered(attachments: List<AttachmentRef>) {
        if (sent == null) {
            // Only the part that arrived goes, not what was written since.
            restored?.let { text = if (text == it) "" else text.removePrefix(it + "\n") }
            restored = null
            files = files.filterNot { it.toRef() in attachments }
        }
        sent = null
        onChange()
    }

    /** The id to queue [prompt] under: the last try's if its fate is unknown, so the Mac can tell it is the same message. */
    fun queueId(prompt: String, newId: () -> String): String {
        val attempt = queued?.takeIf { it.prompt == prompt } ?: QueueAttempt(prompt, newId()).also {
            queued = it
            onChange()
        }
        return attempt.commandId
    }

    /** A reopened preview shares the outstanding request, even if the user has changed the text. */
    fun beginQueue(prompt: String, newId: () -> String): String? {
        if (queueing) return null
        queueing = true
        return queueId(prompt, newId)
    }

    fun endQueue() {
        queueing = false
        moveAfterQueue?.let { moveTextTo(it) }
        moveAfterQueue = null
    }

    fun moveTextTo(target: Draft) {
        if (text.isBlank()) return
        if (queueing) {
            moveAfterQueue = target
            return
        }
        target.text = if (target.text.isEmpty()) text else target.text + "\n" + text
        text = ""
    }

    /** The Mac took [prompt] under [commandId]. A later prompt still waiting for its answer keeps its own id. */
    fun queueAccepted(prompt: String, commandId: String) {
        if (queued?.commandId == commandId) queued = null
        if (text.trim() == prompt) text = ""
        onChange()
    }

    fun touch(nowMs: Long) { updatedAtMs = nowMs }

    fun toSaved() = SavedDraft(text, files, sent, queued.takeIf { text.isNotEmpty() }, updatedAtMs)

    private companion object {
        fun atEnd(text: String) = TextFieldValue(text, TextRange(text.length))
    }
}

/**
 * Keeps unsent messages through a killed process, in one file only this app can read. It is held by the process, not
 * by a screen, and used on the main thread; reading and writing happen on [io].
 */
internal class DraftStore(
    private val file: File,
    private val scope: CoroutineScope,
    private val io: CoroutineDispatcher = Dispatchers.IO,
    private val now: () -> Long = System::currentTimeMillis,
) {
    private val drafts = HashMap<String, Draft>()
    private val loading = Mutex()
    var loaded = false
        private set
    private var version = 0L
    private var nextWrite: Job? = null
    private val writing = Any()
    @Volatile private var writtenVersion = 0L

    val all: Map<String, Draft> get() = drafts

    operator fun get(key: String): Draft = drafts.getOrPut(key) { open(SavedDraft()) }

    fun moveText(from: String, to: String) {
        val source = drafts[from] ?: return
        if (from == to || source.text.isEmpty()) return
        source.moveTextTo(this[to])
    }

    /** Nothing is written before this has run, so a draft on disk is never lost to an empty one. True if it read the file. */
    suspend fun load(): Boolean = loading.withLock {
        if (loaded) return false
        for ((key, saved) in withContext(io) { read() }) drafts[key] = open(saved)
        loaded = true
        true
    }

    /** Drops the drafts of chats that [keep] does not know. */
    fun retain(keep: (String) -> Boolean) {
        if (drafts.keys.retainAll { keep(it) }) changed()
    }

    fun clear() {
        drafts.clear()
        loaded = true
        changed()
        save()
    }

    /** Writes the latest state now, rather than with the next batch. */
    fun save(): Job {
        val at = version
        val snapshot = drafts.mapValues { it.value.toSaved() }.filterValues { !it.isEmpty }
        return scope.launch(io) { write(snapshot, at) }
    }

    /** Saves what is not on disk yet before the process may be stopped, waiting no longer than [maxWaitMs]. */
    fun flush(maxWaitMs: Long) {
        if (!loaded || version == writtenVersion) return
        val done = CountDownLatch(1)
        save().invokeOnCompletion { done.countDown() }
        done.await(maxWaitMs, TimeUnit.MILLISECONDS)
    }

    private fun open(saved: SavedDraft): Draft {
        lateinit var draft: Draft
        draft = Draft(saved) {
            draft.touch(now())
            changed()
        }
        return draft
    }

    private fun changed() {
        if (!loaded) return
        version++
        if (nextWrite?.isActive == true) return
        nextWrite = scope.launch {
            delay(WRITE_DELAY_MS)
            nextWrite = null
            if (version != writtenVersion) save()
        }
    }

    private fun read(): Map<String, SavedDraft> {
        val stored = try {
            WireJson.decodeFromString<Map<String, JsonElement>>(file.readText())
        } catch (_: IOException) {
            return emptyMap()
        } catch (_: IllegalArgumentException) {
            return emptyMap()
        }
        return stored.mapNotNull { (key, json) ->
            // One entry this version cannot read does not take the others with it.
            runCatching { key to WireJson.decodeFromJsonElement<SavedDraft>(json) }.getOrNull()
        }.filter { (_, draft) -> now() - draft.updatedAtMs < MAX_AGE_MS }
            .sortedByDescending { (_, draft) -> draft.updatedAtMs }.take(MAX_DRAFTS).toMap()
    }

    private fun write(snapshot: Map<String, SavedDraft>, at: Long) = synchronized(writing) {
        // A later state may have been written while this one was waiting.
        if (at <= writtenVersion) return@synchronized
        try {
            val next = File(file.path + ".tmp")
            if (snapshot.isEmpty()) {
                // Including one an interrupted write left behind.
                for (old in listOf(next, file)) if (old.exists() && !old.delete()) throw IOException("Could not delete $old")
            } else {
                file.parentFile?.mkdirs()
                FileOutputStream(next).use {
                    it.write(WireJson.encodeToString(snapshot).toByteArray())
                    it.fd.sync()
                }
                if (!next.renameTo(file)) throw IOException("Could not replace $file")
            }
            writtenVersion = at
        } catch (_: IOException) {
            // Still in memory. The next change or flush tries again.
        }
    }

    companion object {
        const val WRITE_DELAY_MS = 1_000L
        const val MAX_DRAFTS = 100
        /** By then the chat is most likely gone from the Mac, and nothing would ever show the draft again. */
        const val MAX_AGE_MS = 30L * 24 * 60 * 60 * 1000
    }
}

package com.nocap.mobile.ui

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.nocap.mobile.R
import java.util.Locale

internal const val QUIET_RMS_DB = -2f

private const val VOICE_PREFS = "nocap_voice"
private const val VOICE_LANGUAGE_KEY = "voice_lang"
/** Long enough for the old recognizer to let go of the microphone, short enough to lose no speech. */
private const val RESTART_DELAY_MS = 180L
private const val MAX_SILENT_RESTARTS = 2
/** SpeechRecognizer.ERROR_LANGUAGE_NOT_SUPPORTED / ERROR_LANGUAGE_UNAVAILABLE (API 31+), named here for older SDKs. */
private const val ERROR_LANGUAGE_NOT_SUPPORTED = 12
private const val ERROR_LANGUAGE_UNAVAILABLE = 13
/** A busy or client error usually clears once the old engine lets go; retry this many times with backoff. */
private const val MAX_TRANSIENT_RETRIES = 2
/** One dictation never stays open longer than this; what was heard goes to the draft for review. */
private const val MAX_DICTATION_MS = 180_000L

/** Installing the optional Korean/English model opts Auto into local dictation. */
internal enum class VoiceLanguage(val tag: String?) {
    Auto(null), Korean("ko-KR"), English("en-US");

    fun useLocal(modelInstalled: Boolean) = modelInstalled && this != English
}

/** A local stop must drain its pending audio. Explicit Done overrides a pending language change. */
internal enum class LocalVoiceEnd {
    Review, ChangeLanguage, Done;

    fun resolve(needsReview: Boolean, overTime: Boolean, silent: Boolean) = when {
        needsReview || overTime -> Review
        // The user may switch to English before speaking. A silent Done cannot confirm earlier segments.
        silent && this == Done -> Review
        else -> this
    }
}

/** A late partial may buy one extension, but an early one must leave the original grace period intact. */
internal class VoiceStopDeadline(nowMs: Long, hasPartial: Boolean) {
    var atMs = nowMs + if (hasPartial) 260L else 450L
        private set
    private var extended = false

    fun extend(nowMs: Long): Boolean {
        val candidate = nowMs + 140L
        if (extended || candidate <= atMs) return false
        atMs = candidate
        extended = true
        return true
    }
}

internal class VoiceController(
    private val context: Context,
    private val requestPermission: () -> Unit,
    private val launchFallback: (Intent) -> Unit,
) {
    private val main = Handler(Looper.getMainLooper())
    // LocalContext can be a themed wrapper. Prefer the Activity for recognizer binding on One UI.
    private val recognizerContext = generateSequence(context) { (it as? ContextWrapper)?.baseContext }
        .firstOrNull { it is Activity } ?: context
    private val prefs = context.getSharedPreferences(VOICE_PREFS, Context.MODE_PRIVATE)
    var isListening by mutableStateOf(false)
        private set
    /** Everything heard in this dictation so far: the finished segments plus the one still being spoken. */
    var partialText by mutableStateOf("")
        private set
    var rmsDb by mutableFloatStateOf(QUIET_RMS_DB)
        private set
    var voiceError by mutableStateOf<String?>(null)
        private set

    private var languageState by mutableStateOf(
        prefs.getString(VOICE_LANGUAGE_KEY, null).let { saved -> VoiceLanguage.entries.firstOrNull { it.name == saved } }
            ?: VoiceLanguage.Auto)
    /** Remembered across launches. Changing it mid-dictation carries on in the new language. */
    var language: VoiceLanguage
        get() = languageState
        set(value) {
            if (value == languageState || disposed || finishing != null || localEnd == LocalVoiceEnd.Done) return
            val prevTag = resolvedLanguageTag(languageState)
            val nextTag = resolvedLanguageTag(value)
            languageState = value
            prefs.edit().putString(VOICE_LANGUAGE_KEY, value.name).apply()
            val nextLocal = shouldUseLocal()
            if (foreground) warmForLanguage(nextLocal)
            val session = request ?: return
            localRecording?.let { recording ->
                // Auto and Korean share the same model. Drain before handing the mic to Android.
                if (!nextLocal && localEnd != LocalVoiceEnd.ChangeLanguage) {
                    localEnd = LocalVoiceEnd.ChangeLanguage
                    recording.stop()
                }
                return
            }
            // Only the in-app recognizer can be restarted; the permission dialog and the external one run their course.
            if (recognizer == null && restartPending == null) return
            if (!nextLocal && prevTag.equals(nextTag, ignoreCase = true)) return
            keepSegment(session, session.currentPartial)
            scheduleRestart(session)
        }

    /** The Android recognizer follows the app's locale for [VoiceLanguage.Auto]. */
    private fun resolvedLanguageTag(lang: VoiceLanguage): String = lang.tag
        ?: (context.resources.configuration.locales[0]?.toLanguageTag() ?: Locale.getDefault().toLanguageTag())

    fun cycleLanguage() {
        language = VoiceLanguage.entries[(language.ordinal + 1) % VoiceLanguage.entries.size]
    }

    private var disposed = false
    private var foreground = false
    private var localRecording by mutableStateOf<KoAsrRecording?>(null)
    val usingKoAsr get() = localRecording != null
    private var localEnd = LocalVoiceEnd.Review
    private var localLimit: Runnable? = null

    private fun shouldUseLocal() = language.useLocal(KoAsrDecoder.installed(context))

    private fun warmForLanguage(local: Boolean) {
        if (local) KoAsrDecoder.prewarm(context.applicationContext) else KoAsrDecoder.releaseLater()
    }

    fun onForeground() {
        if (disposed) return
        foreground = true
        warmForLanguage(shouldUseLocal())
    }

    /**
     * One press of the microphone. The platform recognizer ends its session at the first pause,
     * so a dictation is a chain of sessions whose results are joined here.
     */
    private class Dictation(var onResult: (String, Boolean) -> Unit, val biasHints: List<String>) {
        /** The segments already finalized by earlier recognizer sessions. */
        var accumulatedText = ""
        /** What the running recognizer session has heard so far. */
        var currentPartial = ""
        var stopDeadline: VoiceStopDeadline? = null
        /** Sessions in a row that heard nothing. */
        var silentRestarts = 0
        /** Busy/client errors in a row, retried with backoff before the dictation gives up. */
        var transientRetries = 0
        /** Set once an unsupported language has been swapped for [VoiceLanguage.Auto], so it happens only once. */
        var fellBackToAuto = false
        val startedAtMs: Long = SystemClock.elapsedRealtime()

        fun overTime() = SystemClock.elapsedRealtime() - startedAtMs >= MAX_DICTATION_MS

        fun transcript() = VoiceText.mergeTranscript(accumulatedText, currentPartial)
    }
    private var request by mutableStateOf<Dictation?>(null)
    val inputActive: Boolean get() = request != null
    private var recognizer: SpeechRecognizer? = null
    /** Bumped whenever a recognizer is created or released, so a late callback from an old one is ignored. */
    private var recognizerGeneration = 0
    private var permissionSession: Dictation? = null
    private var fallbackSession: Dictation? = null
    private var finishing: Runnable? = null
    /** The next recognizer session of a dictation that is still running. */
    private var restartPending: Runnable? = null

    fun startListening(onResult: (text: String, isFinal: Boolean) -> Unit) = startListening(emptyList(), onResult)

    /** [biasHints] are names the recognizer should favour, such as the open provider and its models. */
    fun startListening(biasHints: List<String> = emptyList(), onResult: (text: String, isFinal: Boolean) -> Unit) {
        if (disposed || inputActive || permissionSession != null || fallbackSession != null) return
        voiceError = null
        val session = Dictation(onResult, biasHints)
        request = session
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            beginRecognition(session)
        } else {
            permissionSession = session
            requestPermission()
        }
    }

    fun permissionResult(granted: Boolean) {
        val session = permissionSession
        permissionSession = null
        if (session == null || request !== session) return
        if (granted) beginRecognition(session) else inputFailed(R.string.voice_permission_denied)
    }

    private fun recognitionIntent(session: Dictation): Intent {
        val languageTag = resolvedLanguageTag(language)
        return Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH)
            .putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
            .putExtra(RecognizerIntent.EXTRA_LANGUAGE, languageTag)
            .putExtra(RecognizerIntent.EXTRA_LANGUAGE_PREFERENCE, languageTag)
            .putExtra(RecognizerIntent.EXTRA_ONLY_RETURN_LANGUAGE_PREFERENCE, false)
            .putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true)
            // Generous pauses: a thinking gap mid-sentence must not end the session.
            .putExtra(RecognizerIntent.EXTRA_SPEECH_INPUT_COMPLETE_SILENCE_LENGTH_MILLIS, 3500L)
            .putExtra(RecognizerIntent.EXTRA_SPEECH_INPUT_POSSIBLY_COMPLETE_SILENCE_LENGTH_MILLIS, 2500L)
            .putExtra(RecognizerIntent.EXTRA_SPEECH_INPUT_MINIMUM_LENGTH_MILLIS, 4000L)
            .putExtra(RecognizerIntent.EXTRA_MAX_RESULTS, 1)
            .putExtra(RecognizerIntent.EXTRA_PREFER_OFFLINE, false)
            .apply {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    putExtra(RecognizerIntent.EXTRA_ENABLE_FORMATTING, RecognizerIntent.FORMATTING_OPTIMIZE_QUALITY)
                    val biases = VoiceText.buildBiasingStrings(session.biasHints)
                    if (biases.isNotEmpty()) putStringArrayListExtra(RecognizerIntent.EXTRA_BIASING_STRINGS, ArrayList(biases))
                }
            }
    }

    /** Starts the first recognizer session of a dictation, and every one after a pause. */
    private fun beginRecognition(session: Dictation) {
        isListening = true
        try {
            if (shouldUseLocal()) {
                beginLocal(session)
                return
            }
            val intent = recognitionIntent(session)
            if (SpeechRecognizer.isRecognitionAvailable(recognizerContext)) {
                val service = SpeechRecognizer.createSpeechRecognizer(recognizerContext)
                recognizer = service
                service.setRecognitionListener(listener(session, ++recognizerGeneration))
                service.startListening(intent)
            } else {
                launchFallback(intent)
                fallbackSession = session
            }
        } catch (_: ActivityNotFoundException) {
            abortPreservingDraft(session, R.string.voice_input_unavailable)
        } catch (_: SecurityException) {
            abortPreservingDraft(session, R.string.voice_permission_denied)
        } catch (_: UnsupportedOperationException) {
            abortPreservingDraft(session, R.string.voice_input_unavailable)
        }
    }

    private fun beginLocal(session: Dictation) {
        val generation = ++recognizerGeneration
        fun current() = request === session && generation == recognizerGeneration && !disposed
        localEnd = LocalVoiceEnd.Review
        val recording = KoAsrRecording(
            context = context.applicationContext,
            onPartial = { text ->
                if (current()) {
                    session.currentPartial = text
                    partialText = session.transcript()
                }
            },
            onLevel = { level -> if (current()) rmsDb = level },
            onFinal = { text, needsReview ->
                if (current()) {
                    // The local decoder returns the whole current recording, including earlier pauses.
                    val lostTail = text.isBlank() && session.currentPartial.isNotBlank()
                    keepSegment(session, text.ifBlank { session.currentPartial })
                    when (localEnd.resolve(needsReview || lostTail, session.overTime(), text.isBlank())) {
                        LocalVoiceEnd.ChangeLanguage -> scheduleRestart(session)
                        LocalVoiceEnd.Done -> finishInput(session.accumulatedText, isFinal = true)
                        LocalVoiceEnd.Review -> abortPreservingDraft(session,
                            if (session.accumulatedText.isBlank()) R.string.voice_input_error else R.string.voice_review_required)
                    }
                }
            },
            onError = {
                // Don't silently reroute a failed local recording to a network recognizer.
                if (current()) abortPreservingDraft(session, R.string.voice_input_error)
            },
        )
        localRecording = recording
        val remaining = MAX_DICTATION_MS - (SystemClock.elapsedRealtime() - session.startedAtMs)
        localLimit = Runnable {
            if (current()) {
                localEnd = LocalVoiceEnd.Review
                recording.stop()
            }
        }.also { main.postDelayed(it, remaining.coerceAtLeast(0L)) }
        recording.start()
    }

    /**
     * A restart that cannot start: what earlier sessions heard goes to the draft for review
     * (never sent) before the error shows, so a failed restart never throws away spoken text.
     */
    private fun abortPreservingDraft(session: Dictation, message: Int) {
        val saved = session.transcript()
        if (saved.isNotBlank() && request === session) finishInput(saved, isFinal = false) else cancelListening()
        voiceError = context.getString(message)
    }

    /** Folds a segment into the transcript. False when there was nothing to keep. */
    private fun keepSegment(session: Dictation, words: String): Boolean {
        val heard = words.isNotBlank()
        if (heard) {
            session.accumulatedText = VoiceText.mergeTranscript(session.accumulatedText, words)
            session.silentRestarts = 0
        }
        session.currentPartial = ""
        partialText = session.accumulatedText
        return heard
    }

    private fun releaseRecognizer() {
        recognizerGeneration++
        localLimit?.let(main::removeCallbacks)
        localLimit = null
        localRecording?.cancel()
        localRecording = null
        localEnd = LocalVoiceEnd.Review
        recognizer?.destroy()
        recognizer = null
        rmsDb = QUIET_RMS_DB
    }

    private fun scheduleRestart(session: Dictation, delayMs: Long = RESTART_DELAY_MS) {
        restartPending?.let(main::removeCallbacks)
        // The old recognizer goes first: one started while it still holds the microphone reports busy.
        releaseRecognizer()
        restartPending = Runnable {
            restartPending = null
            if (request === session && !disposed && finishing == null) beginRecognition(session)
        }.also { main.postDelayed(it, delayMs) }
    }

    /**
     * A session that heard nothing: listen again a couple of times, then take the silence as the end.
     * Nobody pressed Done, so what was heard goes to the draft for review and is never sent on its own.
     */
    private fun restartAfterSilence(session: Dictation) {
        when {
            session.silentRestarts < MAX_SILENT_RESTARTS && !session.overTime() -> {
                session.silentRestarts++
                scheduleRestart(session)
            }
            session.accumulatedText.isNotBlank() -> finishInput(session.accumulatedText, isFinal = false)
            else -> cancelListening()
        }
    }

    /** Ends the dictation after an error, keeping what was heard in the draft; an error never sends. */
    private fun failPreservingDraft(session: Dictation, stopping: Boolean, alwaysReport: Boolean = false) {
        val words = session.transcript()
        when {
            words.isNotBlank() -> {
                finishInput(words, isFinal = false)
                if (alwaysReport) voiceError = context.getString(R.string.voice_input_error)
            }
            stopping && !alwaysReport -> cancelListening()
            else -> inputFailed(R.string.voice_input_error)
        }
    }

    private fun listener(session: Dictation, generation: Int) = object : RecognitionListener {
        private val current get() = request === session && generation == recognizerGeneration

        override fun onReadyForSpeech(params: Bundle?) {
            if (current) session.transientRetries = 0
        }
        override fun onBeginningOfSpeech() {}
        override fun onBufferReceived(buffer: ByteArray?) {}
        override fun onEndOfSpeech() {}
        override fun onEvent(eventType: Int, params: Bundle?) {}
        override fun onRmsChanged(rmsdB: Float) {
            if (current) rmsDb = rmsdB
        }
        override fun onPartialResults(partialResults: Bundle?) {
            if (!current) return
            val words = partialResults.words() ?: return
            session.transientRetries = 0
            session.currentPartial = words
            val heard = session.transcript()
            val changed = heard != partialText
            partialText = heard
            val deadline = session.stopDeadline
            if (changed && deadline != null && deadline.extend(SystemClock.uptimeMillis())) {
                scheduleStopDeadline(session, deadline.atMs)
            }
        }
        override fun onResults(results: Bundle?) {
            if (!current) return
            session.transientRetries = 0
            // An engine that ends without a final result still leaves its last partial.
            val heard = keepSegment(session, results.words() ?: session.currentPartial)
            when {
                finishing != null -> finishInput(session.accumulatedText, isFinal = true)
                // Past the dictation limit: hand the transcript over for review rather than listening on.
                session.overTime() -> finishInput(session.accumulatedText, isFinal = false)
                // A pause ended this session, not the dictation: keep listening until Done or a long silence.
                heard -> scheduleRestart(session)
                else -> restartAfterSilence(session)
            }
        }
        override fun onError(error: Int) {
            if (!current) return
            val stopping = finishing != null
            when (error) {
                SpeechRecognizer.ERROR_NO_MATCH, SpeechRecognizer.ERROR_SPEECH_TIMEOUT -> when {
                    stopping -> finishInput(session.transcript(), isFinal = true)
                    session.overTime() -> {
                        keepSegment(session, session.currentPartial)
                        finishInput(session.accumulatedText, isFinal = false)
                    }
                    keepSegment(session, session.currentPartial) -> scheduleRestart(session)
                    else -> restartAfterSilence(session)
                }
                SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS -> {
                    finishInput(session.transcript(), isFinal = false)
                    inputFailed(R.string.voice_permission_denied)
                }
                // The old engine had not let go yet, or a vendor service hiccuped: try again shortly, a couple of times.
                SpeechRecognizer.ERROR_RECOGNIZER_BUSY, SpeechRecognizer.ERROR_CLIENT -> {
                    if (!stopping && session.transientRetries < MAX_TRANSIENT_RETRIES && !session.overTime()) {
                        session.transientRetries++
                        keepSegment(session, session.currentPartial)
                        scheduleRestart(session, if (session.transientRetries == 1) 320L else 750L)
                    } else {
                        failPreservingDraft(session, stopping)
                    }
                }
                // The chosen language is not installed on this engine: carry on once in the app's own language.
                ERROR_LANGUAGE_NOT_SUPPORTED, ERROR_LANGUAGE_UNAVAILABLE -> {
                    if (!stopping && !session.fellBackToAuto && languageState != VoiceLanguage.Auto) {
                        session.fellBackToAuto = true
                        keepSegment(session, session.currentPartial)
                        languageState = VoiceLanguage.Auto
                        prefs.edit().putString(VOICE_LANGUAGE_KEY, VoiceLanguage.Auto.name).apply()
                        scheduleRestart(session, RESTART_DELAY_MS)
                    } else {
                        failPreservingDraft(session, stopping, alwaysReport = true)
                    }
                }
                // Audio, network and server failures would only repeat: keep what was heard for review and stop.
                else -> failPreservingDraft(session, stopping)
            }
        }
    }

    private fun Bundle?.words() = this?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull { it.isNotBlank() }

    fun fallbackResult(resultCode: Int, data: Intent?) {
        val session = fallbackSession
        fallbackSession = null
        if (session == null || request !== session) return
        val words = data?.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS)?.firstOrNull { it.isNotBlank() }
        if (resultCode == Activity.RESULT_OK && words != null) {
            keepSegment(session, words)
            finishInput(session.accumulatedText, isFinal = true)
        } else {
            cancelListening()
        }
    }

    private fun scheduleStopDeadline(session: Dictation, atMs: Long) {
        finishing?.let(main::removeCallbacks)
        finishing = Runnable { if (request === session) finishInput(partialText, isFinal = true) }
            .also { main.postAtTime(it, atMs) }
    }

    fun stopListening(onLocalResult: ((String, Boolean) -> Unit)? = null) {
        val session = request ?: return
        if (finishing != null) return
        localRecording?.let { recording ->
            if (localEnd == LocalVoiceEnd.Done) return
            if (onLocalResult != null) session.onResult = onLocalResult
            localEnd = LocalVoiceEnd.Done
            recording.stop()
            return
        }
        val service = recognizer
        if (service == null) {
            // Between two sessions there is no engine to wait for; everything heard is already in the transcript.
            if (restartPending != null) finishInput(session.transcript(), isFinal = true)
            return
        }
        // Give the engine a brief window to finalize its last word, even if it never sent a partial.
        val deadline = VoiceStopDeadline(SystemClock.uptimeMillis(), session.currentPartial.isNotBlank())
        session.stopDeadline = deadline
        // While this is set, no further session is started: the next result or error ends the dictation.
        scheduleStopDeadline(session, deadline.atMs)
        service.stopListening()
    }

    /** Keep everything heard so far in the draft immediately without auto-sending or waiting for a final result. */
    fun commitNow(): String {
        val words = partialText
        finishInput(words, isFinal = false)
        return words
    }

    /**
     * Ends the dictation and delivers [words], which is always the whole transcript: a caller
     * holding only a last segment folds it in with [keepSegment] first, so nothing is said twice.
     */
    private fun finishInput(words: String, isFinal: Boolean) {
        val session = request ?: return
        cancelListening()
        if (words.isNotBlank()) session.onResult(words, isFinal)
    }

    private fun inputFailed(message: Int) {
        cancelListening()
        voiceError = context.getString(message)
    }

    fun cancelListening() {
        request = null
        finishing?.let(main::removeCallbacks)
        finishing = null
        restartPending?.let(main::removeCallbacks)
        restartPending = null
        releaseRecognizer()
        isListening = false
        partialText = ""
    }

    fun clearError() { voiceError = null }

    fun onBackground() {
        foreground = false
        // The permission dialog and the external recognizer need their activity result.
        if (usingKoAsr || recognizer != null || restartPending != null) commitNow()
        KoAsrDecoder.releaseLater()
    }

    fun dispose() {
        disposed = true
        permissionSession = null
        fallbackSession = null
        cancelListening()
        KoAsrDecoder.releaseLater()
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun VoiceTooltip(label: String, content: @Composable () -> Unit) {
    TooltipBox(positionProvider = TooltipDefaults.rememberPlainTooltipPositionProvider(),
        tooltip = { PlainTooltip { Text(label) } }, state = rememberTooltipState(), content = content)
}

@Composable
internal fun rememberVoiceController(): VoiceController {
    val context = LocalContext.current
    // Both result launchers are registered unconditionally for this thread.
    val target = remember { mutableStateOf<VoiceController?>(null) }
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { target.value?.permissionResult(it) }
    val fallback = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) {
        target.value?.fallbackResult(it.resultCode, it.data)
    }
    val voice = remember(context) {
        VoiceController(context, { permission.launch(Manifest.permission.RECORD_AUDIO) }, { fallback.launch(it) })
    }
    DisposableEffect(voice) {
        target.value = voice
        onDispose {
            target.value = null
            voice.dispose()
        }
    }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    DisposableEffect(lifecycle, voice) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_START) voice.onForeground()
            if (event == Lifecycle.Event.ON_STOP) voice.onBackground()
        }
        lifecycle.addObserver(observer)
        onDispose { lifecycle.removeObserver(observer) }
    }
    return voice
}

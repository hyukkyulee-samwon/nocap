package com.nocap.mobile.ui

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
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

internal class VoiceController(
    private val context: Context,
    private val requestPermission: () -> Unit,
    private val launchFallback: (Intent) -> Unit,
) {
    private val main = Handler(Looper.getMainLooper())
    // LocalContext can be a themed wrapper. Prefer the Activity for recognizer binding on One UI.
    private val recognizerContext = generateSequence(context) { (it as? ContextWrapper)?.baseContext }
        .firstOrNull { it is Activity } ?: context
    var isListening by mutableStateOf(false)
        private set
    var partialText by mutableStateOf("")
        private set
    var rmsDb by mutableFloatStateOf(QUIET_RMS_DB)
        private set
    var voiceError by mutableStateOf<String?>(null)
        private set

    private var disposed = false

    private class Dictation(val onResult: (String, Boolean) -> Unit)
    private var request by mutableStateOf<Dictation?>(null)
    val inputActive: Boolean get() = request != null
    private var recognizer: SpeechRecognizer? = null
    private var permissionSession: Dictation? = null
    private var fallbackSession: Dictation? = null
    private var finishing: Runnable? = null
    private var extendedStopOnce = false

    fun startListening(onResult: (text: String, isFinal: Boolean) -> Unit) {
        if (disposed || inputActive || permissionSession != null || fallbackSession != null) return
        voiceError = null
        val session = Dictation(onResult)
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

    private fun beginRecognition(session: Dictation) {
        val localeTag = context.resources.configuration.locales[0]?.toLanguageTag()
            ?: Locale.getDefault().toLanguageTag()
        val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH)
            .putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
            .putExtra(RecognizerIntent.EXTRA_LANGUAGE, localeTag)
            .putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true)
            .putExtra(RecognizerIntent.EXTRA_SPEECH_INPUT_COMPLETE_SILENCE_LENGTH_MILLIS, 1200L)
            .putExtra(RecognizerIntent.EXTRA_SPEECH_INPUT_POSSIBLY_COMPLETE_SILENCE_LENGTH_MILLIS, 900L)
            .putExtra(RecognizerIntent.EXTRA_MAX_RESULTS, 1)
            .putExtra(RecognizerIntent.EXTRA_PREFER_OFFLINE, false)
        isListening = true
        try {
            if (SpeechRecognizer.isRecognitionAvailable(recognizerContext)) {
                val service = SpeechRecognizer.createSpeechRecognizer(recognizerContext)
                recognizer = service
                service.setRecognitionListener(listener(session))
                service.startListening(intent)
            } else {
                launchFallback(intent)
                fallbackSession = session
            }
        } catch (_: ActivityNotFoundException) {
            inputFailed(R.string.voice_input_unavailable)
        } catch (_: SecurityException) {
            inputFailed(R.string.voice_permission_denied)
        } catch (_: UnsupportedOperationException) {
            inputFailed(R.string.voice_input_unavailable)
        }
    }

    private fun listener(session: Dictation) = object : RecognitionListener {
        override fun onReadyForSpeech(params: Bundle?) {}
        override fun onBeginningOfSpeech() {}
        override fun onBufferReceived(buffer: ByteArray?) {}
        override fun onEndOfSpeech() {}
        override fun onEvent(eventType: Int, params: Bundle?) {}
        override fun onRmsChanged(rmsdB: Float) {
            if (request === session) rmsDb = rmsdB
        }
        override fun onPartialResults(partialResults: Bundle?) {
            if (request !== session) return
            val words = partialResults.words() ?: return
            val changed = words != partialText
            partialText = words
            if (changed && finishing != null && !extendedStopOnce) {
                extendedStopOnce = true
                scheduleStopDeadline(session, 140L)
            }
        }
        override fun onResults(results: Bundle?) {
            if (request !== session) return
            val words = results.words()
            finishInput(words ?: partialText, isFinal = words != null || finishing != null)
        }
        override fun onError(error: Int) {
            if (request !== session) return
            when (error) {
                SpeechRecognizer.ERROR_NO_MATCH, SpeechRecognizer.ERROR_SPEECH_TIMEOUT ->
                    if (partialText.isNotBlank() || finishing != null) {
                        finishInput(partialText, isFinal = true)
                    } else {
                        cancelListening()
                    }
                SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS -> {
                    if (partialText.isNotBlank()) commitNow()
                    inputFailed(R.string.voice_permission_denied)
                }
                else -> {
                    if (partialText.isNotBlank() || finishing != null) {
                        finishInput(partialText, isFinal = finishing != null)
                    } else {
                        inputFailed(R.string.voice_input_error)
                    }
                }
            }
        }
    }

    private fun Bundle?.words() = this?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull { it.isNotBlank() }

    fun fallbackResult(resultCode: Int, data: Intent?) {
        val session = fallbackSession
        fallbackSession = null
        if (session == null || request !== session) return
        val words = data?.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS)?.firstOrNull { it.isNotBlank() }
        if (resultCode == Activity.RESULT_OK && words != null) finishInput(words, isFinal = true) else cancelListening()
    }

    private fun scheduleStopDeadline(session: Dictation, delayMs: Long) {
        finishing?.let(main::removeCallbacks)
        finishing = Runnable { if (request === session) finishInput(partialText, isFinal = true) }
            .also { main.postDelayed(it, delayMs) }
    }

    fun stopListening() {
        val session = request ?: return
        val service = recognizer ?: return
        if (finishing != null) return
        extendedStopOnce = false
        // Give the engine a brief window to finalize its last word, even if it never sent a partial.
        val graceMs = if (partialText.isNotBlank()) 260L else 450L
        scheduleStopDeadline(session, graceMs)
        service.stopListening()
    }

    /** Keep the current partial in the draft immediately without auto-sending or waiting for a final result. */
    fun commitNow(): String {
        val words = partialText
        finishInput(words, isFinal = false)
        return words
    }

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
        extendedStopOnce = false
        recognizer?.destroy()
        recognizer = null
        isListening = false
        partialText = ""
        rmsDb = QUIET_RMS_DB
    }

    fun clearError() { voiceError = null }

    fun onBackground() {
        // The permission dialog and the external recognizer need their activity result.
        if (recognizer != null) commitNow()
    }

    fun dispose() {
        disposed = true
        permissionSession = null
        fallbackSession = null
        cancelListening()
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
            if (event == Lifecycle.Event.ON_STOP) voice.onBackground()
        }
        lifecycle.addObserver(observer)
        onDispose { lifecycle.removeObserver(observer) }
    }
    return voice
}

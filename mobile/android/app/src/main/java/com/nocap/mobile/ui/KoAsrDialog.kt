package com.nocap.mobile.ui

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import com.nocap.mobile.R
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/** Owned by the activity ViewModel so rotation, changing chats and closing the dialog keep the transfer. */
internal class KoAsrDownload(
    private val scope: CoroutineScope,
    private val transfer: suspend ((Int) -> Unit) -> Boolean,
) {
    private var job: Job? = null
    var progress by mutableStateOf<Int?>(null)
        private set
    var completed by mutableStateOf(false)
        private set
    var failed by mutableStateOf(false)
        private set
    var stopping by mutableStateOf(false)
        private set

    fun start() {
        if (progress != null || completed) return
        failed = false
        progress = 0
        job = scope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                completed = transfer { progress = it }
                failed = !completed
            } finally {
                progress = null
                stopping = false
            }
        }
    }

    fun cancel() {
        if (progress == null) return
        stopping = true
        job?.cancel()
    }
}

@Composable
internal fun KoAsrDialog(model: KoAsrDownload, close: () -> Unit) {
    val context = LocalContext.current
    val progress = model.progress
    val installed = remember(model.completed, progress == null) { KoAsrModel.installed(context) }
    AlertDialog(
        onDismissRequest = close,
        title = { Text(stringResource(R.string.koasr_title)) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text(stringResource(R.string.koasr_description))
                Text(stringResource(R.string.koasr_source), style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
                when {
                    progress != null -> {
                        LinearProgressIndicator(progress = { progress / 100f }, modifier = Modifier.fillMaxWidth())
                        Text(if (model.stopping) stringResource(R.string.koasr_stopping)
                            else stringResource(R.string.koasr_progress, progress))
                    }
                    model.failed -> Text(stringResource(R.string.koasr_error), color = MaterialTheme.colorScheme.error)
                    model.completed -> Text(stringResource(R.string.koasr_verified), color = MaterialTheme.colorScheme.primary)
                    installed -> Text(stringResource(R.string.koasr_installed), color = MaterialTheme.colorScheme.primary)
                    else -> Text(stringResource(R.string.koasr_fallback))
                }
            }
        },
        confirmButton = {
            if (progress != null || model.completed) {
                TextButton(onClick = close) { Text(stringResource(R.string.close)) }
            } else {
                Button(onClick = model::start) {
                    Text(stringResource(if (installed) R.string.koasr_recheck else R.string.koasr_download))
                }
            }
        },
        dismissButton = {
            if (progress != null) {
                TextButton(enabled = !model.stopping, onClick = model::cancel) { Text(stringResource(R.string.koasr_cancel)) }
            } else if (!model.completed) {
                TextButton(onClick = close) { Text(stringResource(R.string.close)) }
            }
        }
    )
}

package com.nocap.mobile.ui

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.*

@Composable
internal fun NewThreadDialog(
    capabilities: List<ProviderCapabilities>, online: Boolean, onDismiss: () -> Unit,
    onCreate: (Provider, String?, ProviderSettings, String?) -> Boolean,
) {
    var provider by rememberSaveable { mutableStateOf(capabilities.firstOrNull { it.available }?.provider ?: Provider.Codex) }
    var settings by remember(provider) { mutableStateOf(provider.defaultSettings()) }
    var cwd by rememberSaveable { mutableStateOf("") }
    var prompt by rememberSaveable { mutableStateOf("") }
    val capability = capabilities.find { it.provider == provider }
    AlertDialog(onDismissRequest = onDismiss, title = { Text("New chat") }, text = {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            ChoiceChip("Provider", provider.name, Provider.entries.map { it.name },
                labels = Provider.entries.associate { it.name to it.label }) { provider = Provider.valueOf(it) }
            UnavailableBanner(capability)
            OutlinedTextField(cwd, { cwd = it }, Modifier.fillMaxWidth(), label = { Text("Workspace path (optional)") },
                singleLine = true)
            SettingsRibbon(settings, capability, capability?.available == true) { settings = it }
            OutlinedTextField(prompt, { prompt = it }, Modifier.fillMaxWidth(), label = { Text("Initial prompt (optional)") },
                minLines = 2, maxLines = 5)
        }
    }, confirmButton = {
        Button(enabled = online && capability?.available == true, onClick = {
            if (onCreate(provider, cwd.trim().takeIf { it.isNotEmpty() }, settings, prompt.takeIf { it.isNotBlank() })) onDismiss()
        }) { Text("Create chat") }
    }, dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } })
}

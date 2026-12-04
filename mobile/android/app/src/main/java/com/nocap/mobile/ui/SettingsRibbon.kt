package com.nocap.mobile.ui

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.*

@Composable
internal fun ChoiceChip(
    title: String, selected: String?, choices: List<String>, enabled: Boolean = true,
    labels: Map<String, String> = emptyMap(), allowDefault: Boolean = true, onChoose: (String?) -> Unit,
) {
    var expanded by remember { mutableStateOf(false) }
    Box {
        AssistChip(
            onClick = { expanded = true }, enabled = enabled && (allowDefault || choices.isNotEmpty()),
            label = { Text("$title · ${selected?.let { labels[it] ?: it } ?: "Default"}") },
        )
        DropdownMenu(expanded = expanded, onDismissRequest = { expanded = false }) {
            if (allowDefault) DropdownMenuItem(text = { Text("Auto / Default") }, onClick = {
                expanded = false
                onChoose(null)
            })
            choices.distinct().forEach { value ->
                DropdownMenuItem(text = { Text(labels[value] ?: value) }, onClick = {
                    expanded = false
                    onChoose(value)
                })
            }
        }
    }
}

@Composable
internal fun SettingsRibbon(
    settings: ProviderSettings, capability: ProviderCapabilities?, enabled: Boolean,
    rateLimit: LiveRateLimit? = null, onChange: (ProviderSettings) -> Unit,
) {
    val models = capability?.models.orEmpty()
    fun modelFor(id: String?) = if (id == null) models.find { it.isDefault } else models.find { it.id == id }
    val model = modelFor(settings.model)
    fun claudeEfforts(option: ModelOption?) = option?.supportedEfforts ?: listOf("low", "medium", "high", "xhigh", "max")
    val slugs = models.map { it.id }
    val names = models.associate { it.id to it.displayName }
    Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = 12.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
        when (settings) {
            is ProviderSettings.Codex -> {
                ChoiceChip("Model", settings.model, slugs, enabled, names) { id ->
                    val target = modelFor(id)
                    onChange(settings.copy(model = id,
                        effort = settings.effort?.takeIf { it in target?.supportedEfforts.orEmpty() },
                        serviceTier = settings.serviceTier?.takeIf { tier -> target?.serviceTiers.orEmpty().any { it.id == tier } }))
                }
                ChoiceChip("Effort", settings.effort, model?.supportedEfforts.orEmpty(), enabled) {
                    onChange(settings.copy(effort = it))
                }
                ChoiceChip("Speed", settings.serviceTier,
                    model?.serviceTiers.orEmpty().map { it.id },
                    enabled, model?.serviceTiers.orEmpty().associate { it.id to it.name }) {
                    onChange(settings.copy(serviceTier = it))
                }
                ChoiceChip("Approval", settings.approvalPolicy, capability?.approvalPolicies.orEmpty()
                    .ifEmpty { listOf("untrusted", "on-request", "never") }, enabled) {
                    onChange(settings.copy(approvalPolicy = it))
                }
                ChoiceChip("Sandbox", settings.sandboxMode, capability?.sandboxModes.orEmpty()
                    .ifEmpty { listOf("read-only", "workspace-write", "danger-full-access") }, enabled) {
                    onChange(settings.copy(sandboxMode = it))
                }
            }
            is ProviderSettings.Claude -> {
                ChoiceChip("Model", settings.model, slugs + listOf("fable", "opus", "sonnet"), enabled, names) { id ->
                    onChange(settings.copy(model = id, effort = settings.effort?.takeIf { it in claudeEfforts(modelFor(id)) }))
                }
                ChoiceChip("Effort", settings.effort, claudeEfforts(model), enabled) {
                    onChange(settings.copy(effort = it))
                }
                ChoiceChip("Permission", settings.permissionMode, capability?.permissionModes.orEmpty()
                    .ifEmpty { listOf("default", "acceptEdits", "plan", "auto", "dontAsk") }, enabled) {
                    onChange(settings.copy(permissionMode = it))
                }
                rateLimit?.let { limit ->
                    Pill(listOfNotNull("Rate limit", limit.status, limit.windowLabel, limit.utilization?.toString())
                        .joinToString(" · "), Provider.Claude.accent())
                }
            }
            is ProviderSettings.Antigravity -> {
                ChoiceChip("Model", settings.model ?: model?.id, slugs, enabled, names) { onChange(settings.copy(model = it)) }
                val modes = capability?.permissionModes.orEmpty()
                ChoiceChip("Mode", settings.mode?.takeIf { it in modes }, modes, enabled) { onChange(settings.copy(mode = it)) }
            }
        }
    }
}

@Composable
internal fun UnavailableBanner(capability: ProviderCapabilities?) {
    if (capability == null || capability.available) return
    val reason = capability.unavailableReason ?: "Unavailable on Mac"
    val label = if (capability.provider == Provider.Antigravity && reason == "cli_missing") {
        "agy is missing on the Mac (cli_missing)"
    } else "${capability.provider.label} · $reason"
    Text(listOfNotNull(label, capability.installHint).joinToString("\n"),
        Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 5.dp), color = amber(),
        style = MaterialTheme.typography.bodySmall)
}

package com.nocap.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.nocap.mobile.R
import com.nocap.mobile.core.*

internal val providerSettingsSaver = Saver<ProviderSettings, String>(
    save = { WireJson.encodeToString<ProviderSettings>(it) },
    restore = { WireJson.decodeFromString<ProviderSettings>(it) },
)

/**
 * [preferred] is the provider to preselect (a quick-start card); otherwise the
 * dialog opens on the #1 cook-order provider that is available on the Mac.
 * [workspaces] are recent Mac paths offered as one-tap choices.
 */
@Composable
internal fun NewThreadDialog(
    capabilities: List<ProviderCapabilities>, cookOrder: List<CookOrderProjection>, workspaces: List<String>,
    preferred: Provider?, enabled: Boolean, ack: CommandAckState?, onDismiss: () -> Unit,
    onCreate: (Provider, String?, ProviderSettings, String?) -> Boolean,
) {
    fun available(provider: Provider) = capabilities.find { it.provider == provider }?.available == true
    var provider by rememberSaveable {
        mutableStateOf(preferred
            ?: cookOrder.sortedBy { it.rank }.firstOrNull { available(it.provider) }?.provider
            ?: capabilities.firstOrNull { it.available }?.provider
            ?: Provider.Codex)
    }
    var settings by rememberSaveable(provider, stateSaver = providerSettingsSaver) { mutableStateOf(provider.defaultSettings()) }
    var cwd by rememberSaveable { mutableStateOf("") }
    var prompt by rememberSaveable { mutableStateOf("") }
    var submitted by rememberSaveable { mutableStateOf(false) }
    LaunchedEffect(submitted, ack) { if (submitted && ack?.ok == true) onDismiss() }
    val capability = capabilities.find { it.provider == provider }
    val first = cookOrder.minByOrNull { it.rank }?.provider
    AlertDialog(onDismissRequest = onDismiss, title = { Text(stringResource(R.string.new_chat)) }, text = {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            // Equal-height segments, whichever one carries the cook-order tag.
            Row(Modifier.height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                for (option in Provider.entries) {
                    val chosen = option == provider
                    Surface(onClick = { provider = option }, modifier = Modifier.weight(1f).fillMaxHeight(), shape = MaterialTheme.shapes.medium,
                        color = if (chosen) option.brand.copy(alpha = .16f) else MaterialTheme.colorScheme.surface,
                        contentColor = if (chosen) option.accent() else MaterialTheme.colorScheme.onSurfaceVariant,
                        border = BorderStroke(if (chosen) 1.5.dp else 1.dp, if (chosen) option.brand else MaterialTheme.colorScheme.outlineVariant)) {
                        Column(Modifier.padding(horizontal = 6.dp, vertical = 9.dp), horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(4.dp, Alignment.CenterVertically)) {
                            BrandDot(option, Modifier.alpha(if (available(option)) 1f else .35f))
                            Text(option.shortLabel(), style = MaterialTheme.typography.labelLarge, maxLines = 1,
                                fontWeight = if (chosen) FontWeight.SemiBold else FontWeight.Medium)
                            if (option == first) Text(stringResource(R.string.cook_first), style = MaterialTheme.typography.labelSmall, maxLines = 1)
                        }
                    }
                }
            }
            UnavailableBanner(capability)
            OutlinedTextField(cwd, { cwd = it }, Modifier.fillMaxWidth(), label = { Text(stringResource(R.string.workspace_path)) },
                singleLine = true)
            if (workspaces.isNotEmpty()) {
                Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    for (path in workspaces) {
                        FilterChip(selected = cwd.trim() == path, onClick = { cwd = if (cwd.trim() == path) "" else path }, label = {
                            Text(path.trimEnd('/').substringAfterLast('/').ifEmpty { path }, maxLines = 1, overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.widthIn(max = 160.dp))
                        })
                    }
                }
            }
            SettingsRibbon(settings, capability, capability?.available == true) { settings = it }
            OutlinedTextField(prompt, { prompt = it }, Modifier.fillMaxWidth(), label = { Text(stringResource(R.string.initial_prompt)) },
                minLines = 2, maxLines = 5)
            if (submitted && ack?.ok == false) {
                Text(errorText(ack.error ?: stringResource(R.string.new_chat_declined)), color = MaterialTheme.colorScheme.error)
            }
        }
    }, confirmButton = {
        Button(enabled = enabled && capability?.available == true, onClick = {
            onCreate(provider, cwd.trim().takeIf { it.isNotEmpty() }, settings, prompt.takeIf { it.isNotBlank() })
            submitted = true
        }) { Text(stringResource(R.string.create_chat)) }
    }, dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.cancel)) } })
}

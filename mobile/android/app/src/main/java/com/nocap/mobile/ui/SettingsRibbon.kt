package com.nocap.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material.icons.outlined.Bolt
import androidx.compose.material.icons.outlined.Memory
import androidx.compose.material.icons.outlined.Shield
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import kotlin.math.roundToInt

/** One selectable value. A null [id] is the "use the default" row. */
private class Choice(
    val id: String?, val label: String, val note: String? = null,
    val dangerous: Boolean = SettingsRules.isDangerous(id),
)

/** [matches] lets one row stand for several stored values, e.g. unset and "default". */
private class Section(
    val title: String,
    val selected: String?,
    val choices: List<Choice>,
    val matches: (Choice, String?) -> Boolean = { choice, current -> choice.id == current },
    val onChoose: (String?) -> Unit,
)

@Composable
private fun SettingChip(label: String, icon: ImageVector, danger: Boolean, enabled: Boolean, skin: ProviderChatSkin?, onClick: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Surface(onClick = onClick, enabled = enabled, shape = skin?.chipShape ?: CircleShape,
        color = if (danger) colors.errorContainer else skin?.chip ?: colors.surfaceContainerHigh,
        contentColor = (if (danger) colors.onErrorContainer else skin?.ink ?: colors.onSurface).copy(alpha = if (enabled) 1f else .5f),
        border = BorderStroke(1.dp, if (danger) colors.error.copy(alpha = .6f) else skin?.chipBorder ?: colors.outlineVariant)) {
        Row(Modifier.padding(start = 9.dp, end = 6.dp, top = 5.dp, bottom = 5.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp)) {
            Icon(if (danger) Icons.Default.Warning else icon, null, Modifier.size(14.dp))
            Text(label, style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.Medium, maxLines = 1,
                overflow = TextOverflow.Ellipsis, modifier = Modifier.widthIn(max = 190.dp))
            Icon(Icons.Default.KeyboardArrowDown, null, Modifier.size(14.dp))
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun OptionSheet(
    title: String, sections: List<Section>, enabled: Boolean, hint: String?, skin: ProviderChatSkin?, onDismiss: () -> Unit,
) {
    var confirming by remember { mutableStateOf<Pair<Section, Choice>?>(null) }
    fun choose(section: Section, choice: Choice) {
        section.onChoose(choice.id)
        // A single list is a pick-and-go; grouped lists stay open so several values can be set.
        if (sections.size == 1) onDismiss()
    }
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = skin?.sheet ?: BottomSheetDefaults.ContainerColor, contentColor = skin?.ink ?: MaterialTheme.colorScheme.onSurface) {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(start = 12.dp, end = 12.dp, bottom = 20.dp)) {
            Text(title, Modifier.padding(horizontal = 12.dp), style = MaterialTheme.typography.titleLarge,
                fontFamily = skin?.titleFont)
            hint?.let {
                Text(it, Modifier.padding(start = 12.dp, end = 12.dp, top = 4.dp), style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            for (section in sections) {
                Text(section.title, Modifier.padding(start = 12.dp, end = 12.dp, top = 18.dp, bottom = 4.dp),
                    style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                for (choice in section.choices) {
                    val selected = section.matches(choice, section.selected)
                    val dangerous = choice.dangerous
                    Row(Modifier.fillMaxWidth().clip(MaterialTheme.shapes.medium)
                        .selectable(selected, enabled = enabled, role = Role.RadioButton) {
                            if (dangerous && !selected) confirming = section to choice else choose(section, choice)
                        }.padding(horizontal = 12.dp, vertical = 11.dp),
                        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        Column(Modifier.weight(1f)) {
                            Text(choice.label, style = MaterialTheme.typography.bodyLarge,
                                color = (if (dangerous) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurface)
                                    .copy(alpha = if (enabled) 1f else .5f))
                            (if (dangerous) dangerNote(choice.id.orEmpty()) else choice.note)?.let {
                                Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    maxLines = 2, overflow = TextOverflow.Ellipsis)
                            }
                        }
                        if (dangerous) Icon(Icons.Default.Warning, null, Modifier.size(18.dp), tint = MaterialTheme.colorScheme.error)
                        if (selected) Icon(Icons.Default.Check, stringResource(R.string.selected), Modifier.size(22.dp),
                            tint = skin?.accentInk ?: LocalContentColor.current)
                        else Spacer(Modifier.size(22.dp))
                    }
                }
            }
            if (sections.size > 1) {
                FilledTonalButton(onClick = onDismiss, modifier = Modifier.fillMaxWidth().padding(start = 12.dp, end = 12.dp, top = 16.dp),
                    shape = skin?.buttonShape ?: ButtonDefaults.filledTonalShape) {
                    Text(stringResource(R.string.done))
                }
            }
        }
    }
    confirming?.let { (section, choice) ->
        AlertDialog(onDismissRequest = { confirming = null },
            containerColor = skin?.sheet ?: AlertDialogDefaults.containerColor,
            icon = { Icon(Icons.Default.Warning, null, tint = MaterialTheme.colorScheme.error) },
            title = { Text(stringResource(R.string.danger_confirm_title, choice.label)) },
            text = { Text(dangerNote(choice.id.orEmpty()) + "\n\n" + stringResource(R.string.danger_confirm_body)) },
            confirmButton = {
                TextButton(onClick = {
                    confirming = null
                    choose(section, choice)
                }, enabled = enabled, colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error)) {
                    Text(stringResource(R.string.danger_confirm_action))
                }
            },
            dismissButton = {
                TextButton(onClick = { confirming = null },
                    colors = ButtonDefaults.textButtonColors(contentColor = skin?.ink ?: MaterialTheme.colorScheme.primary)) {
                    Text(stringResource(R.string.cancel))
                }
            })
    }
}

/**
 * The provider controls: a `Model · Effort` chip, a permissions chip, and a Speed
 * chip only when the selected model offers tiers. Each opens a sheet listing
 * every option with the current one checked. With a [skin] the chips and
 * sheets take the provider's shapes and colours; without one they are neutral.
 */
@Composable
internal fun SettingsRibbon(
    settings: ProviderSettings, capability: ProviderCapabilities?, enabled: Boolean, allowApprovals: Boolean,
    rateLimit: LiveRateLimit? = null, appliesNextTurn: Boolean = false, modifier: Modifier = Modifier,
    skin: ProviderChatSkin? = null, runningModel: String? = null, onChange: (ProviderSettings) -> Unit,
) {
    val models = capability?.models.orEmpty()
    fun modelFor(id: String?) = if (id == null) models.find { it.isDefault } else models.find { it.id == id }
    val model = modelFor(settings.model)
    fun claudeEfforts(option: ModelOption?) = option?.supportedEfforts ?: listOf("low", "medium", "high", "xhigh", "max")
    val names = models.associate { it.id to it.displayName }
    var sheet by rememberSaveable { mutableStateOf<String?>(null) }

    val defaultLabel = stringResource(R.string.option_default)
    val defaultModel = Choice(null, defaultLabel, models.find { it.isDefault }?.displayName)
    // The Mac lists a Claude alias and its full id side by side; one row stands for both.
    val modelChoices = when (settings) {
        is ProviderSettings.Claude -> SettingsRules.dedupeModels(models.map { it.id } + listOf("fable", "opus", "sonnet"), settings.model)
        else -> models.map { it.id }.distinct()
    }.map { id -> Choice(id, SettingsRules.modelName(id, names), models.find { it.id == id }?.description) }
    val efforts = when (settings) {
        is ProviderSettings.Codex -> model?.supportedEfforts.orEmpty()
        is ProviderSettings.Claude -> claudeEfforts(model)
        is ProviderSettings.Antigravity -> model?.supportedEfforts.orEmpty()
    }
    val effortChoices = listOf(Choice(null, defaultLabel, model?.defaultEffort?.let { valueLabel(it) })) +
        efforts.distinct().map { Choice(it, valueLabel(it)) }

    val modelSection = Section(stringResource(R.string.setting_model), when (settings) {
        is ProviderSettings.Antigravity -> settings.model ?: model?.id
        else -> settings.model
    }, listOf(defaultModel) + modelChoices) { id ->
        val target = modelFor(id)
        onChange(when (settings) {
            // Carry over only what the new model still supports.
            is ProviderSettings.Codex -> settings.copy(model = id,
                effort = settings.effort?.takeIf { it in target?.supportedEfforts.orEmpty() },
                serviceTier = settings.serviceTier?.takeIf { tier -> target?.serviceTiers.orEmpty().any { it.id == tier } })
            is ProviderSettings.Claude -> settings.copy(model = id, effort = settings.effort?.takeIf { it in claudeEfforts(target) })
            is ProviderSettings.Antigravity -> settings.copy(model = id,
                effort = settings.effort?.takeIf { it in target?.supportedEfforts.orEmpty() })
        })
    }
    val effortSection = Section(stringResource(R.string.setting_effort), settings.effort, effortChoices) { effort ->
        onChange(when (settings) {
            is ProviderSettings.Codex -> settings.copy(effort = effort)
            is ProviderSettings.Claude -> settings.copy(effort = effort)
            is ProviderSettings.Antigravity -> settings.copy(effort = effort)
        })
    }

    val modelLabel = when (settings) {
        is ProviderSettings.Antigravity -> settings.model ?: model?.id
        else -> settings.model
    // With nothing chosen, the chip names the model the thread is actually running.
    }?.let { SettingsRules.modelName(it, names) } ?: runningModel?.takeIf { it.isNotBlank() }?.let { SettingsRules.modelName(it, names) }
        ?: model?.displayName ?: stringResource(R.string.model_default)
    val effortLabel = (settings.effort ?: model?.defaultEffort)?.takeIf { efforts.isNotEmpty() }?.let { valueLabel(it) }

    // The access chip names the effective value. An unset sandbox is shown as what it resolves to.
    val sandboxDefault = stringResource(R.string.sandbox_default)
    val accessSections: List<Section>
    val accessLabel: String
    val accessDanger: Boolean
    when (settings) {
        is ProviderSettings.Codex -> {
            val sandboxes = capability?.sandboxModes.orEmpty().ifEmpty { listOf("read-only", "workspace-write", "danger-full-access") }
            val policies = capability?.approvalPolicies.orEmpty().ifEmpty { listOf("untrusted", "on-request", "never") }
            accessSections = listOf(
                Section(stringResource(R.string.setting_sandbox), settings.sandboxMode,
                    listOf(Choice(null, sandboxDefault)) + sandboxes.distinct().map { Choice(it, valueLabel(it)) }) {
                    onChange(settings.copy(sandboxMode = it))
                },
                Section(stringResource(R.string.setting_approval), settings.approvalPolicy,
                    listOf(Choice(null, defaultLabel)) + policies.distinct().map { Choice(it, valueLabel(it)) }) {
                    onChange(settings.copy(approvalPolicy = it))
                },
            )
            accessLabel = listOfNotNull(settings.sandboxMode?.let { valueLabel(it) } ?: sandboxDefault,
                settings.approvalPolicy?.let { valueLabel(it) }).joinToString(" · ")
            accessDanger = SettingsRules.isDangerous(settings.sandboxMode) || SettingsRules.isDangerous(settings.approvalPolicy)
        }
        is ProviderSettings.Claude -> {
            val modes = capability?.permissionModes.orEmpty().ifEmpty { listOf("default", "acceptEdits", "plan", "auto", "dontAsk") }
            val permissionDefault = stringResource(R.string.permission_default)
            accessSections = listOf(
                // Unset and "default" are the same mode, so they share one row.
                Section(stringResource(R.string.setting_permission), settings.permissionMode,
                    listOf(Choice(null, permissionDefault)) + modes.distinct().filter { it != "default" }.map { Choice(it, valueLabel(it)) },
                    matches = { choice, current -> choice.id == current || (choice.id == null && current == "default") }) {
                    onChange(settings.copy(permissionMode = it))
                },
            )
            accessLabel = settings.permissionMode?.takeIf { it != "default" }?.let { valueLabel(it) } ?: permissionDefault
            accessDanger = SettingsRules.isDangerous(settings.permissionMode)
        }
        is ProviderSettings.Antigravity -> {
            val modes = if (allowApprovals) listOf("default", "plan", "accept-edits", "auto") else listOf("plan")
            accessSections = listOf(
                Section(stringResource(R.string.setting_mode), settings.mode ?: "default",
                    modes.map { Choice(it, valueLabel(it), dangerous = SettingsRules.isDangerous(it, Provider.Antigravity)) }) {
                    onChange(settings.copy(mode = it))
                },
            )
            accessLabel = valueLabel(settings.mode ?: "default")
            accessDanger = SettingsRules.isDangerous(settings.mode, Provider.Antigravity)
        }
    }

    val tiers = (settings as? ProviderSettings.Codex)?.let { model?.serviceTiers }.orEmpty()
    @Composable fun tierLabel(tier: ServiceTierOption) =
        if (tier.id in setOf("priority", "fast", "ultrafast", "flex")) valueLabel(tier.id) else tier.name
    val standard = stringResource(R.string.speed_standard)
    val currentTier = (settings as? ProviderSettings.Codex)?.serviceTier

    Row(modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically) {
        SettingChip(listOfNotNull(modelLabel, effortLabel).joinToString(" · "), Icons.Outlined.Memory, false, enabled, skin) { sheet = "model" }
        if (accessSections.isNotEmpty()) SettingChip(accessLabel, Icons.Outlined.Shield, accessDanger, enabled, skin) { sheet = "access" }
        if (tiers.isNotEmpty()) {
            val label = tiers.find { it.id == currentTier }?.let { tierLabel(it) } ?: standard
            SettingChip(label, Icons.Outlined.Bolt, false, enabled, skin) { sheet = "speed" }
        }
        if (settings is ProviderSettings.Claude && rateLimit != null) {
            val used = rateLimit.utilization?.let { if (it <= 1.0) it * 100 else it }?.roundToInt()
            val window = rateLimit.windowLabel?.let { RateLimitRules.windowLabel(it) }
            val state = RateLimitRules.statusResId(rateLimit.status)
            // "OK" is worth saying only when there is no window or percentage to say it.
            val status = when {
                state == null -> SettingsRules.prettify(rateLimit.status)
                state != R.string.rate_limit_allowed || (window == null && used == null) -> stringResource(state)
                else -> null
            }
            Pill(listOfNotNull(stringResource(R.string.rate_limit), window, used?.let { "$it%" }, status).joinToString(" · "),
                when (state) {
                    R.string.rate_limit_rejected -> MaterialTheme.colorScheme.error
                    R.string.rate_limit_warning -> amber()
                    else -> skin?.accentInk ?: Provider.Claude.accent()
                })
        }
    }

    val hint = if (appliesNextTurn) stringResource(R.string.applies_next_turn) else null
    when (sheet) {
        "model" -> OptionSheet(stringResource(if (efforts.isEmpty()) R.string.setting_model else R.string.sheet_model_effort),
            if (efforts.isEmpty()) listOf(modelSection) else listOf(modelSection, effortSection), enabled, hint, skin) { sheet = null }
        "access" -> OptionSheet(stringResource(R.string.sheet_access), accessSections, enabled, hint, skin) { sheet = null }
        "speed" -> OptionSheet(stringResource(R.string.setting_speed), listOf(
            Section(stringResource(R.string.setting_speed), currentTier,
                listOf(Choice(null, standard)) + tiers.map { Choice(it.id, tierLabel(it), it.description) }) {
                (settings as? ProviderSettings.Codex)?.let { codex -> onChange(codex.copy(serviceTier = it)) }
            }), enabled, hint, skin) { sheet = null }
    }
}

@Composable
internal fun UnavailableBanner(capability: ProviderCapabilities?) {
    if (capability == null || capability.available) return
    val label = if (capability.unavailableReason == "cli_missing") {
        stringResource(R.string.cli_missing, if (capability.provider == Provider.Antigravity) "agy" else capability.provider.label)
    } else stringResource(R.string.cli_unavailable, capability.provider.label)
    // The Mac's install hint is English only, so the next step is worded here from the reason.
    Text(label + "\n" + stringResource(SettingsRules.unavailableHintResId(capability.unavailableReason)),
        Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 5.dp), color = amber(),
        style = MaterialTheme.typography.bodySmall)
}

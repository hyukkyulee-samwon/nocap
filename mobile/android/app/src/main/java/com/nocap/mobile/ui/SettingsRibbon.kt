package com.nocap.mobile.ui

import android.content.Intent
import android.net.Uri
import android.os.PowerManager
import android.provider.Settings
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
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
import androidx.compose.material.icons.filled.Tune
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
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
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import kotlin.math.roundToInt

internal enum class BatterySettingAction { None, RecommendUnrestricted, RecommendOptimized }

internal fun resolveBatterySettingAction(
    backgroundKeepAlive: Boolean,
    ignoringBatteryOptimizations: Boolean,
): BatterySettingAction = when {
    backgroundKeepAlive && !ignoringBatteryOptimizations -> BatterySettingAction.RecommendUnrestricted
    !backgroundKeepAlive && ignoringBatteryOptimizations -> BatterySettingAction.RecommendOptimized
    else -> BatterySettingAction.None
}

@Composable
internal fun BatteryOptimizationButton(backgroundKeepAlive: Boolean) {
    val context = LocalContext.current
    var ignoring by remember(context) { mutableStateOf<Boolean?>(null) }
    LifecycleResumeEffect(context) {
        ignoring = runCatching {
            context.getSystemService(PowerManager::class.java)?.isIgnoringBatteryOptimizations(context.packageName)
        }.getOrNull()
        onPauseOrDispose {}
    }
    val knownIgnoring = ignoring ?: return
    val action = resolveBatterySettingAction(backgroundKeepAlive, knownIgnoring)
    if (action == BatterySettingAction.None) return
    val korean = LocalConfiguration.current.locales[0].language == "ko"
    AssistChip(
        onClick = {
            val primary = if (action == BatterySettingAction.RecommendOptimized) {
                Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null))
            } else {
                Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
            }
            val fallback = if (action == BatterySettingAction.RecommendOptimized) {
                Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
            } else {
                Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null))
            }
            runCatching { context.startActivity(primary) }
                .recoverCatching { context.startActivity(fallback) }
        },
        leadingIcon = { Icon(Icons.Outlined.Bolt, null, Modifier.size(16.dp)) },
        label = {
            Text(
                if (action == BatterySettingAction.RecommendOptimized) {
                    if (korean) "안드로이드 배터리 '최적화'로 되돌리기" else "Restore Android battery to Optimized"
                } else {
                    if (korean) "백그라운드 절전 해제" else "Unrestricted battery"
                }
            )
        },
    )
}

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
private fun SettingChip(label: String, icon: ImageVector, danger: Boolean, enabled: Boolean, skin: ProviderChatSkin?, modifier: Modifier = Modifier, onClick: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Surface(onClick = onClick, modifier = modifier, enabled = enabled, shape = skin?.chipShape ?: CircleShape,
        color = if (danger) colors.errorContainer else skin?.chip ?: colors.surfaceContainerHigh,
        contentColor = (if (danger) colors.onErrorContainer else skin?.ink ?: colors.onSurface).copy(alpha = if (enabled) 1f else .5f),
        border = BorderStroke(1.dp, if (danger) colors.error.copy(alpha = .6f) else skin?.chipBorder ?: colors.outlineVariant)) {
        Row(Modifier.padding(start = 9.dp, end = 6.dp, top = 5.dp, bottom = 5.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp)) {
            Icon(if (danger) Icons.Default.Warning else icon, null, Modifier.size(14.dp))
            Text(label, style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.Medium, maxLines = 1,
                overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false).widthIn(max = 190.dp))
            Icon(Icons.Default.KeyboardArrowDown, null, Modifier.size(14.dp))
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun OptionSheet(
    title: String, sections: List<Section>, enabled: Boolean, hint: String?, skin: ProviderChatSkin?, onDismiss: () -> Unit,
) {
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
                    Row(Modifier.fillMaxWidth().clip(MaterialTheme.shapes.medium)
                        .selectable(selected, enabled = enabled, role = Role.RadioButton) {
                            choose(section, choice)
                        }.padding(horizontal = 12.dp, vertical = 11.dp),
                        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        Column(Modifier.weight(1f)) {
                            Text(choice.label, style = MaterialTheme.typography.bodyLarge,
                                color = MaterialTheme.colorScheme.onSurface.copy(alpha = if (enabled) 1f else .5f))
                            choice.note?.let {
                                Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    maxLines = 2, overflow = TextOverflow.Ellipsis)
                            }
                        }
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
}

/**
 * Without approval access the Mac only permits attended modes and rejects looser settings.
 * Compare against applied settings so a pending change can still be undone before sending.
 */
internal class RibbonPermissions(private val allowApprovals: Boolean, applied: ProviderSettings?) {
    private val codex = applied as? ProviderSettings.Codex
    private val claude = applied as? ProviderSettings.Claude
    private val attendedSandboxes = listOf("read-only", "workspace-write")
    private val attendedPolicies = listOf("untrusted", "on-request", "on-failure")

    // The Mac checks the committed thread before applying a SendTurn override.
    val requiresMacChange = !allowApprovals && codex != null && codex.apiCreditAccountId == null &&
        (codex.sandboxMode?.let { it !in attendedSandboxes } == true ||
            codex.approvalPolicy?.let { it !in attendedPolicies } == true)

    // A running turn can have been started on the Mac with permissions the phone lacks.
    val allowsNextTurn = applied?.apiCreditAccountId == null && (allowApprovals || when (applied) {
        is ProviderSettings.Claude -> SettingsRules.forApprovalScope(applied, false) == applied
        is ProviderSettings.Antigravity -> applied.mode !in listOf("auto", "accept-edits", "bypass-permissions")
        else -> !requiresMacChange
    })

    private fun choices(values: List<String>, attended: List<String>, current: String?): List<String> {
        if (requiresMacChange) return emptyList()
        if (allowApprovals) return values.distinct()
        val limit = current?.let { attended.indexOf(it) }?.takeIf { it >= 0 } ?: attended.lastIndex
        return values.distinct().filter { attended.indexOf(it) in 0..limit }
    }

    fun sandboxes(values: List<String>) = choices(values.ifEmpty { listOf("danger-full-access", "workspace-write", "read-only") },
        attendedSandboxes, codex?.sandboxMode)
    fun policies(values: List<String>) = choices(values.ifEmpty { listOf("never", "on-request", "untrusted") },
        attendedPolicies, codex?.let { it.approvalPolicy ?: "on-request" })
    fun modes(values: List<String>) = choices(values, listOf("plan", "default"), claude?.permissionMode)
}

internal fun ribbonModel(
    settings: ProviderSettings, models: List<ModelOption>, fallback: String?, id: String? = settings.model,
): ModelOption? {
    if (id != null) return models.find { it.id == id }
    if (!fallback.isNullOrBlank()) {
        // An inherited Codex model missing from the catalog cannot borrow the default's tiers.
        if (settings is ProviderSettings.Codex) return models.find { it.id == fallback }
        if (settings is ProviderSettings.Antigravity && settings.model == null) {
            models.find { it.id == fallback }?.let { return it }
        }
    }
    return models.find { it.isDefault }
}

internal fun ProviderSettings.Codex.selectModel(id: String?, models: List<ModelOption>, fallback: String?): ProviderSettings.Codex {
    val tiers = ribbonModel(this, models, fallback, id)?.serviceTiers.orEmpty()
    return copy(model = id, serviceTier = serviceTier?.takeIf { tier -> tiers.any { it.id == tier } })
}

/**
 * The provider controls: a `Model · Effort` chip, a permissions chip, and a Speed
 * chip only when the selected model offers tiers. Each opens a sheet listing
 * every option with the current one checked. With a [skin] the chips and
 * sheets take the provider's shapes and colours; without one they are neutral.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SettingsRibbon(
    settings: ProviderSettings, capability: ProviderCapabilities?, enabled: Boolean, allowApprovals: Boolean,
    rateLimit: LiveRateLimit? = null, appliesNextTurn: Boolean = false, modifier: Modifier = Modifier,
    skin: ProviderChatSkin? = null, runningModel: String? = null, compact: Boolean = false, expanded: Boolean = true,
    permissions: RibbonPermissions = RibbonPermissions(allowApprovals, null),
    onChange: (ProviderSettings) -> Unit,
) {
    val models = capability?.models.orEmpty()
    val model = ribbonModel(settings, models, runningModel)
    val names = remember(models) { models.associate { it.id to it.displayName } }
    var sheet by rememberSaveable { mutableStateOf<String?>(null) }

    val defaultLabel = stringResource(R.string.option_default)
    val defaultModel = Choice(null, defaultLabel, ribbonModel(settings, models, runningModel, id = null)?.displayName)
    // The Mac lists a Claude alias and its full id side by side; one row stands for both.
    val modelChoices = remember(settings, models) {
        when (settings) {
            // Hardcoded aliases only stand in until the Mac advertises its live catalog.
            is ProviderSettings.Claude -> {
                val fallback = if (models.isEmpty()) listOf("fable", "opus", "sonnet") else emptyList<String>()
                SettingsRules.dedupeModels(models.map { it.id } + fallback, settings.model, names)
            }
            else -> models.map { it.id }.distinct()
        }.map { id -> Choice(id, SettingsRules.modelName(id, names), models.find { it.id == id }?.description) }
    }
    val efforts = when (settings) {
        is ProviderSettings.Codex -> model?.supportedEfforts.orEmpty()
        is ProviderSettings.Claude -> model?.supportedEfforts ?: SettingsRules.claudeEfforts
        is ProviderSettings.Antigravity -> model?.supportedEfforts.orEmpty()
    }
    val effortChoices = listOf(Choice(null, defaultLabel, model?.defaultEffort?.let { valueLabel(it) })) +
        efforts.distinct().map { Choice(it, valueLabel(it)) }

    val modelSection = Section(stringResource(R.string.setting_model), when (settings) {
        is ProviderSettings.Antigravity -> settings.model ?: model?.id
        else -> settings.model
    }, listOf(defaultModel) + modelChoices) { id ->
        onChange(when (settings) {
            // The chosen effort stays, for when a model that has it is picked again.
            is ProviderSettings.Codex -> settings.selectModel(id, models, runningModel)
            is ProviderSettings.Claude -> settings.copy(model = id)
            is ProviderSettings.Antigravity -> settings.copy(model = id)
        })
    }
    val effort = SettingsRules.effectiveEffort(settings.effort, efforts, model?.defaultEffort)
    val effortSection = Section(stringResource(R.string.setting_effort), effort.takeIf { settings.effort != null }, effortChoices) { chosen ->
        onChange(when (settings) {
            is ProviderSettings.Codex -> settings.copy(effort = chosen)
            is ProviderSettings.Claude -> settings.copy(effort = chosen)
            is ProviderSettings.Antigravity -> settings.copy(effort = chosen)
        })
    }

    val modelLabel = when (settings) {
        is ProviderSettings.Antigravity -> settings.model ?: model?.id
        else -> settings.model
    // With nothing chosen, the chip names the model the thread is actually running.
    }?.let { SettingsRules.modelName(it, names) } ?: runningModel?.takeIf { it.isNotBlank() }?.let { SettingsRules.modelName(it, names) }
        ?: model?.displayName ?: stringResource(R.string.model_default)
    val effortLabel = effort?.let { valueLabel(it) }

    val accessSections: List<Section>
    val accessLabel: String
    val accessDanger: Boolean
    when (settings) {
        is ProviderSettings.Codex -> {
            val sandboxes = capability?.sandboxModes.orEmpty()
            val policies = capability?.approvalPolicies.orEmpty()
            val currentSandbox = settings.sandboxMode ?: if (allowApprovals) "danger-full-access" else "workspace-write"
            val currentPolicy = settings.approvalPolicy ?: if (allowApprovals) "never" else "on-request"
            accessSections = listOf(
                Section(stringResource(R.string.setting_sandbox), currentSandbox,
                    permissions.sandboxes(sandboxes).map { Choice(it, valueLabel(it)) }) {
                    onChange(settings.copy(sandboxMode = it))
                },
                Section(stringResource(R.string.setting_approval), currentPolicy,
                    permissions.policies(policies).map { Choice(it, valueLabel(it)) }) {
                    onChange(settings.copy(approvalPolicy = it))
                },
            )
            accessLabel = listOfNotNull(valueLabel(currentSandbox), valueLabel(currentPolicy)).joinToString(" · ")
            accessDanger = false
        }
        is ProviderSettings.Claude -> {
            val modes = capability?.permissionModes.orEmpty().ifEmpty { listOf("bypassPermissions", "auto", "dontAsk", "acceptEdits", "plan", "default") }
            val currentMode = settings.permissionMode ?: if (allowApprovals) "bypassPermissions" else "default"
            accessSections = listOf(
                Section(stringResource(R.string.setting_permission), currentMode,
                    permissions.modes(modes).map { Choice(it, valueLabel(it)) }) {
                    onChange(settings.copy(permissionMode = it))
                },
            )
            accessLabel = valueLabel(currentMode)
            accessDanger = false
        }
        is ProviderSettings.Antigravity -> {
            val modes = if (allowApprovals) listOf("auto", "accept-edits", "plan", "default") else listOf("plan")
            val currentMode = settings.mode ?: if (allowApprovals) "auto" else "plan"
            accessSections = listOf(
                Section(stringResource(R.string.setting_mode), currentMode,
                    modes.map { Choice(it, valueLabel(it), dangerous = false) }) {
                    onChange(settings.copy(mode = it))
                },
            )
            accessLabel = valueLabel(currentMode)
            accessDanger = false
        }
    }

    val tiers = (settings as? ProviderSettings.Codex)?.let { model?.serviceTiers }.orEmpty()
    @Composable fun tierLabel(tier: ServiceTierOption) =
        if (tier.id in setOf("priority", "fast", "ultrafast", "flex")) valueLabel(tier.id) else tier.name
    val standard = stringResource(R.string.speed_standard)
    val currentTier = (settings as? ProviderSettings.Codex)?.serviceTier

    val modelSummary = listOfNotNull(modelLabel, effortLabel).joinToString(" · ")
    val speedLabel = tiers.find { it.id == currentTier }?.let { tierLabel(it) } ?: standard
    val showAccess = !permissions.requiresMacChange && accessSections.isNotEmpty()
    val usage: @Composable () -> Unit = {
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
    if (compact && skin != null) {
        val title = stringResource(R.string.composer_preferences)
        Row(modifier.height(48.dp).clip(CircleShape).clickable(role = Role.Button) { sheet = "controls" }
            .padding(horizontal = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterHorizontally)) {
            Icon(Icons.Default.Tune, title, Modifier.size(22.dp), tint = skin.ink)
            if (expanded) {
                Text(modelSummary, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.labelLarge,
                    maxLines = 1, overflow = TextOverflow.Ellipsis)
                Icon(Icons.Default.KeyboardArrowDown, null, Modifier.size(18.dp), tint = skin.inkMuted)
            }
        }
        if (sheet == "controls") {
            ModalBottomSheet(onDismissRequest = { sheet = null }, containerColor = skin.sheet, contentColor = skin.ink,
                sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
                Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(horizontal = 16.dp).padding(bottom = 24.dp)) {
                    Text(title, Modifier.padding(horizontal = 8.dp, vertical = 6.dp), style = MaterialTheme.typography.titleLarge)
                    if (hint != null) Text(hint, Modifier.padding(horizontal = 8.dp), color = skin.inkMuted)
                    @Composable fun entry(id: String, icon: ImageVector, label: String, value: String) {
                        Row(Modifier.fillMaxWidth().heightIn(min = 64.dp).clip(MaterialTheme.shapes.medium)
                            .clickable(role = Role.Button) { sheet = id }.padding(horizontal = 8.dp, vertical = 12.dp),
                            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(14.dp)) {
                            Icon(icon, null, tint = skin.accentInk)
                            Column(Modifier.weight(1f)) {
                                Text(label, style = MaterialTheme.typography.labelMedium, color = skin.inkMuted)
                                Text(value, style = MaterialTheme.typography.bodyLarge)
                            }
                            Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, tint = skin.inkMuted)
                        }
                    }
                    entry("model", Icons.Outlined.Memory, stringResource(if (efforts.isEmpty()) R.string.setting_model else R.string.sheet_model_effort), modelSummary)
                    if (showAccess) entry("access", Icons.Outlined.Shield,
                        stringResource(if (settings is ProviderSettings.Codex) R.string.sheet_access else if (settings is ProviderSettings.Claude) R.string.setting_permission else R.string.setting_mode), accessLabel)
                    if (tiers.isNotEmpty()) entry("speed", Icons.Outlined.Bolt, stringResource(R.string.setting_speed), speedLabel)
                    usage()
                }
            }
        }
    } else {
        Row(modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically) {
            SettingChip(modelSummary, Icons.Outlined.Memory, false, enabled, skin) { sheet = "model" }
            if (showAccess) SettingChip(accessLabel, Icons.Outlined.Shield, accessDanger, enabled, skin) { sheet = "access" }
            if (tiers.isNotEmpty()) SettingChip(speedLabel, Icons.Outlined.Bolt, false, enabled, skin) { sheet = "speed" }
            usage()
        }
    }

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

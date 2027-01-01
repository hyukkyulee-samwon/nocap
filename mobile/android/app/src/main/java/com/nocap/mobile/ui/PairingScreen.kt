package com.nocap.mobile.ui

import android.os.Build
import android.provider.Settings
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import com.google.zxing.client.android.Intents
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import com.nocap.mobile.R
import com.nocap.mobile.core.PairingInvite
import com.nocap.mobile.core.PairingUriParser
import kotlinx.coroutines.launch

// Keep the fallback form on screen if the service restores the Mac after typing starts.
internal fun SessionUi.manualPairingEdit(open: () -> Unit, edit: (String) -> Unit): (String) -> Unit = { value ->
    if (!openPairing) open()
    edit(value)
}

@Composable
fun PairingScreen(session: SessionUi, connectionStatus: String, studio: NocapViewModel) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val snackbar = remember { SnackbarHostState() }
    // rememberSaveable keeps what was typed across rotation; a new invite from a link replaces it.
    var endpoint by rememberSaveable(session.invite) { mutableStateOf(session.invite?.endpoint.orEmpty()) }
    var code by rememberSaveable(session.invite) { mutableStateOf(session.invite?.code.orEmpty()) }
    var device by rememberSaveable {
        mutableStateOf(DeviceNames.friendly(
            runCatching { Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME) }.getOrNull(),
            Build.MANUFACTURER, Build.MODEL))
    }
    var link by rememberSaveable(session.invite) { mutableStateOf("") }
    var error by rememberSaveable(session.invite) { mutableStateOf<String?>(null) }
    var manual by rememberSaveable { mutableStateOf(false) }
    var showGuide by rememberSaveable { mutableStateOf(false) }
    val editable = !session.busy
    val reconnected = session.paired && session.openPairing && connectionStatus == "connected"
    val scanCancelled = stringResource(R.string.scan_cancelled)
    val cameraDenied = stringResource(R.string.scan_camera_denied)
    val resources = context.resources

    fun pair(invite: PairingInvite) {
        error = null
        studio.pairAndConnect(invite, device)
    }

    fun applyPairingLink(value: String) {
        val parsed = try {
            PairingUriParser.parse(value)
        } catch (failure: IllegalArgumentException) {
            error = resources.getString(pairingProblemRes(failure))
            return
        }
        endpoint = parsed.endpoint
        code = parsed.code
        link = ""
        error = null
        pair(parsed)
    }

    val scanner = rememberLauncherForActivityResult(ScanContract()) { result ->
        val scanned = result.contents
        when {
            scanned != null -> applyPairingLink(scanned)
            // The scanner closes without a result both when the user backs out and when camera access is refused.
            result.originalIntent?.getBooleanExtra(Intents.Scan.MISSING_CAMERA_PERMISSION, false) == true -> {
                error = cameraDenied
                manual = true
                scope.launch { snackbar.showSnackbar(cameraDenied) }
            }
            else -> scope.launch { snackbar.showSnackbar(scanCancelled) }
        }
    }
    BackHandler(enabled = session.paired && editable, onBack = studio::closeInvite)

    val tokens = LocalInstrumentTokens.current
    Box(Modifier.fillMaxSize().background(tokens.background), contentAlignment = Alignment.TopCenter) {
        Column(Modifier.widthIn(max = 520.dp).fillMaxWidth().verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp, vertical = 24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                HardwareLed(tokens.signalOrange)
                InstrumentLabel(if (betaBuild) "nocap  /  ${tr("베타", "Beta")}  /  Mac link" else "nocap  /  Mac link")
            }
            Text(stringResource(R.string.pairing_title), style = MaterialTheme.typography.headlineMedium,
                fontWeight = FontWeight.SemiBold, color = tokens.ink)
            if (reconnected) {
                InstrumentModule(active = true, accent = StatusColors.Done) {
                    Text(stringResource(R.string.mac_reconnected), style = MaterialTheme.typography.titleMedium)
                    InstrumentKey(onClick = studio::closeInvite, enabled = editable, modifier = Modifier.fillMaxWidth()) {
                        Text(stringResource(R.string.back_to_studio))
                    }
                }
            }
            // A pairing link offers its own confirm action before the scanner.
            session.invite?.let { invite ->
                InstrumentModule(active = true) {
                    InstrumentLabel(stringResource(R.string.invite_ready))
                    InstrumentWell {
                        Text(invite.endpoint, style = MaterialTheme.typography.bodySmall, color = tokens.mutedInk)
                    }
                    InstrumentKey(modifier = Modifier.fillMaxWidth(), enabled = editable && device.isNotBlank(),
                        primary = true, onClick = { pair(invite) }) {
                        Text(stringResource(if (session.busy) R.string.pairing_connecting else R.string.pair_and_connect))
                    }
                }
            }
            InstrumentModule {
                Text(stringResource(R.string.pairing_help), style = MaterialTheme.typography.bodyMedium, color = tokens.mutedInk)
                InstrumentKey(
                    modifier = Modifier.fillMaxWidth().heightIn(min = 56.dp), enabled = editable,
                    primary = session.invite == null,
                    onClick = {
                        scanner.launch(ScanOptions().apply {
                            setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                            setPrompt(resources.getString(R.string.scan_prompt))
                            setBeepEnabled(false)
                            setOrientationLocked(false)
                        })
                    },
                ) {
                    Icon(Icons.Default.QrCodeScanner, null)
                    Spacer(Modifier.width(10.dp))
                    Text(stringResource(if (session.busy) R.string.pairing_connecting else R.string.scan_qr),
                        style = MaterialTheme.typography.titleMedium)
                }
            }
            (error ?: session.error)?.let { Text(errorText(it), color = MaterialTheme.colorScheme.error) }

            InstrumentModule {
                Row(
                    Modifier.fillMaxWidth().clickable(role = Role.Button) { manual = !manual }.heightIn(min = 48.dp),
                    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    HardwareLed(tokens.signalOrange, lit = manual)
                    Column(Modifier.weight(1f)) {
                        InstrumentLabel(stringResource(R.string.manual_setup))
                        Text(stringResource(R.string.manual_setup_hint), style = MaterialTheme.typography.bodySmall,
                            color = tokens.mutedInk)
                    }
                    Icon(if (manual) Icons.Default.KeyboardArrowUp else Icons.Default.KeyboardArrowDown, null)
                }
                AnimatedVisibility(visible = manual) {
                    InstrumentWell(spacing = 10.dp) {
                        // Shown as typed: a masked link cannot be checked, and its code works only once.
                        OutlinedTextField(link, session.manualPairingEdit(studio::openPairing) { link = it }, Modifier.fillMaxWidth(),
                            label = { Text(stringResource(R.string.pairing_link)) },
                            placeholder = { Text("nocap://pair?…") }, singleLine = true, enabled = editable,
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, autoCorrectEnabled = false),
                            trailingIcon = {
                                TextButton(enabled = link.isNotBlank() && editable, onClick = {
                                    applyPairingLink(link)
                                }) { Text(stringResource(R.string.use_link)) }
                            })
                        HorizontalDivider(Modifier.padding(vertical = 2.dp))
                        OutlinedTextField(endpoint, session.manualPairingEdit(studio::openPairing) { endpoint = it }, Modifier.fillMaxWidth(), singleLine = true,
                            label = { Text(stringResource(R.string.mac_endpoint)) }, placeholder = { Text("https://….trycloudflare.com") },
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, autoCorrectEnabled = false), enabled = editable)
                        OutlinedTextField(code, session.manualPairingEdit(studio::openPairing) { code = it }, Modifier.fillMaxWidth(), singleLine = true,
                            label = { Text(stringResource(R.string.pairing_code)) }, visualTransformation = PasswordVisualTransformation(),
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password), enabled = editable)
                        OutlinedTextField(device, session.manualPairingEdit(studio::openPairing) { device = it }, Modifier.fillMaxWidth(), singleLine = true,
                            label = { Text(stringResource(R.string.device_name)) }, enabled = editable)
                        InstrumentKey(primary = true, modifier = Modifier.fillMaxWidth(), enabled = editable && endpoint.isNotBlank() &&
                            code.isNotBlank() && device.isNotBlank(), onClick = {
                                val address = try {
                                    PairingUriParser.validateEndpoint(endpoint)
                                } catch (failure: IllegalArgumentException) {
                                    error = resources.getString(pairingProblemRes(failure))
                                    return@InstrumentKey
                                }
                                pair(PairingInvite(address, code))
                            }) { Text(stringResource(if (session.busy) R.string.pairing_connecting else R.string.pair_and_connect)) }
                    }
                }
            }
            if (session.paired && !reconnected) TextButton(onClick = studio::closeInvite, enabled = editable) {
                Text(stringResource(R.string.back_to_studio))
            }
            TextButton(onClick = { showGuide = !showGuide }) { Text(stringResource(R.string.tailscale_guide_title)) }
            if (showGuide) InstrumentWell {
                Text(stringResource(R.string.tailscale_guide_body), style = MaterialTheme.typography.bodySmall, color = tokens.mutedInk)
            }
        }
        SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).padding(12.dp))
    }

    session.replacement?.let { invite ->
        val canReplace = invite.endpoint in studio.configuredEndpoints
        AlertDialog(onDismissRequest = studio::cancelReplacement, title = { Text(tr("컴퓨터 추가", "Add computer")) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text(invite.endpoint)
                    Text(tr("지금 컴퓨터는 저장해 두고 새 컴퓨터로 전환합니다.", "Keep this computer paired and switch to the new one."))
                    if (canReplace) TextButton(enabled = editable && session.paired, onClick = {
                        studio.pairAndConnect(invite, device, confirmed = true, add = false)
                    }) { Text(tr("현재 연결과 초안 삭제 후 다시 페어링", "Replace current pairing and remove drafts")) }
                }
            },
            confirmButton = {
                InstrumentKey(primary = true, enabled = editable && session.paired, onClick = {
                    studio.pairAndConnect(invite, device, confirmed = true)
                }) { Text(tr("추가", "Add")) }
            },
            dismissButton = { TextButton(onClick = studio::cancelReplacement) { Text(stringResource(R.string.cancel)) } })
    }
}

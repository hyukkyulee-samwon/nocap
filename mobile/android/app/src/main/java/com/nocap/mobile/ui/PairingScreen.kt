package com.nocap.mobile.ui

import android.os.Build
import android.provider.Settings
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.BorderStroke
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
    // A parsed invite waiting for the user to confirm replacing the current pairing.
    var replacing by remember { mutableStateOf<PairingInvite?>(null) }
    val editable = !session.busy
    val reconnected = session.paired && session.openPairing && connectionStatus == "connected"
    val scanCancelled = stringResource(R.string.scan_cancelled)
    val cameraDenied = stringResource(R.string.scan_camera_denied)
    val resources = context.resources

    fun pair(invite: PairingInvite) {
        error = null
        if (session.paired) replacing = invite else studio.pairAndConnect(invite.endpoint, invite.code, device)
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

    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.TopCenter) {
        Column(Modifier.widthIn(max = 520.dp).fillMaxWidth().verticalScroll(rememberScrollState())
            .padding(horizontal = 22.dp, vertical = 24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("nocap", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Black)
            if (reconnected) {
                Surface(shape = MaterialTheme.shapes.large, color = StatusColors.Done.copy(alpha = .16f)) {
                    Column(Modifier.fillMaxWidth().padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(stringResource(R.string.mac_reconnected), style = MaterialTheme.typography.titleMedium,
                            color = MaterialTheme.colorScheme.onSurface)
                        Button(onClick = studio::closeInvite, enabled = editable, modifier = Modifier.fillMaxWidth()) {
                            Text(stringResource(R.string.back_to_studio))
                        }
                    }
                }
            }
            Text(stringResource(R.string.pairing_title), style = MaterialTheme.typography.headlineMedium)
            Text(stringResource(R.string.pairing_help), color = MaterialTheme.colorScheme.onSurfaceVariant)
            // Opened from a nocap://pair link: the invite is already filled in, so offer it first.
            session.invite?.let { invite ->
                Surface(shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.surfaceContainerHigh) {
                    Column(Modifier.fillMaxWidth().padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(stringResource(R.string.invite_ready), style = MaterialTheme.typography.titleSmall)
                        Text(invite.endpoint, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        Button(modifier = Modifier.fillMaxWidth(), enabled = editable && device.isNotBlank(),
                            onClick = { pair(invite) }) {
                            Text(stringResource(if (session.busy) R.string.pairing_connecting else R.string.pair_and_connect))
                        }
                    }
                }
            }
            Button(modifier = Modifier.fillMaxWidth().heightIn(min = 60.dp), enabled = editable, shape = MaterialTheme.shapes.large, onClick = {
                scanner.launch(ScanOptions().apply {
                    setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                    setPrompt(resources.getString(R.string.scan_prompt))
                    setBeepEnabled(false)
                    setOrientationLocked(false)
                })
            }) {
                Icon(Icons.Default.QrCodeScanner, null)
                Spacer(Modifier.width(10.dp))
                Text(stringResource(if (session.busy) R.string.pairing_connecting else R.string.scan_qr),
                    style = MaterialTheme.typography.titleMedium)
            }
            (error ?: session.error)?.let { Text(errorText(it), color = MaterialTheme.colorScheme.error) }

            Surface(shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.surface,
                border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant)) {
                Column {
                    Surface(onClick = { manual = !manual }, color = MaterialTheme.colorScheme.surface) {
                        Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 14.dp), verticalAlignment = Alignment.CenterVertically) {
                            Column(Modifier.weight(1f)) {
                                Text(stringResource(R.string.manual_setup), style = MaterialTheme.typography.titleSmall)
                                Text(stringResource(R.string.manual_setup_hint), style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                            Icon(if (manual) Icons.Default.KeyboardArrowUp else Icons.Default.KeyboardArrowDown, null)
                        }
                    }
                    AnimatedVisibility(manual) {
                        Column(Modifier.padding(start = 16.dp, end = 16.dp, bottom = 16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                            // Shown as typed: a masked link cannot be checked, and its code works only once.
                            OutlinedTextField(link, { link = it }, Modifier.fillMaxWidth(), label = { Text(stringResource(R.string.pairing_link)) },
                                placeholder = { Text("nocap://pair?…") }, singleLine = true, enabled = editable,
                                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, autoCorrectEnabled = false),
                                trailingIcon = {
                                    TextButton(enabled = link.isNotBlank() && editable, onClick = {
                                        applyPairingLink(link)
                                    }) { Text(stringResource(R.string.use_link)) }
                                })
                            HorizontalDivider(Modifier.padding(vertical = 2.dp))
                            OutlinedTextField(endpoint, { endpoint = it }, Modifier.fillMaxWidth(), singleLine = true,
                                label = { Text(stringResource(R.string.mac_endpoint)) }, placeholder = { Text("https://….trycloudflare.com") },
                                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, autoCorrectEnabled = false), enabled = editable)
                            OutlinedTextField(code, { code = it }, Modifier.fillMaxWidth(), singleLine = true,
                                label = { Text(stringResource(R.string.pairing_code)) }, visualTransformation = PasswordVisualTransformation(),
                                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password), enabled = editable)
                            OutlinedTextField(device, { device = it }, Modifier.fillMaxWidth(), singleLine = true,
                                label = { Text(stringResource(R.string.device_name)) }, enabled = editable)
                            FilledTonalButton(modifier = Modifier.fillMaxWidth(), enabled = editable && endpoint.isNotBlank() &&
                                code.isNotBlank() && device.isNotBlank(), onClick = {
                                    val address = try {
                                        PairingUriParser.validateEndpoint(endpoint)
                                    } catch (failure: IllegalArgumentException) {
                                        error = resources.getString(pairingProblemRes(failure))
                                        return@FilledTonalButton
                                    }
                                    pair(PairingInvite(address, code))
                                }) { Text(stringResource(if (session.busy) R.string.pairing_connecting else R.string.pair_and_connect)) }
                        }
                    }
                }
            }
            if (session.paired && !reconnected) TextButton(onClick = studio::closeInvite, enabled = editable) { Text(stringResource(R.string.back_to_studio)) }
            TextButton(onClick = { showGuide = !showGuide }) { Text(stringResource(R.string.tailscale_guide_title)) }
            if (showGuide) Text(stringResource(R.string.tailscale_guide_body), style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).padding(12.dp))
    }

    replacing?.let { invite ->
        AlertDialog(onDismissRequest = { replacing = null }, title = { Text(stringResource(R.string.replace_pairing_title)) },
            text = { Text(stringResource(R.string.replace_pairing_body)) },
            confirmButton = {
                TextButton(onClick = {
                    replacing = null
                    studio.pairAndConnect(invite.endpoint, invite.code, device)
                }) { Text(stringResource(R.string.replace_pairing_action)) }
            },
            dismissButton = { TextButton(onClick = { replacing = null }) { Text(stringResource(R.string.cancel)) } })
    }
}

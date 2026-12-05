package com.nocap.mobile.ui

import android.os.Build
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import com.nocap.mobile.core.PairingUriParser

@Composable
fun PairingScreen(session: SessionUi, studio: NocapViewModel) {
    var endpoint by remember(session.invite) { mutableStateOf(session.invite?.endpoint.orEmpty()) }
    var code by remember(session.invite) { mutableStateOf(session.invite?.code.orEmpty()) }
    var device by rememberSaveable { mutableStateOf(Build.MODEL.orEmpty().ifBlank { "Android" }) }
    var link by remember(session.invite) { mutableStateOf("") }
    var error by remember(session.invite) { mutableStateOf<String?>(null) }
    var showGuide by remember { mutableStateOf(false) }
    val editable = !session.busy

    fun applyPairingLink(value: String, connect: Boolean) {
        val parsed = try {
            PairingUriParser.parse(value)
        } catch (failure: IllegalArgumentException) {
            error = failure.message ?: "Invalid pairing link"
            return
        }
        endpoint = parsed.endpoint
        code = parsed.code
        link = ""
        error = null
        if (connect) studio.pairAndConnect(parsed.endpoint, parsed.code, device) else studio.clearError()
    }

    val scanner = rememberLauncherForActivityResult(ScanContract()) { result ->
        result.contents?.let { applyPairingLink(it, connect = true) }
    }
    BackHandler(enabled = session.paired && editable, onBack = studio::closeInvite)

    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.TopCenter) {
        Column(Modifier.widthIn(max = 520.dp).fillMaxWidth().verticalScroll(rememberScrollState())
            .padding(horizontal = 22.dp, vertical = 24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("nocap", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Black)
            Text("Pair with your Mac", style = MaterialTheme.typography.headlineMedium)
            Text("Create a one-time invite in the remote settings on your Mac.",
                color = MaterialTheme.colorScheme.onSurfaceVariant)
            Button(modifier = Modifier.fillMaxWidth(), enabled = editable, onClick = {
                scanner.launch(ScanOptions().apply {
                    setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                    setPrompt("Scan the QR code from nocap on your Mac")
                    setBeepEnabled(false)
                    setOrientationLocked(false)
                })
            }) { Text("Scan QR code") }
            error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
            OutlinedTextField(link, { link = it }, Modifier.fillMaxWidth(), label = { Text("Pairing link") },
                placeholder = { Text("nocap://pair?…") }, singleLine = true, enabled = editable,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                visualTransformation = PasswordVisualTransformation(),
                trailingIcon = {
                    TextButton(enabled = link.isNotBlank() && editable, onClick = {
                        applyPairingLink(link, connect = false)
                    }) { Text("Use link") }
                })
            HorizontalDivider(Modifier.padding(vertical = 4.dp))
            OutlinedTextField(endpoint, { endpoint = it }, Modifier.fillMaxWidth(), singleLine = true,
                label = { Text("Mac endpoint") }, placeholder = { Text("https://your-mac.ts.net") },
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri), enabled = editable)
            OutlinedTextField(code, { code = it }, Modifier.fillMaxWidth(), singleLine = true,
                label = { Text("One-time pairing code") }, visualTransformation = PasswordVisualTransformation(),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password), enabled = editable)
            OutlinedTextField(device, { device = it }, Modifier.fillMaxWidth(), singleLine = true,
                label = { Text("Device name") }, enabled = editable)
            if (error == null) session.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
            Button(modifier = Modifier.fillMaxWidth(), enabled = editable && endpoint.isNotBlank() &&
                code.isNotBlank() && device.isNotBlank(), onClick = {
                    error = null
                    studio.pairAndConnect(endpoint, code, device)
                }) { Text(if (session.busy) "Connecting…" else "Pair and connect") }
            if (session.paired) TextButton(onClick = studio::closeInvite, enabled = editable) { Text("Back to studio") }
            TextButton(onClick = { showGuide = !showGuide }) { Text("Connecting with Tailscale") }
            if (showGuide) Text(
                "Connect Android and your Mac to the same tailnet. Enable remote access in nocap on the Mac. " +
                    "Use its suggested endpoint, such as http://100.64.0.1:4748, or the HTTPS address from Tailscale Serve.",
                style = MaterialTheme.typography.bodySmall)
        }
    }
}

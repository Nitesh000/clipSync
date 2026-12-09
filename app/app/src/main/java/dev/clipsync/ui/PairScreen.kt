package dev.clipsync.ui

import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.consumeWindowInsets
import android.widget.Toast
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning
import dev.clipsync.core.LanAddress
import dev.clipsync.app
import dev.clipsync.core.PairLink
import dev.clipsync.core.PairState

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun PairScreen(initialLink: String?, onClose: () -> Unit) {
    val context = LocalContext.current
    val pairing = context.app.pairing
    val state by pairing.state.collectAsStateWithLifecycle()
    var link by rememberSaveable { mutableStateOf(initialLink.orEmpty()) }
    var address by rememberSaveable { mutableStateOf("") }

    fun start(raw: String) {
        val parsed = PairLink.parse(raw)
        if (parsed == null) {
            Toast.makeText(context, "That isn't a valid ClipSync pairing code.", Toast.LENGTH_SHORT).show()
            return
        }
        // "192.168.1.6:57889", "[fe80::1]:57889", or just the address (the code's port is used).
        val typed = LanAddress.parseHostPort(address)
        pairing.start(parsed, typed?.first, typed?.second ?: parsed.port)
    }

    LaunchedEffect(initialLink) {
        if (!initialLink.isNullOrBlank()) start(initialLink)
    }
    DisposableEffect(Unit) { onDispose { pairing.reset() } }

    val busy = state is PairState.Searching || state is PairState.Connecting || state is PairState.AwaitingConfirmation

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Pair with your Mac") },
                navigationIcon = {
                    IconButton(onClick = { pairing.cancel(); onClose() }) { Icon(Icons.Filled.Close, contentDescription = "Close") }
                },
            )
        },
    ) { inner ->
        Column(
            // imePadding: shrink above the keyboard so the field being typed in scrolls into view.
            Modifier.padding(inner).consumeWindowInsets(inner).imePadding().fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Text(
                "On your Mac, choose “Pair New Device…” from the ClipSync menu bar icon, then scan the QR code it shows. " +
                    "Keep both devices on the same Wi-Fi.",
                style = MaterialTheme.typography.bodyMedium,
            )
            Button(
                enabled = !busy,
                modifier = Modifier.fillMaxWidth(),
                onClick = {
                    val options = GmsBarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build()
                    GmsBarcodeScanning.getClient(context, options).startScan()
                        .addOnSuccessListener { code ->
                            code.rawValue?.let {
                                link = it
                                start(it)
                            }
                        }
                        .addOnFailureListener {
                            Toast.makeText(context, "Couldn't open the scanner. Paste the pairing link below instead.", Toast.LENGTH_LONG).show()
                        }
                },
            ) { Text("Scan QR code") }

            StatusCard(state, onDone = onClose)

            HorizontalDivider()
            Text("Can't scan?", style = MaterialTheme.typography.titleSmall)
            OutlinedTextField(
                value = link,
                onValueChange = { link = it.trim() },
                label = { Text("Pairing link from your Mac") },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
            )
            OutlinedTextField(
                value = address,
                onValueChange = { address = it.trim() },
                label = { Text("Mac's address (optional)") },
                supportingText = { Text("For example 192.168.1.20:52000. Only needed if your Mac isn't found automatically.") },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
            )
            OutlinedButton(enabled = !busy && link.isNotBlank(), onClick = { start(link) }, modifier = Modifier.fillMaxWidth()) {
                Text("Pair")
            }
        }
    }
}

@Composable
private fun StatusCard(state: PairState, onDone: () -> Unit) {
    if (state is PairState.Idle) return
    Card(Modifier.fillMaxWidth()) {
        Row(Modifier.padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
            val spinning = state !is PairState.Paired && state !is PairState.Failed
            if (spinning) {
                CircularProgressIndicator(Modifier.size(24.dp), strokeWidth = 3.dp)
                Spacer(Modifier.width(16.dp))
            }
            Column(Modifier.weight(1f)) {
                Text(
                    when (state) {
                        PairState.Searching -> "Looking for your Mac…"
                        is PairState.Connecting -> "Connecting to ${state.address}…"
                        is PairState.AwaitingConfirmation -> "Confirm on ${state.serverName}"
                        is PairState.Paired -> "Paired with ${state.serverName}"
                        is PairState.Failed -> "Pairing failed"
                        PairState.Idle -> ""
                    },
                    style = MaterialTheme.typography.titleSmall,
                )
                when (state) {
                    is PairState.AwaitingConfirmation -> Text("Accept the request on your Mac to finish pairing.")
                    is PairState.Failed -> Text(state.message, color = MaterialTheme.colorScheme.error)
                    else -> Unit
                }
            }
            if (state is PairState.Paired) Button(onClick = onDone) { Text("Done") }
        }
    }
}

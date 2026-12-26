package io.github.mertcetn.quicshare

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Devices
import androidx.compose.material.icons.filled.Link
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.SwapHoriz
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import io.github.mertcetn.quicshare.ui.QuicShareTheme

class MainActivity : ComponentActivity() {

    private val requestNotifPermission =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            requestNotifPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
        }

        val repo = (application as QuicShareApp).repository
        setContent {
            QuicShareTheme {
                QuicShareMainScreen(repo)
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun QuicShareMainScreen(repo: QuicShareRepository) {
    val state by repo.state.collectAsState()
    val context = LocalContext.current
    var tab by remember { mutableIntStateOf(0) }
    var targetDeviceForPicker by remember { mutableStateOf<String?>(null) }
    val snackbarHostState = remember { SnackbarHostState() }

    val filePicker = rememberLauncherForActivityResult(
        ActivityResultContracts.OpenMultipleDocuments(),
    ) { uris ->
        val deviceId = targetDeviceForPicker
        if (deviceId != null && uris.isNotEmpty()) {
            TransferForegroundService.sendUris(context, deviceId, uris)
            tab = 2
        }
    }

    LaunchedEffect(state.message, state.error) {
        val text = state.error ?: state.message
        if (text != null) {
            snackbarHostState.showSnackbar(text)
            repo.clearBanner()
        }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("QuicShare") },
                actions = {
                    TextButton(
                        onClick = {
                            if (state.isListening) {
                                TransferForegroundService.stopReceiveMode(context)
                            } else {
                                TransferForegroundService.startReceiveMode(context)
                            }
                        },
                    ) {
                        Text(if (state.isListening) "Stop Receive" else "Receive Mode")
                    }
                },
            )
        },
        snackbarHost = { SnackbarHost(snackbarHostState) },
        bottomBar = {
            NavigationBar {
                NavigationBarItem(
                    selected = tab == 0,
                    onClick = { tab = 0 },
                    icon = { Icon(Icons.Filled.Devices, contentDescription = null) },
                    label = { Text("Devices") },
                )
                NavigationBarItem(
                    selected = tab == 1,
                    onClick = { tab = 1 },
                    icon = { Icon(Icons.Filled.Link, contentDescription = null) },
                    label = { Text("Pair") },
                )
                NavigationBarItem(
                    selected = tab == 2,
                    onClick = { tab = 2 },
                    icon = { Icon(Icons.Filled.SwapHoriz, contentDescription = null) },
                    label = { Text("Transfers") },
                )
                NavigationBarItem(
                    selected = tab == 3,
                    onClick = { tab = 3 },
                    icon = { Icon(Icons.Filled.Settings, contentDescription = null) },
                    label = { Text("Settings") },
                )
            }
        },
    ) { padding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding)
                .padding(horizontal = 16.dp),
        ) {
            when (tab) {
                0 -> DevicesTab(
                    state = state,
                    onSendFiles = { devId ->
                        targetDeviceForPicker = devId
                        filePicker.launch(arrayOf("*/*"))
                    },
                    onSendClipboard = { repo.sendCurrentClipboardText() },
                    onToggleAutoAccept = { id, en -> repo.setDeviceAutoAccept(id, en) },
                    onToggleClipboard = { id, en -> repo.setDeviceClipboardSync(id, en) },
                    onRemove = { id -> repo.removeDevice(id) },
                )
                1 -> PairTab(
                    state = state,
                    onStartOffer = { repo.startPairingOffer() },
                    onCancelOffer = { repo.cancelPairingOffer() },
                    onJoin = { addr, code -> repo.joinPairingOffer(addr, code) { tab = 0 } },
                )
                2 -> TransfersTab(
                    state = state,
                    onRespond = { tid, accept -> repo.respondToOffer(tid, accept) },
                )
                3 -> SettingsTab(
                    state = state,
                    onSaveName = { repo.updateDeviceName(it) },
                    onSaveRelay = { repo.updateRelayUrl(it) },
                    onToggleGlobalClip = { repo.setGlobalClipboardPaused(it) },
                    onToggleUnifiedPush = { repo.setUnifiedPushEnabled(it) },
                    onCopyDeviceId = {
                        context.getSystemService(ClipboardManager::class.java)
                            ?.setPrimaryClip(ClipData.newPlainText("Device ID", state.localDeviceId))
                    },
                )
            }
        }
    }
}

@Composable
private fun DevicesTab(
    state: UiState,
    onSendFiles: (String) -> Unit,
    onSendClipboard: () -> Unit,
    onToggleAutoAccept: (String, Boolean) -> Unit,
    onToggleClipboard: (String, Boolean) -> Unit,
    onRemove: (String) -> Unit,
) {
    LazyColumn(
        verticalArrangement = Arrangement.spacedBy(12.dp),
        modifier = Modifier.fillMaxSize(),
    ) {
        item {
            Spacer(Modifier.height(4.dp))
            Card(modifier = Modifier.fillMaxWidth()) {
                Row(
                    modifier = Modifier.fillMaxWidth().padding(14.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = if (state.isListening) "Receive Mode Active" else "Battery Saver (Idle)",
                            style = MaterialTheme.typography.titleSmall,
                        )
                        Text(
                            text = if (state.isListening) {
                                "Listening on UDP port ${state.listenPort ?: 0}"
                            } else {
                                "No background listener running (~0% idle battery)"
                            },
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    OutlinedButton(onClick = onSendClipboard) {
                        Text("Send Clipboard")
                    }
                }
            }
        }

        if (state.devices.isEmpty()) {
            item {
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(modifier = Modifier.padding(20.dp)) {
                        Text("No paired devices yet", style = MaterialTheme.typography.titleMedium)
                        Spacer(Modifier.height(4.dp))
                        Text(
                            "Go to the Pair tab to link your desktop or another device.",
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            }
        } else {
            items(state.devices, key = { it.deviceId }) { dev ->
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(14.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Column {
                                Text(dev.deviceName, style = MaterialTheme.typography.titleMedium)
                                Text(
                                    "${dev.shortId} · ${if (dev.connected) "Connected" else if (dev.discovered) "On LAN" else "Offline"}",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    fontFamily = FontFamily.Monospace,
                                )
                            }
                            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                Button(onClick = { onSendFiles(dev.deviceId) }) { Text("Send") }
                                TextButton(onClick = { onRemove(dev.deviceId) }) { Text("Remove") }
                            }
                        }
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text("Clipboard sync")
                            Switch(
                                checked = dev.clipboardSync,
                                onCheckedChange = { onToggleClipboard(dev.deviceId, it) },
                            )
                        }
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text("Auto-accept files")
                            Switch(
                                checked = dev.autoAccept,
                                onCheckedChange = { onToggleAutoAccept(dev.deviceId, it) },
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun PairTab(
    state: UiState,
    onStartOffer: () -> Unit,
    onCancelOffer: () -> Unit,
    onJoin: (String, String) -> Unit,
) {
    var addr by remember { mutableStateOf("") }
    var code by remember { mutableStateOf("") }

    LazyColumn(
        verticalArrangement = Arrangement.spacedBy(12.dp),
        modifier = Modifier.fillMaxSize(),
    ) {
        item {
            Spacer(Modifier.height(4.dp))
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text("Show pairing code", style = MaterialTheme.typography.titleMedium)
                    val active = state.activePairing
                    if (active != null) {
                        Text(
                            active.code,
                            style = MaterialTheme.typography.headlineLarge,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold,
                            color = MaterialTheme.colorScheme.primary,
                        )
                        Text(
                            active.addresses.firstOrNull() ?: "127.0.0.1:${active.port}",
                            fontFamily = FontFamily.Monospace,
                        )
                        OutlinedButton(onClick = onCancelOffer) { Text("Cancel") }
                    } else {
                        Button(onClick = onStartOffer) { Text("Generate Code") }
                    }
                }
            }
        }

        item {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text("Enter pairing code", style = MaterialTheme.typography.titleMedium)
                    OutlinedTextField(
                        value = addr,
                        onValueChange = { addr = it },
                        label = { Text("Peer address (ip:port)") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    OutlinedTextField(
                        value = code,
                        onValueChange = { code = it },
                        label = { Text("6-digit code") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Button(
                        onClick = { onJoin(addr, code) },
                        enabled = addr.isNotBlank() && code.isNotBlank(),
                    ) {
                        Text("Pair Device")
                    }
                }
            }
        }
    }
}

@Composable
private fun TransfersTab(
    state: UiState,
    onRespond: (String, Boolean) -> Unit,
) {
    LazyColumn(
        verticalArrangement = Arrangement.spacedBy(12.dp),
        modifier = Modifier.fillMaxSize(),
    ) {
        items(state.pendingOffers, key = { "offer-${it.transferId}" }) { offer ->
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text("Incoming from ${offer.peerName}", style = MaterialTheme.typography.titleMedium)
                    Text("${offer.files.size} file(s) · ${UriFormatters.formatBytes(offer.totalBytes.toLong())}")
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(onClick = { onRespond(offer.transferId, true) }) { Text("Accept") }
                        OutlinedButton(onClick = { onRespond(offer.transferId, false) }) { Text("Reject") }
                    }
                }
            }
        }

        if (state.pendingOffers.isEmpty() && state.transfers.isEmpty()) {
            item {
                Spacer(Modifier.height(4.dp))
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(modifier = Modifier.padding(20.dp)) {
                        Text("No transfers yet", style = MaterialTheme.typography.titleMedium)
                        Text(
                            "Share any file from another app to QuicShare or tap Send on a paired device.",
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            }
        }

        items(state.transfers, key = { it.transferId }) { tx ->
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    val label = if (tx.direction == "send") "To ${tx.peerName}" else "From ${tx.peerName}"
                    Text("$label · ${tx.status}", style = MaterialTheme.typography.titleSmall)
                    val total = tx.totalBytes.toFloat().coerceAtLeast(1f)
                    LinearProgressIndicator(
                        progress = { (tx.bytesTransferred.toFloat() / total).coerceIn(0f, 1f) },
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Text(
                        "${UriFormatters.formatBytes(tx.bytesTransferred.toLong())} / ${UriFormatters.formatBytes(tx.totalBytes.toLong())}" +
                            (tx.error?.let { " — $it" } ?: ""),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
    }
}

@Composable
private fun SettingsTab(
    state: UiState,
    onSaveName: (String) -> Unit,
    onSaveRelay: (String) -> Unit,
    onToggleGlobalClip: (Boolean) -> Unit,
    onToggleUnifiedPush: (Boolean) -> Unit,
    onCopyDeviceId: () -> Unit,
) {
    var name by remember(state.deviceName) { mutableStateOf(state.deviceName) }
    var relay by remember(state.relayUrl) { mutableStateOf(state.relayUrl) }

    LazyColumn(
        verticalArrangement = Arrangement.spacedBy(12.dp),
        modifier = Modifier.fillMaxSize(),
    ) {
        item {
            Spacer(Modifier.height(4.dp))
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text("Device", style = MaterialTheme.typography.titleMedium)
                    OutlinedTextField(
                        value = name,
                        onValueChange = { name = it },
                        label = { Text("Device name") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Button(onClick = { onSaveName(name) }) { Text("Save Name") }
                    OutlinedTextField(
                        value = relay,
                        onValueChange = { relay = it },
                        label = { Text("Self-hosted relay URL (optional)") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    OutlinedButton(onClick = { onSaveRelay(relay) }) { Text("Save Relay URL") }
                }
            }
        }

        item {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text("Wake-up (Optional UnifiedPush)", style = MaterialTheme.typography.titleMedium)
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("Enable UnifiedPush wake-up")
                        Switch(
                            checked = state.unifiedPushEnabled,
                            onCheckedChange = onToggleUnifiedPush,
                        )
                    }
                    Text(
                        state.unifiedPushStatus,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Text(
                        "Requires a distributor app (e.g. ntfy or Sunup). Without one, QuicShare works cleanly in zero-push mode.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }

        item {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text("Clipboard", style = MaterialTheme.typography.titleMedium)
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("Pause clipboard sync globally")
                        Switch(
                            checked = state.globalClipboardPaused,
                            onCheckedChange = onToggleGlobalClip,
                        )
                    }
                    Text(
                        "Note: Android restricts background clipboard reads. Use the Share Sheet or the Send Clipboard button to send from Android; incoming clipboard text writes automatically while Receive Mode is active.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }

        item {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text("About", style = MaterialTheme.typography.titleMedium)
                    Text(
                        "ID: ${state.localShortId} (core ${state.coreVer})",
                        fontFamily = FontFamily.Monospace,
                        style = MaterialTheme.typography.bodySmall,
                    )
                    TextButton(onClick = onCopyDeviceId) { Text("Copy full Device ID") }
                }
            }
        }
    }
}

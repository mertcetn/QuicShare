package io.github.mertcetn.quicshare

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Environment
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import org.unifiedpush.android.connector.UnifiedPush
import uniffi.quicshare_ffi.FfiClipboardItem
import uniffi.quicshare_ffi.FfiDeviceInfo
import uniffi.quicshare_ffi.FfiIncomingOffer
import uniffi.quicshare_ffi.FfiPairingOffer
import uniffi.quicshare_ffi.FfiSendItem
import uniffi.quicshare_ffi.FfiTransferProgress
import uniffi.quicshare_ffi.QuicShareEventListener
import uniffi.quicshare_ffi.QuicShareNode
import uniffi.quicshare_ffi.coreVersion
import java.io.File

data class UiState(
    val deviceName: String = "",
    val localDeviceId: String = "",
    val localShortId: String = "",
    val coreVer: String = "",
    val isListening: Boolean = false,
    val listenPort: Int? = null,
    val globalClipboardPaused: Boolean = false,
    val relayUrl: String = "",
    val unifiedPushEnabled: Boolean = false,
    val unifiedPushEndpoint: String? = null,
    val unifiedPushStatus: String = "Off (zero-push mode)",
    val devices: List<FfiDeviceInfo> = emptyList(),
    val pendingOffers: List<FfiIncomingOffer> = emptyList(),
    val transfers: List<FfiTransferProgress> = emptyList(),
    val activePairing: FfiPairingOffer? = null,
    val message: String? = null,
    val error: String? = null,
)

class QuicShareRepository(private val context: Context) {

    private val prefs = context.getSharedPreferences("quicshare_prefs", Context.MODE_PRIVATE)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var multicastLock: WifiManager.MulticastLock? = null

    private val dataDir = File(context.filesDir, "quicshare").apply { mkdirs() }
    private val downloadDir = File(
        context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: context.filesDir,
        "QuicShare",
    ).apply { mkdirs() }

    private val node: QuicShareNode = QuicShareNode(
        dataDir = dataDir.absolutePath,
        downloadDir = downloadDir.absolutePath,
        deviceName = prefs.getString(KEY_DEVICE_NAME, null)
            ?.takeIf { it.isNotBlank() }
            ?: Build.MODEL.ifBlank { "Android Device" },
        relayUrl = prefs.getString(KEY_RELAY_URL, null)?.takeIf { it.isNotBlank() },
    )

    private val _state = MutableStateFlow(
        UiState(
            deviceName = prefs.getString(KEY_DEVICE_NAME, null)
                ?.takeIf { it.isNotBlank() }
                ?: Build.MODEL.ifBlank { "Android Device" },
            localDeviceId = node.localDeviceId(),
            localShortId = node.localShortId(),
            coreVer = coreVersion(),
            globalClipboardPaused = node.isGlobalClipboardPaused(),
            relayUrl = prefs.getString(KEY_RELAY_URL, "") ?: "",
            unifiedPushEnabled = prefs.getBoolean(KEY_UP_ENABLED, false),
            unifiedPushEndpoint = prefs.getString(KEY_UP_ENDPOINT, null),
            unifiedPushStatus = prefs.getString(KEY_UP_STATUS, "Off (zero-push mode)")
                ?: "Off (zero-push mode)",
        ),
    )
    val state: StateFlow<UiState> = _state.asStateFlow()

    init {
        node.setListener(
            object : QuicShareEventListener {
                override fun onDevicesChanged() {
                    refreshDevices()
                }

                override fun onIncomingOffer(offer: FfiIncomingOffer) {
                    _state.update { st ->
                        st.copy(
                            pendingOffers = (st.pendingOffers.filterNot { it.transferId == offer.transferId } + offer),
                        )
                    }
                    TransferForegroundService.notifyIncomingOffer(context, offer)
                }

                override fun onTransferProgress(progress: FfiTransferProgress) {
                    _state.update { st ->
                        val updated = st.transfers.toMutableList()
                        val idx = updated.indexOfFirst { it.transferId == progress.transferId }
                        if (idx >= 0) {
                            updated[idx] = progress
                        } else {
                            updated.add(0, progress)
                        }
                        if (updated.size > 50) updated.subList(50, updated.size).clear()
                        st.copy(transfers = updated)
                    }
                    TransferForegroundService.updateProgress(context, progress)
                }

                override fun onClipboardReceived(item: FfiClipboardItem) {
                    val text = item.text ?: return
                    val cm = context.getSystemService(ClipboardManager::class.java) ?: return
                    cm.setPrimaryClip(ClipData.newPlainText("QuicShare", text))
                    _state.update { it.copy(message = "Clipboard updated from paired device.") }
                }
            },
        )
        refreshDevices()
    }

    fun refreshDevices() {
        runCatching { node.listDevices() }
            .onSuccess { list ->
                _state.update {
                    it.copy(
                        devices = list,
                        isListening = node.isListening(),
                        listenPort = node.listenPort()?.toInt(),
                    )
                }
            }
            .onFailure { err ->
                Log.w(TAG, "Failed to list devices: ${err.message}")
            }
    }

    fun startListening() {
        scope.launch {
            runCatching {
                acquireMulticastLock()
                node.startListening().toInt()
            }.onSuccess { port ->
                _state.update {
                    it.copy(isListening = true, listenPort = port, error = null)
                }
                refreshDevices()
            }.onFailure { err ->
                releaseMulticastLock()
                _state.update { it.copy(error = err.message ?: "Failed to start listening") }
            }
        }
    }

    fun stopListening() {
        scope.launch {
            node.stopListening()
            releaseMulticastLock()
            _state.update {
                it.copy(isListening = false, listenPort = null, pendingOffers = emptyList())
            }
            refreshDevices()
        }
    }

    fun startPairingOffer() {
        scope.launch {
            runCatching { node.startPairingOffer() }
                .onSuccess { offer ->
                    _state.update { it.copy(activePairing = offer, error = null) }
                    val waitResult = runCatching { node.waitForPairingOffer() }
                    _state.update { st -> st.copy(activePairing = null) }
                    waitResult
                        .onSuccess { peer ->
                            _state.update { it.copy(message = "Paired with ${peer.deviceName}.") }
                            refreshDevices()
                        }
                        .onFailure { err ->
                            val msg = err.message ?: "Pairing cancelled"
                            if (!msg.contains("cancelled", ignoreCase = true)) {
                                _state.update { it.copy(error = msg) }
                            }
                        }
                }
                .onFailure { err ->
                    _state.update { it.copy(error = err.message ?: "Failed to create pairing offer") }
                }
        }
    }

    fun cancelPairingOffer() {
        node.cancelPairingOffer()
        _state.update { it.copy(activePairing = null) }
    }

    fun joinPairingOffer(addr: String, code: String, onSuccess: () -> Unit = {}) {
        scope.launch {
            runCatching { node.joinPairingOffer(addr.trim(), code.trim()) }
                .onSuccess { peer ->
                    _state.update {
                        it.copy(message = "Paired with ${peer.deviceName}.", error = null)
                    }
                    refreshDevices()
                    onSuccess()
                }
                .onFailure { err ->
                    _state.update { it.copy(error = err.message ?: "Pairing failed") }
                }
        }
    }

    fun respondToOffer(transferId: String, accept: Boolean) {
        scope.launch {
            runCatching { node.respondToOffer(transferId, accept) }
            _state.update { st ->
                st.copy(pendingOffers = st.pendingOffers.filterNot { it.transferId == transferId })
            }
        }
    }

    fun setDeviceAutoAccept(deviceId: String, enabled: Boolean) {
        scope.launch {
            runCatching { node.setDeviceAutoAccept(deviceId, enabled) }
                .onFailure { err -> _state.update { it.copy(error = err.message) } }
            refreshDevices()
        }
    }

    fun setDeviceClipboardSync(deviceId: String, enabled: Boolean) {
        scope.launch {
            runCatching { node.setDeviceClipboardSync(deviceId, enabled) }
                .onFailure { err -> _state.update { it.copy(error = err.message) } }
            refreshDevices()
        }
    }

    fun removeDevice(deviceId: String) {
        scope.launch {
            runCatching { node.removeDevice(deviceId) }
                .onFailure { err -> _state.update { it.copy(error = err.message) } }
            refreshDevices()
        }
    }

    fun setGlobalClipboardPaused(paused: Boolean) {
        runCatching { node.setGlobalClipboardPaused(paused) }
            .onSuccess { _state.update { it.copy(globalClipboardPaused = paused) } }
            .onFailure { err -> _state.update { it.copy(error = err.message) } }
    }

    fun sendCurrentClipboardText() {
        val cm = context.getSystemService(ClipboardManager::class.java)
        val text = cm?.primaryClip?.getItemAt(0)?.coerceToText(context)?.toString()
        if (text.isNullOrEmpty()) {
            _state.update { it.copy(error = "Clipboard is empty.") }
            return
        }
        sendTextToClipboardPeers(text)
    }

    fun sendTextToClipboardPeers(text: String) {
        scope.launch {
            runCatching { node.sendClipboardText(text) }
                .onSuccess { count ->
                    _state.update {
                        it.copy(
                            message = if (count > 0u) {
                                "Sent clipboard text to $count device(s)."
                            } else {
                                "No connected clipboard-enabled devices."
                            },
                            error = null,
                        )
                    }
                }
                .onFailure { err ->
                    _state.update { it.copy(error = err.message ?: "Clipboard send failed") }
                }
        }
    }

    /**
     * Streams one or more Android `content://` URIs directly to Rust via UniFFI callback without
     * copying whole files into memory.
     */
    fun sendUrisSync(deviceId: String, uris: List<Uri>): Result<String> {
        val sources = mutableListOf<ContentUriStreamSource>()
        return try {
            val sendItems = uris.mapNotNull { uri ->
                val meta = ContentUriStreamSource.resolveMeta(context.contentResolver, uri)
                    ?: return@mapNotNull null
                val src = ContentUriStreamSource(context.contentResolver, uri)
                sources.add(src)
                FfiSendItem(
                    name = meta.displayName,
                    size = meta.sizeBytes.toULong(),
                    source = src,
                )
            }
            if (sendItems.isEmpty()) {
                return Result.failure(IllegalArgumentException("No readable files selected."))
            }
            val tid = node.sendContentStreams(deviceId, sendItems, null)
            _state.update { it.copy(message = "Sent ${sendItems.size} file(s).", error = null) }
            Result.success(tid)
        } catch (err: Exception) {
            _state.update { it.copy(error = err.message ?: "Transfer failed") }
            Result.failure(err)
        } finally {
            sources.forEach { it.close() }
        }
    }

    fun updateDeviceName(name: String) {
        runCatching { node.updateDeviceName(name.trim()) }
            .onSuccess {
                prefs.edit().putString(KEY_DEVICE_NAME, name.trim()).apply()
                _state.update { it.copy(deviceName = name.trim(), message = "Device name saved.") }
            }
            .onFailure { err -> _state.update { it.copy(error = err.message) } }
    }

    fun updateRelayUrl(url: String) {
        prefs.edit().putString(KEY_RELAY_URL, url.trim()).apply()
        _state.update {
            it.copy(
                relayUrl = url.trim(),
                message = "Relay URL saved. Restart Receive Mode to apply.",
            )
        }
    }

    fun setUnifiedPushEnabled(enabled: Boolean) {
        prefs.edit().putBoolean(KEY_UP_ENABLED, enabled).apply()
        if (!enabled) {
            runCatching { UnifiedPush.unregister(context) }
            updateUnifiedPushState(null, "Off (zero-push mode)")
            _state.update { it.copy(unifiedPushEnabled = false) }
            return
        }
        _state.update {
            it.copy(unifiedPushEnabled = true, unifiedPushStatus = "Looking for distributor…")
        }
        UnifiedPush.tryUseCurrentOrDefaultDistributor(context) { success ->
            if (success) {
                UnifiedPush.register(context, messageForDistributor = "QuicShare")
            } else {
                prefs.edit().putBoolean(KEY_UP_ENABLED, false).apply()
                updateUnifiedPushState(
                    null,
                    "No UnifiedPush distributor installed (using zero-push mode)",
                )
                _state.update { it.copy(unifiedPushEnabled = false) }
            }
        }
    }

    fun updateUnifiedPushState(endpoint: String?, status: String) {
        prefs.edit()
            .putString(KEY_UP_ENDPOINT, endpoint)
            .putString(KEY_UP_STATUS, status)
            .apply()
        _state.update { it.copy(unifiedPushEndpoint = endpoint, unifiedPushStatus = status) }
    }

    fun clearBanner() {
        _state.update { it.copy(message = null, error = null) }
    }

    private fun acquireMulticastLock() {
        if (multicastLock?.isHeld == true) return
        val wm = context.applicationContext.getSystemService(WifiManager::class.java) ?: return
        multicastLock = wm.createMulticastLock("quicshare_mdns").apply {
            setReferenceCounted(false)
            runCatching { acquire() }
        }
    }

    private fun releaseMulticastLock() {
        runCatching {
            if (multicastLock?.isHeld == true) multicastLock?.release()
        }
        multicastLock = null
    }

    companion object {
        private const val TAG = "QuicShareRepo"
        private const val KEY_DEVICE_NAME = "device_name"
        private const val KEY_RELAY_URL = "relay_url"
        private const val KEY_UP_ENABLED = "unifiedpush_enabled"
        private const val KEY_UP_ENDPOINT = "unifiedpush_endpoint"
        private const val KEY_UP_STATUS = "unifiedpush_status"
    }
}

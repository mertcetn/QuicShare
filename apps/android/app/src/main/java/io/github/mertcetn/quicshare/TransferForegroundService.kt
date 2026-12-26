package io.github.mertcetn.quicshare

import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.Uri
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import uniffi.quicshare_ffi.FfiIncomingOffer
import uniffi.quicshare_ffi.FfiTransferProgress

/**
 * Foreground service started ONLY during active file transfers or explicit user-toggled
 * Receive Mode. Stops automatically when idle so overnight battery drain stays negligible.
 */
class TransferForegroundService : Service() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val repo: QuicShareRepository get() = (application as QuicShareApp).repository

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_START_RECEIVE -> {
                startFg("Listening for incoming LAN transfers…")
                repo.startListening()
            }
            ACTION_STOP_RECEIVE -> {
                repo.stopListening()
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
            ACTION_SEND_URIS -> {
                val deviceId = intent.getStringExtra(EXTRA_DEVICE_ID)
                @Suppress("DEPRECATION")
                val uris: List<Uri> = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableArrayListExtra(EXTRA_URIS, Uri::class.java)
                } else {
                    intent.getParcelableArrayListExtra(EXTRA_URIS)
                } ?: emptyList()

                if (deviceId.isNullOrBlank() || uris.isEmpty()) {
                    stopSelf()
                    return START_NOT_STICKY
                }
                startFg("Sending ${uris.size} file(s)…")
                scope.launch {
                    repo.sendUrisSync(deviceId, uris)
                    if (!repo.state.value.isListening) {
                        stopForeground(STOP_FOREGROUND_REMOVE)
                        stopSelf()
                    }
                }
            }
            ACTION_RESPOND_OFFER -> {
                val tid = intent.getStringExtra(EXTRA_TRANSFER_ID)
                val accept = intent.getBooleanExtra(EXTRA_ACCEPT, false)
                if (!tid.isNullOrBlank()) {
                    repo.respondToOffer(tid, accept)
                    val nm = getSystemService(NotificationManager::class.java)
                    nm?.cancel(tid.hashCode())
                }
            }
            else -> stopSelf()
        }
        return START_NOT_STICKY
    }

    private fun startFg(text: String) {
        val notification = buildStatusNotification(this, text)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(
                NOTIFICATION_ID_STATUS,
                notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
            )
        } else {
            startForeground(NOTIFICATION_ID_STATUS, notification)
        }
    }

    companion object {
        const val ACTION_START_RECEIVE = "io.github.mertcetn.quicshare.START_RECEIVE"
        const val ACTION_STOP_RECEIVE = "io.github.mertcetn.quicshare.STOP_RECEIVE"
        const val ACTION_SEND_URIS = "io.github.mertcetn.quicshare.SEND_URIS"
        const val ACTION_RESPOND_OFFER = "io.github.mertcetn.quicshare.RESPOND_OFFER"
        const val EXTRA_DEVICE_ID = "device_id"
        const val EXTRA_URIS = "uris"
        const val EXTRA_TRANSFER_ID = "transfer_id"
        const val EXTRA_ACCEPT = "accept"
        private const val NOTIFICATION_ID_STATUS = 1001

        fun startReceiveMode(context: Context) {
            val intent = Intent(context, TransferForegroundService::class.java).apply {
                action = ACTION_START_RECEIVE
            }
            startCompat(context, intent)
        }

        fun stopReceiveMode(context: Context) {
            val intent = Intent(context, TransferForegroundService::class.java).apply {
                action = ACTION_STOP_RECEIVE
            }
            context.startService(intent)
        }

        fun sendUris(context: Context, deviceId: String, uris: List<Uri>) {
            val intent = Intent(context, TransferForegroundService::class.java).apply {
                action = ACTION_SEND_URIS
                putExtra(EXTRA_DEVICE_ID, deviceId)
                putParcelableArrayListExtra(EXTRA_URIS, ArrayList(uris))
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                if (uris.isNotEmpty()) {
                    val clip = ClipData.newUri(context.contentResolver, "QuicShare", uris.first())
                    uris.drop(1).forEach { clip.addItem(ClipData.Item(it)) }
                    clipData = clip
                }
            }
            startCompat(context, intent)
        }

        fun notifyIncomingOffer(context: Context, offer: FfiIncomingOffer) {
            val acceptIntent = Intent(context, TransferForegroundService::class.java).apply {
                action = ACTION_RESPOND_OFFER
                putExtra(EXTRA_TRANSFER_ID, offer.transferId)
                putExtra(EXTRA_ACCEPT, true)
            }
            val rejectIntent = Intent(context, TransferForegroundService::class.java).apply {
                action = ACTION_RESPOND_OFFER
                putExtra(EXTRA_TRANSFER_ID, offer.transferId)
                putExtra(EXTRA_ACCEPT, false)
            }
            val acceptPi = PendingIntent.getService(
                context,
                offer.transferId.hashCode() + 1,
                acceptIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            val rejectPi = PendingIntent.getService(
                context,
                offer.transferId.hashCode() + 2,
                rejectIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            val openPi = PendingIntent.getActivity(
                context,
                0,
                Intent(context, MainActivity::class.java),
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            val notif = NotificationCompat.Builder(context, QuicShareApp.CHANNEL_OFFERS)
                .setSmallIcon(R.drawable.ic_tile_receive)
                .setContentTitle("Incoming from ${offer.peerName}")
                .setContentText("${offer.files.size} file(s) · ${UriFormatters.formatBytes(offer.totalBytes.toLong())}")
                .setContentIntent(openPi)
                .addAction(0, "Accept", acceptPi)
                .addAction(0, "Reject", rejectPi)
                .setAutoCancel(true)
                .build()
            context.getSystemService(NotificationManager::class.java)
                ?.notify(offer.transferId.hashCode(), notif)
        }

        fun updateProgress(context: Context, progress: FfiTransferProgress) {
            val nm = context.getSystemService(NotificationManager::class.java) ?: return
            val label = if (progress.direction == "send") "Sending to" else "Receiving from"
            val text = "${progress.status}: ${UriFormatters.formatBytes(progress.bytesTransferred.toLong())} / ${UriFormatters.formatBytes(progress.totalBytes.toLong())}"
            nm.notify(
                NOTIFICATION_ID_STATUS,
                buildStatusNotification(context, "$label ${progress.peerName} · $text"),
            )
        }

        private fun buildStatusNotification(context: Context, text: String): Notification {
            val openPi = PendingIntent.getActivity(
                context,
                0,
                Intent(context, MainActivity::class.java),
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            val stopPi = PendingIntent.getService(
                context,
                99,
                Intent(context, TransferForegroundService::class.java).apply {
                    action = ACTION_STOP_RECEIVE
                },
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            return NotificationCompat.Builder(context, QuicShareApp.CHANNEL_TRANSFERS)
                .setSmallIcon(R.drawable.ic_tile_receive)
                .setContentTitle("QuicShare")
                .setContentText(text)
                .setContentIntent(openPi)
                .addAction(0, "Stop", stopPi)
                .setOngoing(true)
                .build()
        }

        private fun startCompat(context: Context, intent: Intent) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }
    }
}

package io.github.mertcetn.quicshare

import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import androidx.core.app.NotificationCompat
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage

/**
 * Optional UnifiedPush 3.x PushService receiver.
 *
 * Receives lightweight wake-up pings only (never file data or secrets). Tapping the notification
 * opens QuicShare so the user can accept the incoming transfer without running a persistent listener.
 */
class QuicSharePushService : PushService() {

    private val repo: QuicShareRepository get() = (application as QuicShareApp).repository

    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        repo.updateUnifiedPushState(
            endpoint = endpoint.url,
            status = "Active (UnifiedPush connected)",
        )
    }

    override fun onMessage(message: PushMessage, instance: String) {
        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val openPi = PendingIntent.getActivity(
            this,
            2001,
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val notif = NotificationCompat.Builder(this, QuicShareApp.CHANNEL_OFFERS)
            .setSmallIcon(R.drawable.ic_tile_receive)
            .setContentTitle("Incoming QuicShare transfer")
            .setContentText("Tap to open Receive Mode and accept the transfer.")
            .setContentIntent(openPi)
            .setAutoCancel(true)
            .build()
        getSystemService(NotificationManager::class.java)?.notify(2001, notif)
    }

    override fun onUnregistered(instance: String) {
        repo.updateUnifiedPushState(null, "Off (zero-push mode)")
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) {
        repo.updateUnifiedPushState(null, "Failed: ${reason.name}")
    }
}

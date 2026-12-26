package io.github.mertcetn.quicshare

import android.app.Application
import android.app.NotificationChannel
import android.app.NotificationManager
import android.os.Build

class QuicShareApp : Application() {

    lateinit var repository: QuicShareRepository
        private set

    override fun onCreate() {
        super.onCreate()
        createNotificationChannels()
        repository = QuicShareRepository(this)
    }

    private fun createNotificationChannels() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val nm = getSystemService(NotificationManager::class.java) ?: return
            nm.createNotificationChannel(
                NotificationChannel(
                    CHANNEL_TRANSFERS,
                    "Transfers & Receive Mode",
                    NotificationManager.IMPORTANCE_LOW,
                ).apply {
                    description = "Active file transfer progress and on-demand LAN receive mode"
                },
            )
            nm.createNotificationChannel(
                NotificationChannel(
                    CHANNEL_OFFERS,
                    "Incoming Transfer Offers",
                    NotificationManager.IMPORTANCE_HIGH,
                ).apply {
                    description = "Alerts when a paired device sends a file or wake-up ping"
                },
            )
        }
    }

    companion object {
        const val CHANNEL_TRANSFERS = "quicshare_transfers"
        const val CHANNEL_OFFERS = "quicshare_offers"
    }
}

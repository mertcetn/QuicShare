package io.github.mertcetn.quicshare

import android.service.quicksettings.Tile
import android.service.quicksettings.TileService

/**
 * Quick Settings tile letting the user toggle on-demand LAN Receive Mode with one tap.
 */
class ReceiveTileService : TileService() {

    override fun onStartListening() {
        super.onStartListening()
        syncTile()
    }

    override fun onClick() {
        super.onClick()
        val repo = (application as QuicShareApp).repository
        if (repo.state.value.isListening) {
            TransferForegroundService.stopReceiveMode(this)
        } else {
            TransferForegroundService.startReceiveMode(this)
        }
        syncTile()
    }

    private fun syncTile() {
        val tile = qsTile ?: return
        val active = (application as QuicShareApp).repository.state.value.isListening
        tile.state = if (active) Tile.STATE_ACTIVE else Tile.STATE_INACTIVE
        tile.label = if (active) "QuicShare: On" else "QuicShare Receive"
        tile.updateTile()
    }
}

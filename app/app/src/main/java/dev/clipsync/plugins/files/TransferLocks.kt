package dev.clipsync.plugins.files

import android.content.Context
import android.net.wifi.WifiManager
import android.os.PowerManager

/**
 * Held while any transfer is active. Wi-Fi power-save mode (enabled as soon as the screen
 * goes off) caps throughput dramatically; a high-performance Wi-Fi lock plus a partial wake
 * lock keeps the radio and CPU at full speed until the transfer completes.
 */
internal class TransferLocks(context: Context) {
    private val app = context.applicationContext
    private var count = 0

    @Suppress("DEPRECATION") // HIGH_PERF still disables power save in the background; LOW_LATENCY covers foreground.
    private val highPerf = app.getSystemService(WifiManager::class.java)
        .createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "clipsync:transfer-hp").apply { setReferenceCounted(false) }
    private val lowLatency = app.getSystemService(WifiManager::class.java)
        .createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, "clipsync:transfer-ll").apply { setReferenceCounted(false) }
    private val wake = app.getSystemService(PowerManager::class.java)
        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "clipsync:transfer").apply { setReferenceCounted(false) }

    @Synchronized
    fun acquire() {
        if (count++ == 0) {
            runCatching { highPerf.acquire() }
            runCatching { lowLatency.acquire() }
        }
        // Renewed per transfer; the timeout is a safety net if something leaks.
        wake.acquire(MAX_HOLD_MS)
    }

    @Synchronized
    fun release() {
        if (count == 0) return
        if (--count == 0) {
            if (highPerf.isHeld) highPerf.release()
            if (lowLatency.isHeld) lowLatency.release()
            if (wake.isHeld) wake.release()
        }
    }

    private companion object {
        const val MAX_HOLD_MS = 60 * 60 * 1000L
    }
}

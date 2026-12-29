package io.lanremoteapp.android

import android.app.Application
import android.net.wifi.WifiManager
import android.os.Build

@Suppress("DEPRECATION") // HIGH_PERF is the pre-Android 10 fallback.
internal fun acquireStreamingWifiLock(app: Application): WifiManager.WifiLock? {
    val wifi = app.applicationContext.getSystemService(WifiManager::class.java) ?: return null
    val mode = if (Build.VERSION.SDK_INT >= 29) WifiManager.WIFI_MODE_FULL_LOW_LATENCY
        else WifiManager.WIFI_MODE_FULL_HIGH_PERF
    return wifi.createWifiLock(mode, "PaneFerry:low_latency").apply {
        setReferenceCounted(false)
        acquire()
    }
}

internal inline fun <L : Any> withStreamingWifiLock(acquire: () -> L?, release: (L) -> Unit, stream: () -> Unit) {
    val lock = try {
        acquire()
    } catch (_: RuntimeException) {
        // Wi-Fi service or permission unavailable. The session can still run.
        null
    }
    try {
        stream()
    } finally {
        try {
            if (lock != null) release(lock)
        } catch (_: RuntimeException) {
            // Losing the Wi-Fi service must not interrupt native session cleanup.
        }
    }
}

package dev.clipsync.plugins.fastlane

import android.Manifest
import android.annotation.SuppressLint
import android.content.pm.PackageManager
import androidx.core.content.ContextCompat
import android.content.Context
import android.net.wifi.SoftApConfiguration
import android.net.wifi.WifiManager
import android.net.wifi.p2p.WifiP2pConfig
import android.net.wifi.p2p.WifiP2pGroup
import android.net.wifi.p2p.WifiP2pManager
import android.os.Handler
import android.os.Looper
import android.util.Log
import androidx.annotation.RequiresApi
import kotlinx.coroutines.delay
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull
import java.security.SecureRandom
import kotlin.coroutines.resume

/** A private Wi-Fi network this phone hosts for the Mac to join. */
internal interface DirectNetwork : AutoCloseable {
    val ssid: String
    val passphrase: String
    /** "wpa2" | "wpa2-wpa3" | "wpa3" | "open" */
    val security: String
    /** "5GHz" | "2.4GHz" | "6GHz" | "unknown" */
    val band: String
    /** "wifi-direct" | "local-only-hotspot", for logs. */
    val kind: String
    override fun close()
}

/**
 * Opens the fastest private network the phone can host, in this order:
 *  1. a Wi-Fi Direct group on 5 GHz. Apps can choose the band here, and Macs join it like any
 *     WPA2 network ("legacy client"). This is the one that's actually faster than a 2.4 GHz router.
 *  2. a Wi-Fi Direct group on any band (still one hop instead of two through the router).
 *  3. a Local-Only Hotspot, where Android picks the band (often the router's 2.4 GHz channel).
 * Each failure's exact reason is kept, so the Mac's log shows why.
 */
@RequiresApi(33)
internal object DirectNetworks {
    private const val TAG = "FastLane"

    class Failure(val detail: String) : Exception(detail)

    suspend fun open(context: Context, onLost: () -> Unit): DirectNetwork {
        val errors = mutableListOf<String>()
        // Some phones reject "any 5 GHz" but accept a specific 5 GHz channel (149, then 36).
        for (spec in listOf(Spec.Band5, Spec.Freq(5745), Spec.Freq(5180), Spec.Auto)) {
            try {
                return openWifiDirect(context, spec)
            } catch (e: Failure) {
                Log.w(TAG, "wifi direct ($spec) failed: ${e.detail}")
                errors += "p2p $spec: ${e.detail}"
            }
        }
        try {
            return openLocalOnlyHotspot(context, onLost)
        } catch (e: Failure) {
            Log.w(TAG, "local-only hotspot failed: ${e.detail}")
            errors += "hotspot: ${e.detail}"
        }
        throw Failure(errors.joinToString("; "))
    }

    // ---------------- Wi-Fi Direct (group owner, legacy clients) ----------------

    @SuppressLint("MissingPermission") // NEARBY_WIFI_DEVICES is checked before fast transfer runs
    private sealed class Spec {
        data object Band5 : Spec() { override fun toString() = "5GHz" }
        data class Freq(val mhz: Int) : Spec() { override fun toString() = "${mhz}MHz" }
        data object Auto : Spec() { override fun toString() = "auto" }
    }

    private suspend fun openWifiDirect(context: Context, spec: Spec): DirectNetwork {
        if (!context.packageManager.hasSystemFeature("android.hardware.wifi.direct")) throw Failure("unsupported")
        if (ContextCompat.checkSelfPermission(context, Manifest.permission.NEARBY_WIFI_DEVICES) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            throw Failure("no permission")
        }
        val p2p = context.getSystemService(WifiP2pManager::class.java) ?: throw Failure("unsupported")
        val channel = p2p.initialize(context, Looper.getMainLooper(), null) ?: throw Failure("no channel")
        var ok = false
        try {
            // A group left over from an earlier session would make createGroup fail as BUSY.
            awaitAction { p2p.removeGroup(channel, it) }
            val config = WifiP2pConfig.Builder()
                .setNetworkName("DIRECT-" + random(ALNUM, 2) + "-ClipSync")
                .setPassphrase(random(ALNUM, 20))
                .apply {
                    when (spec) {
                        Spec.Band5 -> setGroupOperatingBand(WifiP2pConfig.GROUP_OWNER_BAND_5GHZ)
                        is Spec.Freq -> setGroupOperatingFrequency(spec.mhz)
                        Spec.Auto -> setGroupOperatingBand(WifiP2pConfig.GROUP_OWNER_BAND_AUTO)
                    }
                }
                .enablePersistentMode(false)
                .build()
            var err = awaitAction { p2p.createGroup(channel, config, it) }
            if (err == WifiP2pManager.BUSY) { // the previous session's group may still be shutting down
                delay(600)
                awaitAction { p2p.removeGroup(channel, it) }
                err = awaitAction { p2p.createGroup(channel, config, it) }
            }
            err?.let { throw Failure(p2pError(it)) }
            // createGroup returns before the group exists; wait until we're its owner.
            val group = withTimeoutOrNull(8_000) {
                var g: WifiP2pGroup? = null
                while (g?.isGroupOwner != true) {
                    g = suspendCancellableCoroutine { cont -> p2p.requestGroupInfo(channel) { cont.resume(it) } }
                    if (g?.isGroupOwner != true) delay(250)
                }
                g
            } ?: throw Failure("group didn't start")
            val freq = group.frequency
            Log.i(TAG, "wifi direct group up at $freq MHz")
            ok = true
            return object : DirectNetwork {
                override val ssid = group.networkName
                override val passphrase: String = group.passphrase ?: config.passphrase.orEmpty()
                override val security = "wpa2"
                override val band = bandOf(freq)
                override val kind = "wifi-direct"
                override fun close() {
                    p2p.removeGroup(channel, null)
                    channel.close()
                }
            }
        } catch (e: SecurityException) {
            throw Failure("no permission")
        } finally {
            if (!ok) {
                p2p.removeGroup(channel, null)
                channel.close()
            }
        }
    }

    private suspend fun awaitAction(start: (WifiP2pManager.ActionListener) -> Unit): Int? =
        suspendCancellableCoroutine { cont ->
            start(object : WifiP2pManager.ActionListener {
                override fun onSuccess() { if (cont.isActive) cont.resume(null) }
                override fun onFailure(reason: Int) { if (cont.isActive) cont.resume(reason) }
            })
        }

    private fun p2pError(code: Int) = when (code) {
        WifiP2pManager.P2P_UNSUPPORTED -> "unsupported"
        WifiP2pManager.BUSY -> "busy"
        WifiP2pManager.ERROR -> "error"
        else -> "code $code"
    }

    // ---------------- Local-only hotspot (fallback; band chosen by Android) ----------------

    @SuppressLint("MissingPermission")
    private suspend fun openLocalOnlyHotspot(context: Context, onLost: () -> Unit): DirectNetwork {
        val wifi = context.getSystemService(WifiManager::class.java)
        if (!wifi.isStaApConcurrencySupported) throw Failure("unsupported")
        val reservation = suspendCancellableCoroutine<Result<WifiManager.LocalOnlyHotspotReservation>> { cont ->
            try {
                wifi.startLocalOnlyHotspot(object : WifiManager.LocalOnlyHotspotCallback() {
                    override fun onStarted(reservation: WifiManager.LocalOnlyHotspotReservation) {
                        if (cont.isActive) cont.resume(Result.success(reservation)) else reservation.close()
                    }

                    override fun onStopped() = onLost()

                    override fun onFailed(reason: Int) {
                        if (cont.isActive) cont.resume(Result.failure(Failure(lohsError(reason))))
                    }
                }, Handler(Looper.getMainLooper()))
            } catch (e: Exception) {
                if (cont.isActive) cont.resume(Result.failure(Failure(e.javaClass.simpleName)))
            }
        }.getOrElse { throw it }
        val config = reservation.softApConfiguration
        return object : DirectNetwork {
            @Suppress("DEPRECATION") // the plain-String SSID is what the Mac's networksetup wants
            override val ssid: String = config.ssid ?: ""
            override val passphrase: String = config.passphrase ?: ""
            override val security = when (config.securityType) {
                SoftApConfiguration.SECURITY_TYPE_OPEN -> "open"
                SoftApConfiguration.SECURITY_TYPE_WPA2_PSK -> "wpa2"
                SoftApConfiguration.SECURITY_TYPE_WPA3_SAE_TRANSITION -> "wpa2-wpa3"
                else -> "wpa3"
            }
            override val band = "unknown" // not visible to apps
            override val kind = "local-only-hotspot"
            override fun close() = reservation.close()
        }
    }

    private fun lohsError(code: Int) = when (code) {
        WifiManager.LocalOnlyHotspotCallback.ERROR_NO_CHANNEL -> "no channel"
        WifiManager.LocalOnlyHotspotCallback.ERROR_GENERIC -> "generic"
        WifiManager.LocalOnlyHotspotCallback.ERROR_INCOMPATIBLE_MODE -> "incompatible mode (tethering on?)"
        WifiManager.LocalOnlyHotspotCallback.ERROR_TETHERING_DISALLOWED -> "tethering disallowed"
        else -> "code $code"
    }

    // ---------------- helpers ----------------

    private const val ALNUM = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789"
    private val rng = SecureRandom()
    private fun random(alphabet: String, n: Int) = buildString { repeat(n) { append(alphabet[rng.nextInt(alphabet.length)]) } }

    private fun bandOf(freqMhz: Int) = when (freqMhz) {
        in 2400..2500 -> "2.4GHz"
        in 4900..5900 -> "5GHz"
        in 5925..7125 -> "6GHz"
        else -> "unknown"
    }

    /** Wi-Fi Direct or a hotspot alongside Wi-Fi: does this phone have either? */
    fun hardwareSupported(context: Context): Boolean =
        context.packageManager.hasSystemFeature("android.hardware.wifi.direct") ||
            context.getSystemService(WifiManager::class.java).isStaApConcurrencySupported
}

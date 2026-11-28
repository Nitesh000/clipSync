package dev.clipsync.plugins.fastlane

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.net.wifi.SoftApConfiguration
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import androidx.core.content.ContextCompat
import androidx.core.app.NotificationCompat
import dev.clipsync.R
import dev.clipsync.app
import dev.clipsync.core.Notifications
import dev.clipsync.core.Crypto
import dev.clipsync.core.Frame
import dev.clipsync.core.LinkState
import dev.clipsync.core.Protocol
import dev.clipsync.core.SyncState
import dev.clipsync.plugin.Peer
import dev.clipsync.plugin.Plugin
import dev.clipsync.plugin.PluginHost
import dev.clipsync.plugins.files.FilesPlugin
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.SocketTimeoutException
import java.util.UUID
import kotlin.coroutines.resume

/**
 * `fastlane` v1: AirDrop-style direct link for big transfers.
 *
 * Through a router, a transfer is limited by the slower of the two Wi-Fi links (often a Mac
 * on 2.4 GHz). Android can't speak AWDL, and macOS has no Wi-Fi Direct, so instead the phone
 * opens a temporary Local-Only Hotspot (5/6 GHz on most current phones, random credentials) and the Mac joins
 * it for the duration of the transfer. Credentials only travel over the encrypted link; the
 * Mac announces itself on the hotspot with a sealed UDP "here", then the phone reconnects to
 * it there. Needs Android 13+ and a phone that can run a hotspot while on Wi-Fi.
 */
class FastLanePlugin : Plugin {
    override val id = ID
    override val version = 1
    override val title = "Fast transfer for big files"
    override val description =
        "For files over 100 MB, your phone creates a private Wi-Fi link (5 GHz when possible) and your Mac " +
            "connects straight to it instead of going through your router. Your Mac's internet pauses until " +
            "the transfer finishes."
    override val requiredPermissions: List<String>
        get() = if (Build.VERSION.SDK_INT >= 33) listOf(Manifest.permission.NEARBY_WIFI_DEVICES) else emptyList()

    private var host: PluginHost? = null
    private var scope: CoroutineScope? = null
    private val mutex = Mutex()
    private val notificationId = Notifications.newId()
    @Volatile private var session: Session? = null

    private class Session(
        val peerId: String,
        val id: String,
        val network: DirectNetwork,
        val udp: DatagramSocket,
    ) {
        /** The Mac's answer to our offer. */
        val reply = CompletableDeferred<Answer>()
        @Volatile var active = false
    }

    /** [rejectReason] is null when the Mac accepted. (Kept distinct from "no answer yet" on purpose.) */
    private class Answer(val rejectReason: String?)

    override fun onAttach(host: PluginHost) {
        this.host = host
        scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    }

    override fun onDetach() {
        session?.let { teardown(it) }
        scope?.cancel()
        scope = null
        host = null
    }

    override fun onMessage(peer: Peer, type: String, body: JSONObject) {
        val sid = body.optString("sessionId")
        when (type) {
            "accept" -> session?.takeIf { it.id == sid }?.reply?.complete(Answer(null))
            "reject" -> session?.takeIf { it.id == sid }?.reply?.complete(Answer(body.optString("reason").ifBlank { "declined" }))
            // If we still have files moving with this peer, keep the link; our own idle rule ends it.
            "end" -> scope?.launch { if (!filesBusy(peer.id)) finish(peer, notifyPeer = false) }
            "request" -> scope?.launch {
                val bytes = body.optLong("bytes", THRESHOLD)
                if (!ensure(peer, bytes, sid.ifBlank { null })) {
                    host?.send(peer, "reject", JSONObject().put("sessionId", sid).put("reason", lastFailure ?: "unavailable"))
                }
            }
        }
    }

    /** Last reason [ensure] fell back to the normal link; shown in logs and sent in rejects. */
    @Volatile var lastFailure: String? = null
        private set

    private fun filesBusy(peerId: String): Boolean =
        (host?.context?.app?.registry?.attached(FilesPlugin.ID) as? FilesPlugin)?.isBusy(peerId) == true

    /** True while transfers to [peerId] run over the direct link. */
    fun isActive(peerId: String) = session?.let { it.peerId == peerId && it.active } == true

    /**
     * Moves [peer] onto a direct link if it's worth it ([bytes] ≥ 100 MB) and possible.
     * Returns true if the link now runs over the hotspot; false means "use the normal link".
     */
    suspend fun ensure(peer: Peer, bytes: Long, sessionId: String? = null): Boolean = mutex.withLock {
        session?.let { if (it.peerId == peer.id && it.active) return true }
        val h = host ?: return false
        val context = h.context
        /** [reason] goes to the log and the Mac; [userText] (if any) tells the user why we fell back. */
        fun fail(reason: String, userText: String? = null): Boolean {
            lastFailure = reason
            Log.i(TAG, "fast transfer not used: $reason")
            Notifications.cancel(context, notificationId)
            if (userText != null) {
                Notifications.event(
                    context, context.getString(R.string.fast_fallback_title),
                    context.getString(R.string.fast_fallback_text, userText),
                )
            }
            return false
        }
        if (bytes < THRESHOLD) return false
        if (Build.VERSION.SDK_INT < 33) return fail("needs Android 13")
        unsupportedReason(context)?.let { return fail(it) } // shown on the Plugins screen, not as a notification
        if (h.peers().none { it.id == peer.id }) {
            return fail("disabled on the Mac", context.getString(R.string.fast_mac_off, peer.name))
        }
        val key = context.app.peers.key(peer.id) ?: return fail("not paired")

        showConnecting(context, peer.name)
        val network = try {
            DirectNetworks.open(context) { onNetworkLost() }
        } catch (e: DirectNetworks.Failure) {
            return fail("couldn't start the hotspot (${e.detail})", context.getString(R.string.fast_hotspot_failed))
        }
        Log.i(TAG, "direct network up: ${network.kind}, ${network.band}")
        val udp = DatagramSocket(0)
        val s = Session(peer.id, sessionId ?: UUID.randomUUID().toString(), network, udp)
        session = s
        try {
            val offer = JSONObject()
                .put("sessionId", s.id)
                .put("ssid", network.ssid)
                .put("passphrase", network.passphrase)
                .put("security", network.security)
                .put("band", network.band)
                .put("kind", network.kind)
                .put("udpPort", udp.localPort)
                .put("bytes", bytes)
            if (!h.send(peer, "offer", offer)) {
                return fail("link lost", context.getString(R.string.fast_no_answer, peer.name)).also { teardown(s) }
            }

            val answer = withTimeoutOrNull(ACCEPT_TIMEOUT_MS) { s.reply.await() }
                ?: return fail("no answer", context.getString(R.string.fast_no_answer, peer.name)).also { teardown(s) }
            answer.rejectReason?.let {
                return fail("Mac declined: $it", explainReject(context, it, peer.name)).also { teardown(s) }
            }
            Log.i(TAG, "Mac accepted; waiting for it to join")

            val here = withTimeoutOrNull(HERE_TIMEOUT_MS) { receiveHere(udp, key, s.id) }
                ?: return fail("the Mac didn't join the hotspot", context.getString(R.string.fast_mac_join_failed, peer.name))
                    .also { teardown(s) }
            val (macHost, macPort) = here
            Log.i(TAG, "Mac joined the hotspot at $macHost:$macPort")
            context.app.engine.switchAddress(peer.id, macHost, macPort)
            val connected = withTimeoutOrNull(CONNECT_TIMEOUT_MS) {
                SyncState.peers.first { m ->
                    m[peer.id]?.let { it.state == LinkState.CONNECTED && it.address == "$macHost:$macPort" } == true
                }
            }
            if (connected == null) {
                return fail("couldn't reach the Mac on the hotspot", context.getString(R.string.fast_no_link, peer.name))
                    .also { teardown(s) }
            }
            s.active = true
            lastFailure = null
            Notifications.cancel(context, notificationId)
            // If the direct link drops (Mac left, network gone), go back to the normal network at once
            // instead of retrying an address that no longer exists.
            scope?.launch {
                SyncState.peers.first { m -> m[peer.id]?.state != LinkState.CONNECTED }
                mutex.withLock { if (session === s) teardown(s) }
            }
            true
        } catch (e: Exception) {
            if (e is CancellationException) {
                Notifications.cancel(context, notificationId)
                teardown(s)
                throw e
            }
            Log.w(TAG, "fast transfer setup failed", e)
            teardown(s)
            fail(e.javaClass.simpleName, context.getString(R.string.fast_no_link, peer.name))
        }
    }

    /** Ends the session with [peer]: tells the Mac, then stops the hotspot (the Mac rejoins its Wi-Fi). */
    suspend fun finish(peer: Peer, notifyPeer: Boolean = true) = mutex.withLock {
        val s = session?.takeIf { it.peerId == peer.id } ?: return@withLock
        if (notifyPeer) host?.send(peer, "end", JSONObject().put("sessionId", s.id))
        delay(END_GRACE_MS)
        teardown(s)
    }

    private fun showConnecting(context: Context, macName: String) {
        Notifications.post(
            context, notificationId,
            NotificationCompat.Builder(context, Notifications.CHANNEL_TRANSFERS)
                .setSmallIcon(R.drawable.ic_stat_clipsync)
                .setContentTitle(context.getString(R.string.fast_connecting_title, macName))
                .setContentText(context.getString(R.string.fast_connecting_text))
                .setProgress(0, 0, true)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .build(),
        )
    }

    private fun explainReject(context: Context, reason: String, macName: String): String = when (reason) {
        "disabled" -> context.getString(R.string.fast_mac_off, macName)
        "busy" -> context.getString(R.string.fast_mac_busy, macName)
        "wifi-off" -> context.getString(R.string.fast_mac_wifi_off, macName)
        "internet-busy" -> context.getString(R.string.fast_mac_internet_busy, macName)
        else -> context.getString(R.string.fast_mac_join_failed, macName)
    }

    private fun onNetworkLost() {
        val s = session ?: return
        scope?.launch { mutex.withLock { if (session === s) teardown(s) } }
    }

    private fun teardown(s: Session) {
        if (session === s) session = null
        s.active = false
        runCatching { s.udp.close() }
        runCatching { s.network.close() }
        host?.context?.app?.engine?.clearOverride(s.peerId)
    }

    /** Waits for the Mac's sealed UDP "here" on the hotspot; returns its (ip, ws port). */
    private suspend fun receiveHere(udp: DatagramSocket, key: ByteArray, sessionId: String): Pair<String, Int> =
        withContext(Dispatchers.IO) {
            udp.soTimeout = 1_000
            val buf = ByteArray(4096)
            while (isActive) {
                val packet = DatagramPacket(buf, buf.size)
                try {
                    udp.receive(packet)
                } catch (_: SocketTimeoutException) {
                    continue
                }
                val env = runCatching {
                    (Frame.decode(Crypto.open(key, packet.data.copyOf(packet.length))) as? Frame.Message)?.envelope
                }.getOrNull() ?: continue
                if (env.ns != ID || env.type != "here" || !Protocol.withinClockSkew(env.ts)) continue
                if (env.body.optString("sessionId") != sessionId) continue
                val port = env.body.optInt("port")
                val ip = packet.address?.hostAddress ?: continue
                if (port in 1..65535) return@withContext ip to port
            }
            throw CancellationException()
        }

    companion object {
        const val ID = "fastlane"
        /** Below this, the ~5-10 s network switch costs more than it saves. */
        const val THRESHOLD = 100_000_000L // same on the Mac
        private const val TAG = "FastLane"
        private const val ACCEPT_TIMEOUT_MS = 10_000L
        private const val HERE_TIMEOUT_MS = 45_000L
        private const val CONNECT_TIMEOUT_MS = 15_000L
        private const val END_GRACE_MS = 1_000L

        /** Why this phone can never do fast transfer, or null if its hardware/OS can. */
        fun hardwareUnsupportedReason(context: Context): String? {
            if (Build.VERSION.SDK_INT < 33) return "Needs Android 13 or newer."
            if (Build.VERSION.SDK_INT >= 33 && !DirectNetworks.hardwareSupported(context)) return "This phone doesn't support Wi-Fi Direct."
            return null
        }

        fun hasPermission(context: Context): Boolean = Build.VERSION.SDK_INT >= 33 &&
            ContextCompat.checkSelfPermission(context, Manifest.permission.NEARBY_WIFI_DEVICES) ==
            PackageManager.PERMISSION_GRANTED

        /** Why fast transfer can't run on this phone right now, or null if it can. */
        fun unsupportedReason(context: Context): String? =
            hardwareUnsupportedReason(context)
                ?: if (!hasPermission(context)) "Needs the Nearby devices permission." else null
    }
}

package dev.clipsync.core

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.SystemClock
import android.util.Log
import androidx.core.content.ContextCompat
import dev.clipsync.App
import dev.clipsync.R
import dev.clipsync.plugin.Peer
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.retryWhen
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.OkHttpClient
import org.json.JSONArray
import org.json.JSONObject
import java.io.IOException
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit

/**
 * Owns every peer link while SyncService is running: discovery, one supervised connection
 * per paired peer with reconnect/backoff, and routing between connections and plugins.
 *
 * Power: an idle, connected link costs one keepalive exchange per minute and nothing else.
 * While a peer is away, discovery runs in short bursts (multicast locks are expensive) and
 * reconnect attempts back off to minutes; network changes, screen-on and user actions
 * (opening the app, the tile, sharing) retry immediately. Coroutine timers use the monotonic
 * clock, so none of this wakes a sleeping phone by itself.
 */
class SyncEngine(private val app: App) {
    private val lan = LanNetwork(app)
    private val http = OkHttpClient.Builder()
        // Keepalive. Long on purpose: each ping wakes the radio. The Mac pings at the same rate.
        .pingInterval(PING_INTERVAL_S, TimeUnit.SECONDS)
        .connectTimeout(5, TimeUnit.SECONDS)
        .readTimeout(0, TimeUnit.MILLISECONDS)
        .writeTimeout(30, TimeUnit.SECONDS)
        .retryOnConnectionFailure(false)
        .dns(lan.dns)
        .build()
    /** Normal links: pinned to Wi-Fi. The fast-transfer link uses [http], since its direct network isn't Wi-Fi. */
    private val lanHttp = http.newBuilder().socketFactory(lan.socketFactory).build()

    private val discovery = Discovery(app)
    private val links = ConcurrentHashMap<String, Link>()
    private var scope: CoroutineScope? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    /** Requests an immediate discovery burst (network change, screen on, user action, link lost). */
    private val discoveryKick = Channel<Unit>(Channel.CONFLATED)
    private var screenReceiver: BroadcastReceiver? = null
    @Volatile private var lastScreenKick = 0L

    private class Link(@Volatile var peer: PairedPeer) {
        val replay = ReplayWindow()
        val kick = Channel<Unit>(Channel.CONFLATED)
        @Volatile var discovered: Pair<String, Int>? = null
        /** The Mac's IPv6 addresses from Bonjour, best first: tried after IPv4. */
        @Volatile var discovered6: List<Pair<String, Int>> = emptyList()
        /** Temporary address that replaces all others (the fast-transfer direct link). */
        @Volatile var override: Pair<String, Int>? = null
        @Volatile var conn: PeerConnection? = null
        var job: Job? = null
    }

    @Synchronized
    fun start() {
        if (scope != null) return
        val s = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        scope = s
        SyncState.setRunning(true)
        s.launch { app.peers.peers.collect { syncLinks(s, it) } }
        s.launch { runDiscovery() }
        registerNetworkCallback()
        registerScreenReceiver()
    }

    @Synchronized
    fun stop() {
        val s = scope ?: return
        scope = null
        unregisterNetworkCallback()
        unregisterScreenReceiver()
        s.cancel()
        links.values.forEach { link -> link.conn?.let { onConnectionDown(it) } }
        links.clear()
        SyncState.setRunning(false)
    }

    val isRunning: Boolean get() = scope != null

    // ---- API used by plugins (through PluginHost) and UI ----

    fun peersWith(pluginId: String): List<Peer> =
        links.values.mapNotNull { it.conn?.takeIf { c -> c.connected && pluginId in c.active }?.peer }

    fun send(peerId: String, ns: String, type: String, body: JSONObject): Boolean =
        links[peerId]?.conn?.send(Envelope.create(ns, type, body)) ?: false

    suspend fun sendChunk(peerId: String, streamId: UUID, seq: Int, data: ByteArray, offset: Int, length: Int) {
        val conn = links[peerId]?.conn ?: throw PeerGoneException("peer not connected")
        conn.sendChunk(streamId, seq, data, offset, length)
    }

    /** Local plugin set or device name changed: re-send hello on every connection. */
    fun renegotiate() = links.values.forEach { it.conn?.renegotiate() }

    /** Skip any backoff: retry every disconnected link now and run a discovery burst. */
    fun reconnectNow() {
        val idle = links.values.filter { it.conn?.connected != true }
        if (idle.isEmpty()) return
        idle.forEach { it.kick.trySend(Unit) }
        discoveryKick.trySend(Unit)
    }

    /** For user-triggered sends: nudges reconnection and waits briefly for [pluginId] to be usable. */
    suspend fun awaitPeers(pluginId: String, timeoutMs: Long = 5_000): List<Peer> {
        peersWith(pluginId).takeIf { it.isNotEmpty() }?.let { return it }
        if (!isRunning) return emptyList()
        reconnectNow()
        return withTimeoutOrNull(timeoutMs) {
            SyncState.peers.first { m -> m.values.any { it.state == LinkState.CONNECTED && pluginId in it.activePlugins } }
            peersWith(pluginId)
        }.orEmpty()
    }

    fun unpair(peerId: String) {
        links[peerId]?.conn?.let { conn ->
            conn.sendCore("unpair")
            conn.close(Protocol.CLOSE_NORMAL, "unpaired")
        }
        app.peers.remove(peerId)
    }

    // ---- Links ----

    private fun syncLinks(scope: CoroutineScope, peers: List<PairedPeer>) {
        val ids = peers.map { it.id }.toSet()
        for ((id, link) in links) {
            if (id !in ids) {
                link.job?.cancel()
                links.remove(id)
                SyncState.removePeer(id)
            }
        }
        for (peer in peers) {
            val existing = links[peer.id]
            if (existing != null) {
                val addressChanged = existing.peer.manualHost != peer.manualHost || existing.peer.manualPort != peer.manualPort
                existing.peer = peer
                if (addressChanged) existing.kick.trySend(Unit)
                continue
            }
            val link = Link(peer)
            links[peer.id] = link
            link.job = scope.launch { supervise(link) }
            discoveryKick.trySend(Unit)
        }
    }

    /** Moves [peerId]'s link to [host]:[port] right now (fast transfer). Undo with [clearOverride]. */
    fun switchAddress(peerId: String, host: String, port: Int) {
        val link = links[peerId] ?: return
        link.override = host to port
        link.conn?.close(Protocol.CLOSE_NORMAL, "switching to fast link")
        link.kick.trySend(Unit)
    }

    fun clearOverride(peerId: String) {
        val link = links[peerId] ?: return
        if (link.override == null) return
        link.override = null
        link.conn?.close(Protocol.CLOSE_NORMAL, "leaving fast link")
        link.kick.trySend(Unit)
        discoveryKick.trySend(Unit)
    }

    /** Addresses to try, in order: IPv4 first, then the IPv6 fallback (global before link-local). */
    private fun candidates(link: Link): List<Pair<String, Int>> {
        link.override?.let { return listOf(it) }
        val p = link.peer
        val port = link.discovered?.second ?: p.lastPort.takeIf { it > 0 } ?: p.manualPort
        val all = listOfNotNull(
            link.discovered,
            p.manualHost?.let { LanAddress.normalize(it) to p.manualPort },
            p.lastHost?.let { LanAddress.normalize(it) to p.lastPort },
        ) + link.discovered6 + listOfNotNull(p.host6?.let { it to port })
        val (v6, v4) = all.filter { it.second in 1..65535 }.distinct().partition { LanAddress.isIpv6(it.first) }
        return v4 + v6.sortedBy { if (LanAddress.isLinkLocal(it.first)) 1 else 0 }
    }

    private suspend fun supervise(link: Link) {
        var attempt = 0
        while (true) {
            val peer = link.peer
            val options = candidates(link)
            if (options.isEmpty()) {
                status(link, LinkState.SEARCHING)
                link.kick.receive()
                continue
            }
            val key = app.peers.key(peer.id) ?: run {
                Log.w(TAG, "no key for peer; dropping link")
                return
            }
            // One round tries every address (IPv4, then IPv6) before backing off.
            val errors = ArrayList<Throwable>()
            var result: PeerConnection.CloseResult? = null
            for ((host, port) in options) {
                status(link, LinkState.CONNECTING, LanAddress.format(host, port))
                val conn = PeerConnection(
                    http = if (link.override != null) http else lanHttp,
                    peerId = peer.id,
                    storedName = peer.name,
                    key = key,
                    url = Protocol.url(LanAddress.urlHost(host), port, deviceId = app.identity.deviceId),
                    host = host,
                    port = port,
                    replay = link.replay,
                    listener = connListener,
                )
                link.conn = conn
                val r = try {
                    conn.run()
                } finally {
                    link.conn = null
                    onConnectionDown(conn)
                }
                Log.i(TAG, "link closed: ${r.code} ${r.reason}")
                result = r
                if (r.wasConnected || r.code == Protocol.CLOSE_UNKNOWN_DEVICE) break
                r.error?.let(errors::add)
            }
            result ?: continue

            if (result.wasConnected) {
                attempt = 0
                discoveryKick.trySend(Unit) // the peer may have a new address
            } else {
                attempt++
            }
            if (result.code == Protocol.CLOSE_UNKNOWN_DEVICE) {
                status(link, LinkState.REJECTED, detail = "${link.peer.name} no longer recognises this phone. Unpair it here, then pair again.")
                withTimeoutOrNull(BACKOFF_MS.last()) { link.kick.receive() }
                continue
            }
            val wait = BACKOFF_MS[(attempt - 1).coerceIn(0, BACKOFF_MS.lastIndex)]
            // A round that never connected gets a plain-words reason; a dropped session keeps its own.
            val detail = if (!result.wasConnected && errors.isNotEmpty() && link.override == null) {
                lan.explain(errors, link.peer.name)
            } else {
                result.reason.takeIf { it.isNotBlank() }
            }
            status(link, LinkState.WAITING, detail = detail)
            // An explicit kick (network/screen/user/discovery) restarts the ladder.
            if (withTimeoutOrNull(wait) { link.kick.receive() } != null) attempt = 0
        }
    }

    private fun status(link: Link, state: LinkState, address: String? = null, detail: String? = null) {
        val conn = link.conn
        SyncState.setPeer(
            PeerStatus(
                id = link.peer.id,
                name = link.peer.name,
                state = state,
                address = address ?: conn?.address,
                activePlugins = if (state == LinkState.CONNECTED) conn?.active.orEmpty() else emptySet(),
                detail = detail,
            ),
        )
    }

    private fun onConnectionDown(conn: PeerConnection) {
        val wasActive = conn.active
        if (!conn.connected || wasActive.isEmpty()) return
        for (id in wasActive) {
            val plugin = app.registry.attached(id) ?: continue
            runCatching { plugin.onPeerDisconnected(conn.peer) }.onFailure { Log.e(TAG, "plugin $id", it) }
        }
    }

    private val connListener = object : PeerConnection.Listener {
        override fun localHello(): JSONObject = JSONObject()
            .put("deviceId", app.identity.deviceId)
            .put("name", app.identity.name.value)
            .put("platform", "android")
            .put("protocol", Protocol.VERSION)
            .put("plugins", JSONArray(app.registry.helloPlugins().map { (id, v) -> JSONObject().put("id", id).put("v", v) }))

        override fun localPlugins(): Map<String, Int> = app.registry.helloPlugins()

        override fun onActivePluginsChanged(conn: PeerConnection, removed: Set<String>, added: Set<String>) {
            val link = links[conn.peerId] ?: return
            if (conn.peer.name != link.peer.name) app.peers.update(conn.peerId) { it.copy(name = conn.peer.name) }
            // Remember the working address for next time ("connect by IP" fallback), but never
            // the temporary fast-transfer address.
            if (link.override == null) {
                app.peers.update(conn.peerId) { it.copy(lastHost = conn.host, lastPort = conn.port) }
            }
            status(link, LinkState.CONNECTED)
            for (id in removed) app.registry.attached(id)?.let { p ->
                runCatching { p.onPeerDisconnected(conn.peer) }.onFailure { Log.e(TAG, "plugin $id", it) }
            }
            for (id in added) app.registry.attached(id)?.let { p ->
                runCatching { p.onPeerConnected(conn.peer) }.onFailure { Log.e(TAG, "plugin $id", it) }
            }
        }

        override fun onMessage(conn: PeerConnection, envelope: Envelope) {
            val plugin = app.registry.attached(envelope.ns) ?: return
            runCatching { plugin.onMessage(conn.peer, envelope.type, envelope.body) }
                .onFailure { Log.e(TAG, "plugin ${envelope.ns} failed on ${envelope.type}", it) }
        }

        override fun onChunk(conn: PeerConnection, chunk: Frame.Chunk) {
            // Chunks carry no namespace; every active plugin sees them and ignores unknown streams.
            for (id in conn.active) {
                val plugin = app.registry.attached(id) ?: continue
                runCatching { plugin.onChunk(conn.peer, chunk.streamId, chunk.seq, chunk.data) }
                    .onFailure { Log.e(TAG, "plugin $id chunk", it) }
            }
        }

        override fun onUnpairedByPeer(conn: PeerConnection) {
            Notifications.event(app, app.getString(R.string.unpaired_title, conn.peer.name), app.getString(R.string.unpaired_text, conn.peer.name))
            app.peers.remove(conn.peerId)
        }
    }

    // ---- Discovery ----

    /** True while some paired peer is not connected, or the app UI wants the nearby list. */
    private fun discoveryNeeded(): Flow<Boolean> =
        combine(SyncState.peers, SyncState.uiVisible, app.peers.peers) { statuses, ui, peers ->
            ui || peers.any { statuses[it.id]?.state != LinkState.CONNECTED }
        }.distinctUntilChanged()

    /**
     * Browsing holds a MulticastLock, which makes the phone wake for every mDNS packet on the
     * network. So: browse continuously only while the app is open; otherwise in 30 s bursts,
     * spaced out 1 → 5 → 15 min while a peer stays unreachable. Kicks start a burst at once.
     */
    private suspend fun runDiscovery() {
        var round = 0
        while (true) {
            discoveryNeeded().first { it }
            val ui = SyncState.uiVisible.value
            withTimeoutOrNull(if (ui) Long.MAX_VALUE else DISCOVERY_BURST_MS) {
                coroutineScope {
                    val browsing = launch {
                        discovery.browse()
                            .retryWhen { cause, _ ->
                                Log.w(TAG, "discovery error, retrying", cause)
                                delay(5_000)
                                true
                            }
                            .collect { event ->
                                when (event) {
                                    is DiscoveryEvent.Found -> onServerFound(event.info)
                                    is DiscoveryEvent.Lost -> SyncState.removeDiscovered(event.serviceName)
                                }
                            }
                    }
                    // Stop when no longer needed, or when the UI opens/closes (switches mode).
                    combine(discoveryNeeded(), SyncState.uiVisible) { needed, u -> needed && u == ui }.first { !it }
                    browsing.cancel()
                }
            }
            SyncState.clearDiscovered()
            if (SyncState.uiVisible.value || !discoveryNeeded().first()) {
                round = 0
                continue
            }
            val wait = DISCOVERY_IDLE_MS[minOf(round++, DISCOVERY_IDLE_MS.lastIndex)]
            val kicked = withTimeoutOrNull(wait) {
                coroutineScope {
                    val uiOpened = async { SyncState.uiVisible.first { it } }
                    select<Unit> {
                        discoveryKick.onReceive { }
                        uiOpened.onAwait { }
                    }
                    uiOpened.cancel() // otherwise this scope would wait for it until the timeout
                }
                true
            }
            if (kicked == true) round = 0
        }
    }

    private fun onServerFound(info: ServerInfo) {
        SyncState.addDiscovered(info)
        val link = links[info.id] ?: return
        val address = info.host.takeUnless { LanAddress.isIpv6(it) }?.let { it to info.port }
        val v6 = info.hosts6.map { it to info.port }
        if (link.discovered != address || link.discovered6 != v6) {
            link.discovered = address
            link.discovered6 = v6
            if (link.conn?.connected != true) link.kick.trySend(Unit)
        }
    }

    private fun registerNetworkCallback() {
        val cm = app.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) = reconnectNow()
        }
        val request = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET)
            .build()
        runCatching { cm.registerNetworkCallback(request, cb) }.onSuccess { networkCallback = cb }
    }

    private fun unregisterNetworkCallback() {
        val cb = networkCallback ?: return
        networkCallback = null
        val cm = app.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        runCatching { cm.unregisterNetworkCallback(cb) }
    }

    /** Screen on / unlock: the user is around, so retry disconnected peers right away (rate-limited). */
    private fun registerScreenReceiver() {
        val r = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                val now = SystemClock.elapsedRealtime()
                if (now - lastScreenKick < SCREEN_KICK_MIN_INTERVAL_MS) return
                lastScreenKick = now
                reconnectNow()
            }
        }
        val filter = IntentFilter().apply {
            addAction(Intent.ACTION_SCREEN_ON)
            addAction(Intent.ACTION_USER_PRESENT)
        }
        ContextCompat.registerReceiver(app, r, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
        screenReceiver = r
    }

    private fun unregisterScreenReceiver() {
        screenReceiver?.let { runCatching { app.unregisterReceiver(it) } }
        screenReceiver = null
    }

    private companion object {
        const val TAG = "SyncEngine"
        const val PING_INTERVAL_S = 60L
        /** Reconnect ladder while a peer is unreachable; ends at 5 min. */
        val BACKOFF_MS = longArrayOf(1_000, 2_000, 5_000, 10_000, 30_000, 60_000, 120_000, 300_000)
        const val DISCOVERY_BURST_MS = 30_000L
        val DISCOVERY_IDLE_MS = longArrayOf(60_000, 5 * 60_000, 15 * 60_000)
        const val SCREEN_KICK_MIN_INTERVAL_MS = 30_000L
    }
}

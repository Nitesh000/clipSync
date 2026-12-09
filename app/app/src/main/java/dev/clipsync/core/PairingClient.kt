package dev.clipsync.core

import android.util.Log
import dev.clipsync.App
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import okio.ByteString.Companion.toByteString
import org.json.JSONObject
import java.net.URI
import java.net.URLDecoder
import java.util.Base64
import java.util.concurrent.TimeUnit

/**
 * Parsed `clipsync://pair?v=1&id=…&n=…&k=…` link. Optional `h`/`p` give an address for networks
 * without mDNS; optional `h6` is the Mac's IPv6 (link-local, no zone) on the same port.
 */
class PairLink(
    val serverId: String,
    val name: String,
    val pairingKey: ByteArray,
    val host: String?,
    val port: Int?,
    val host6: String? = null,
) {
    companion object {
        fun parse(raw: String): PairLink? = runCatching {
            val uri = URI(raw.trim())
            if (!uri.scheme.equals("clipsync", true) || !uri.host.equals("pair", true)) return null
            val q = uri.rawQuery.orEmpty().split('&').filter { it.isNotEmpty() }.associate {
                val k = it.substringBefore('=')
                val v = URLDecoder.decode(it.substringAfter('=', ""), "UTF-8")
                k to v
            }
            if (q["v"] != "1") return null
            val id = q["id"]?.takeIf { it.isNotBlank() } ?: return null
            val key = Base64.getUrlDecoder().decode(q["k"] ?: return null)
            if (key.size != Crypto.KEY_LEN) return null
            val h6 = q["h6"]?.let(LanAddress::normalize)?.takeIf { LanAddress.ipv6Bytes(it) != null }
            PairLink(id, q["n"]?.takeIf { it.isNotBlank() } ?: "Mac", key, q["h"], q["p"]?.toIntOrNull(), h6)
        }.getOrNull()
    }
}

sealed class PairState {
    data object Idle : PairState()
    data object Searching : PairState()
    data class Connecting(val address: String) : PairState()
    data class AwaitingConfirmation(val serverName: String) : PairState()
    data class Paired(val serverName: String) : PairState()
    data class Failed(val message: String) : PairState()
}

/** QR link → find server → `core.pair_request` → `core.pair_ok` → store device key. */
class PairingClient(private val app: App) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val lan = LanNetwork(app)
    private val http = OkHttpClient.Builder()
        .connectTimeout(5, TimeUnit.SECONDS)
        .readTimeout(0, TimeUnit.MILLISECONDS)
        .socketFactory(lan.socketFactory)
        .dns(lan.dns)
        .build()
    private var job: Job? = null

    private val _state = MutableStateFlow<PairState>(PairState.Idle)
    val state: StateFlow<PairState> = _state.asStateFlow()

    fun start(link: PairLink, manualHost: String? = null, manualPort: Int? = null) {
        job?.cancel()
        job = scope.launch {
            _state.value = try {
                pair(link, manualHost, manualPort)
            } catch (_: TimeoutCancellationException) {
                PairState.Failed("Timed out. Make sure the pairing code is still showing on the Mac.")
            } catch (e: Exception) {
                if (e is kotlinx.coroutines.CancellationException) throw e
                Log.w(TAG, "pairing failed", e)
                PairState.Failed(e.message ?: "Pairing didn't finish. Try again.")
            } finally {
                link.pairingKey.fill(0)
            }
        }
    }

    fun cancel() {
        job?.cancel()
        _state.value = PairState.Idle
    }

    fun reset() {
        if (job?.isActive != true) _state.value = PairState.Idle
    }

    private suspend fun pair(link: PairLink, manualHost: String?, manualPort: Int?): PairState {
        // IPv4 first, then the IPv6 fallback (some Wi-Fi networks break IPv4 between devices).
        val candidates: List<Pair<String, Int>> = when {
            manualHost != null && manualPort != null -> listOf(LanAddress.normalize(manualHost) to manualPort)
            link.port != null && (link.host != null || link.host6 != null) ->
                listOfNotNull(link.host?.let { it to link.port }, link.host6?.let { it to link.port })
            else -> {
                _state.value = PairState.Searching
                val server = withTimeoutOrNull(20_000) {
                    Discovery(app).browse()
                        .filterIsInstance<DiscoveryEvent.Found>()
                        .map { it.info }
                        .first { it.id == link.serverId }
                } ?: return PairState.Failed(
                    "Couldn't find ${link.name} on this network. Check both devices are on the same Wi-Fi, or enter its address.",
                )
                (listOf(server.host) + server.hosts6).distinct().map { it to server.port }
            }
        }

        val errors = ArrayList<Throwable>()
        for ((host, port) in candidates) {
            when (val attempt = attempt(link, host, port)) {
                is Attempt.Paired -> {
                    app.peers.add(
                        PairedPeer(id = link.serverId, name = link.name, lastHost = host, lastPort = port, host6 = link.host6),
                        attempt.key,
                    )
                    attempt.key.fill(0)
                    link.pairingKey.fill(0)
                    break
                }
                // Reached the Mac, which answered: that's the outcome, no other address will do better.
                is Attempt.Failed -> {
                    link.pairingKey.fill(0)
                    return PairState.Failed(attempt.message)
                }
                is Attempt.Unreachable -> errors += attempt.error
            }
        }
        if (errors.size == candidates.size) {
            link.pairingKey.fill(0)
            return PairState.Failed(lan.explain(errors, link.name))
        }
        app.settings.setSyncEnabled(true)
        app.ensureSyncRunning()
        return PairState.Paired(link.name)
    }

    private sealed class Attempt {
        class Paired(val key: ByteArray) : Attempt()
        /** The Mac answered and pairing ended (declined, expired, wrong code…). */
        class Failed(val message: String) : Attempt()
        /** Never reached the Mac at this address. */
        class Unreachable(val error: Throwable) : Attempt()
    }

    /** One pairing try at [host]:[port]. */
    private suspend fun attempt(link: PairLink, host: String, port: Int): Attempt {
        _state.value = PairState.Connecting(LanAddress.format(host, port))
        val result = CompletableDeferred<Attempt>()
        var opened = false
        val listener = object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                opened = true
                val body = JSONObject()
                    .put("deviceId", app.identity.deviceId)
                    .put("name", app.identity.name.value)
                    .put("platform", "android")
                val env = Envelope.create(Protocol.CORE, "pair_request", body)
                webSocket.send(Crypto.seal(link.pairingKey, Frame.encode(Frame.Message(env))).toByteString())
                _state.value = PairState.AwaitingConfirmation(link.name)
            }

            override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                val env = try {
                    (Frame.decode(Crypto.open(link.pairingKey, bytes.toByteArray())) as? Frame.Message)?.envelope
                } catch (_: Exception) {
                    null
                } ?: return
                if (env.ns != Protocol.CORE || !Protocol.withinClockSkew(env.ts)) return
                when (env.type) {
                    "pair_ok" -> {
                        val key = runCatching { Base64.getUrlDecoder().decode(env.body.getString("deviceKey")) }.getOrNull()
                        result.complete(
                            if (key == null || key.size != Crypto.KEY_LEN) {
                                Attempt.Failed("Pairing didn't finish. Show a new code on your Mac and try again.")
                            } else {
                                Attempt.Paired(key)
                            },
                        )
                    }
                    "error" -> result.complete(
                        Attempt.Failed(
                            if (env.body.optString("code") == "declined") "Pairing was declined on ${link.name}."
                            else env.body.optString("message").ifBlank { "Pairing failed" },
                        ),
                    )
                }
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                webSocket.close(Protocol.CLOSE_NORMAL, null)
                result.complete(Attempt.Failed(closeMessage(code, reason)))
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                result.complete(
                    if (opened) Attempt.Failed("The connection to ${link.name} dropped while pairing. Show a new code and try again.")
                    else Attempt.Unreachable(t),
                )
            }
        }
        val ws = http.newWebSocket(Request.Builder().url(Protocol.url(LanAddress.urlHost(host), port, pair = true)).build(), listener)
        try {
            val outcome = withTimeout(150_000) { result.await() }
            if (outcome is Attempt.Paired) ws.close(Protocol.CLOSE_NORMAL, "paired") else ws.cancel()
            return outcome
        } catch (e: Throwable) {
            ws.cancel()
            throw e
        }
    }

    private fun closeMessage(code: Int, reason: String) = when (code) {
        Protocol.CLOSE_DECRYPT_FAILED -> "The pairing code is wrong. Show a new code on the Mac."
        Protocol.CLOSE_UNKNOWN_DEVICE -> "The pairing code expired or was declined. Show a new code on the Mac."
        else -> "Your Mac ended the pairing. Show a new code and try again."
    }

    private companion object {
        const val TAG = "PairingClient"
    }
}

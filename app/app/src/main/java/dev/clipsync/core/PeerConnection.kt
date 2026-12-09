package dev.clipsync.core

import android.util.Log
import dev.clipsync.plugin.Peer
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.delay
import okhttp3.HttpUrl
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import okio.ByteString.Companion.toByteString
import org.json.JSONArray
import org.json.JSONObject
import java.io.IOException
import java.util.UUID
import kotlin.math.abs

/** The link to the peer closed (or was never up) while sending. */
class PeerGoneException(message: String) : IOException(message)

/** Remembers recent envelope ids to reject replays. */
class ReplayWindow(private val capacity: Int = 256) {
    private val ids = LinkedHashSet<String>()

    /** @return false if [id] was already seen. */
    @Synchronized
    fun add(id: String): Boolean {
        if (!ids.add(id)) return false
        if (ids.size > capacity) ids.remove(ids.first())
        return true
    }
}

object Protocol {
    const val VERSION = 1
    const val CORE = "core"
    const val MAX_CLOCK_SKEW_MS = 120_000L
    const val CLOSE_NORMAL = 1000
    const val CLOSE_UNKNOWN_DEVICE = 4401
    const val CLOSE_DECRYPT_FAILED = 4403
    const val CLOSE_PROTOCOL = 4400

    fun url(host: String, port: Int, deviceId: String? = null, pair: Boolean = false): HttpUrl =
        HttpUrl.Builder()
            .scheme("http") // OkHttp upgrades http(s) URLs to ws(s) for newWebSocket
            .host(host)
            .port(port)
            .addPathSegment("v${VERSION}")
            .apply {
                if (pair) addQueryParameter("pair", "1")
                if (deviceId != null) addQueryParameter("device", deviceId)
            }
            .build()

    fun withinClockSkew(ts: Long, now: Long = System.currentTimeMillis()) = abs(ts - now) <= MAX_CLOCK_SKEW_MS
}

/**
 * One WebSocket session with a paired server. Lives from [run] until the socket closes;
 * reconnecting is the caller's job (see SyncEngine).
 */
class PeerConnection(
    private val http: OkHttpClient,
    val peerId: String,
    private val storedName: String,
    private val key: ByteArray,
    private val url: HttpUrl,
    /** The address as people see it and as it's remembered (the URL may carry a placeholder for IPv6). */
    val host: String = url.host,
    val port: Int = url.port,
    private val replay: ReplayWindow,
    private val listener: Listener,
) {
    interface Listener {
        fun localHello(): JSONObject
        fun localPlugins(): Map<String, Int>
        fun onActivePluginsChanged(conn: PeerConnection, removed: Set<String>, added: Set<String>)
        fun onMessage(conn: PeerConnection, envelope: Envelope)
        fun onChunk(conn: PeerConnection, chunk: Frame.Chunk)
        fun onUnpairedByPeer(conn: PeerConnection)
    }

    /** [error]: why the socket failed, when it did (to explain it in plain words). */
    data class CloseResult(val code: Int, val reason: String, val wasConnected: Boolean, val error: Throwable? = null)

    @Volatile private var socket: WebSocket? = null
    @Volatile private var remotePlugins: Map<String, Int>? = null
    @Volatile var active: Set<String> = emptySet(); private set
    @Volatile var peer: Peer = Peer(peerId, storedName, "unknown"); private set
    @Volatile var connected = false; private set
    private val closed = CompletableDeferred<CloseResult>()
    private val lock = Any()

    val address: String get() = LanAddress.format(host, port)

    /** Connects and suspends until the session ends. Cancelling closes the socket. */
    suspend fun run(): CloseResult {
        val ws = http.newWebSocket(Request.Builder().url(url).build(), wsListener)
        socket = ws
        try {
            return closed.await()
        } catch (e: CancellationException) {
            ws.close(Protocol.CLOSE_NORMAL, "going away")
            ws.cancel()
            throw e
        } finally {
            socket = null
        }
    }

    fun close(code: Int = Protocol.CLOSE_NORMAL, reason: String? = null) {
        socket?.close(code, reason)
        finish(code, reason ?: "")
    }

    fun send(envelope: Envelope): Boolean {
        val ws = socket ?: return false
        return ws.send(Crypto.seal(key, Frame.encode(Frame.Message(envelope))).toByteString())
    }

    fun sendCore(type: String, body: JSONObject = JSONObject()) = send(Envelope.create(Protocol.CORE, type, body))

    /** Sends a kind-0x02 chunk, suspending while OkHttp's outgoing queue is above [MAX_QUEUE_BYTES]. */
    suspend fun sendChunk(streamId: UUID, seq: Int, data: ByteArray, offset: Int = 0, length: Int = data.size) {
        while (true) {
            val ws = socket ?: throw PeerGoneException("connection closed")
            if (closed.isCompleted) throw PeerGoneException("connection closed")
            if (ws.queueSize() <= MAX_QUEUE_BYTES) {
                val frame = Crypto.seal(key, Frame.encodeChunk(streamId, seq, data, offset, length))
                if (!ws.send(frame.toByteString())) throw PeerGoneException("send failed")
                return
            }
            delay(10)
        }
    }

    /** Re-sends hello after the local plugin set changed, and recomputes the active set. */
    fun renegotiate() {
        sendCore("hello", listener.localHello())
        if (remotePlugins != null) recomputeActive()
    }

    private fun finish(code: Int, reason: String, error: Throwable? = null) {
        closed.complete(CloseResult(code, reason, connected, error))
    }

    private val wsListener = object : WebSocketListener() {
        override fun onOpen(webSocket: WebSocket, response: Response) {
            sendCore("hello", listener.localHello())
        }

        override fun onMessage(webSocket: WebSocket, bytes: ByteString) = handleFrame(bytes.toByteArray())

        override fun onMessage(webSocket: WebSocket, text: String) {
            // Protocol v1 is binary-only; text frames are ignored.
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            webSocket.close(Protocol.CLOSE_NORMAL, null)
            finish(code, reason)
        }

        override fun onClosed(webSocket: WebSocket, code: Int, reason: String) = finish(code, reason)

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
            val code = when (response?.code) {
                401, 404 -> Protocol.CLOSE_UNKNOWN_DEVICE
                else -> -1
            }
            finish(code, t.message ?: t.javaClass.simpleName, t)
        }
    }

    private fun handleFrame(bytes: ByteArray) {
        val plain = try {
            Crypto.open(key, bytes)
        } catch (_: CryptoException) {
            Log.w(TAG, "decrypt failed, closing")
            close(Protocol.CLOSE_DECRYPT_FAILED, "decrypt failed")
            return
        }
        val frame = try {
            Frame.decode(plain)
        } catch (e: FrameException) {
            sendError("bad_frame", e.message ?: "bad frame")
            return
        }
        try {
            when (frame) {
                is Frame.Message -> handleEnvelope(frame.envelope)
                is Frame.Chunk -> if (connected) listener.onChunk(this, frame)
            }
        } catch (e: Exception) {
            // A bug here must not take the link down (OkHttp would reset the socket and we'd
            // reconnect in a loop). Log it and tell the peer where it happened, so it shows in
            // the Mac's log too. Only the type and code location: messages could hold user data.
            Log.e(TAG, "error handling frame", e)
            val at = e.stackTrace.firstOrNull { it.className.startsWith("dev.clipsync") }
            sendError("internal", "android: ${e.javaClass.name} at ${at?.className}.${at?.methodName}:${at?.lineNumber}")
        }
    }

    private fun handleEnvelope(env: Envelope) {
        if (!Protocol.withinClockSkew(env.ts)) {
            Log.w(TAG, "dropping $env: clock skew")
            return
        }
        if (!replay.add(env.id)) {
            Log.w(TAG, "dropping $env: replay")
            return
        }
        if (env.ns == Protocol.CORE) {
            handleCore(env)
        } else if (env.ns in active) {
            listener.onMessage(this, env)
        }
        // Unknown or inactive namespaces are ignored.
    }

    private fun handleCore(env: Envelope) {
        when (env.type) {
            "hello" -> handleHello(env.body)
            "unpair" -> {
                listener.onUnpairedByPeer(this)
                close(Protocol.CLOSE_NORMAL, "unpaired")
            }
            "error" -> Log.w(TAG, "peer error: ${env.body.optString("code")} ${env.body.optString("message")}")
            "ping" -> Unit
            else -> sendError("unknown_type", "core.${env.type}")
        }
    }

    private fun handleHello(body: JSONObject) {
        val remoteId = body.optString("deviceId")
        if (remoteId != peerId) {
            Log.w(TAG, "hello deviceId mismatch")
            close(Protocol.CLOSE_DECRYPT_FAILED, "identity mismatch")
            return
        }
        if (body.optInt("protocol", -1) != Protocol.VERSION) {
            sendError("protocol", "unsupported protocol")
            close(Protocol.CLOSE_PROTOCOL, "unsupported protocol")
            return
        }
        peer = Peer(
            id = peerId,
            name = body.optString("name").ifBlank { storedName },
            platform = body.optString("platform").ifBlank { "unknown" },
        )
        val list = body.optJSONArray("plugins") ?: JSONArray()
        remotePlugins = buildMap {
            for (i in 0 until list.length()) {
                val p = list.optJSONObject(i) ?: continue
                put(p.optString("id"), p.optInt("v", -1))
            }
        }
        connected = true
        recomputeActive()
    }

    private fun recomputeActive() = synchronized(lock) {
        val remote = remotePlugins ?: return
        val next = listener.localPlugins().filter { (id, v) -> remote[id] == v }.keys
        val old = active
        active = next
        listener.onActivePluginsChanged(this, old - next, next - old)
    }

    private fun sendError(code: String, message: String) =
        sendCore("error", JSONObject().put("code", code).put("message", message))

    companion object {
        private const val TAG = "PeerConnection"
        /** OkHttp fails the socket past 16 MB queued; stay well below. */
        const val MAX_QUEUE_BYTES = 4L * 1024 * 1024
    }
}

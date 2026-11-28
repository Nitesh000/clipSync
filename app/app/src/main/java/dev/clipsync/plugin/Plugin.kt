package dev.clipsync.plugin

import android.content.Context
import org.json.JSONObject
import java.util.UUID

/** A connected remote device, as plugins see it. */
data class Peer(val id: String, val name: String, val platform: String)

/**
 * A feature that can be turned on or off. Its [id] is the protocol namespace (`ns`).
 * Callbacks may arrive on network threads; keep them quick and thread-safe.
 */
interface Plugin {
    val id: String
    /** Protocol major version; active only if the peer advertises the same. */
    val version: Int
    val title: String
    val description: String get() = ""
    val requiredPermissions: List<String> get() = emptyList()
    /** Android components (tile, share target…) that exist only while this plugin is enabled. */
    val components: List<Class<*>> get() = emptyList()

    fun onAttach(host: PluginHost) {}
    fun onPeerConnected(peer: Peer) {}
    fun onMessage(peer: Peer, type: String, body: JSONObject)
    fun onChunk(peer: Peer, streamId: UUID, seq: Int, data: ByteArray) {}
    fun onPeerDisconnected(peer: Peer) {}
    fun onDetach() {}
}

interface PluginHost {
    val context: Context
    /** Connected peers that have this plugin active. */
    fun peers(): List<Peer>
    /** Sends `ns = this plugin's id`. Returns false if the peer isn't connected. */
    fun send(peer: Peer, type: String, body: JSONObject): Boolean
    /** Sends a binary chunk; suspends while the connection's send queue is full. */
    suspend fun sendChunk(peer: Peer, streamId: UUID, seq: Int, data: ByteArray, offset: Int = 0, length: Int = data.size)
    fun notify(title: String, text: String)
}

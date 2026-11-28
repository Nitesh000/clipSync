package dev.clipsync.core

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

enum class LinkState { SEARCHING, CONNECTING, CONNECTED, WAITING, REJECTED }

data class PeerStatus(
    val id: String,
    val name: String,
    val state: LinkState,
    val address: String? = null,
    val activePlugins: Set<String> = emptySet(),
    val detail: String? = null,
)

/** Observable state for the UI, notification and tile. */
object SyncState {
    private val _running = MutableStateFlow(false)
    val running: StateFlow<Boolean> = _running.asStateFlow()

    private val _peers = MutableStateFlow<Map<String, PeerStatus>>(emptyMap())
    val peers: StateFlow<Map<String, PeerStatus>> = _peers.asStateFlow()

    private val _discovered = MutableStateFlow<List<ServerInfo>>(emptyList())
    val discovered: StateFlow<List<ServerInfo>> = _discovered.asStateFlow()

    /** True while MainActivity is visible; keeps discovery running for the "nearby" list. */
    val uiVisible = MutableStateFlow(false)

    internal fun setRunning(value: Boolean) {
        _running.value = value
        if (!value) {
            _peers.value = emptyMap()
            _discovered.value = emptyList()
        }
    }

    internal fun setPeer(status: PeerStatus) = _peers.update { it + (status.id to status) }
    internal fun removePeer(id: String) = _peers.update { it - id }

    internal fun clearDiscovered() { _discovered.value = emptyList() }
    internal fun addDiscovered(info: ServerInfo) = _discovered.update { list ->
        list.filterNot { it.serviceName == info.serviceName } + info
    }
    internal fun removeDiscovered(serviceName: String) = _discovered.update { list ->
        list.filterNot { it.serviceName == serviceName }
    }

    val connectedCount: Int get() = _peers.value.values.count { it.state == LinkState.CONNECTED }
}

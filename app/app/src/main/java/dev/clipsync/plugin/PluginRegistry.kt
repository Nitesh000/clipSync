package dev.clipsync.plugin

import android.content.ComponentName
import android.content.pm.PackageManager
import android.util.Log
import dev.clipsync.App
import dev.clipsync.core.Notifications
import org.json.JSONObject
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

/**
 * Holds every built-in plugin. Only enabled plugins are attached and advertised in
 * `core.hello`; disabled plugins also have their Android components turned off, so their
 * tile and share target disappear from the system UI.
 */
class PluginRegistry(private val app: App, val all: List<Plugin>) {
    private val attached = ConcurrentHashMap<String, Plugin>()

    fun init() {
        val enabled = app.settings.enabledPlugins.value
        all.filter { it.id in enabled }.forEach(::attach)
        syncComponents()
    }

    fun attached(id: String): Plugin? = attached[id]

    fun isEnabled(id: String) = attached.containsKey(id)

    inline fun <reified T : Plugin> get(): T = all.filterIsInstance<T>().first()

    /** Plugins advertised in hello: id → major version. */
    fun helloPlugins(): Map<String, Int> = attached.values.associate { it.id to it.version }

    fun setEnabled(id: String, enabled: Boolean) {
        val plugin = all.firstOrNull { it.id == id } ?: return
        if (enabled == isEnabled(id)) return
        app.settings.setPluginEnabled(id, enabled)
        if (enabled) attach(plugin) else detach(plugin)
        syncComponents()
        app.engine.renegotiate()
    }

    private fun attach(plugin: Plugin) {
        attached[plugin.id] = plugin
        runCatching { plugin.onAttach(HostImpl(plugin)) }.onFailure { Log.e(TAG, "attach ${plugin.id}", it) }
    }

    private fun detach(plugin: Plugin) {
        val peers = app.engine.peersWith(plugin.id)
        attached.remove(plugin.id)
        peers.forEach { runCatching { plugin.onPeerDisconnected(it) } }
        runCatching { plugin.onDetach() }.onFailure { Log.e(TAG, "detach ${plugin.id}", it) }
    }

    private fun syncComponents() {
        val pm = app.packageManager
        val wanted = HashMap<Class<*>, Boolean>()
        for (p in all) for (c in p.components) wanted[c] = (wanted[c] ?: false) || isEnabled(p.id)
        for ((cls, on) in wanted) {
            val name = ComponentName(app, cls)
            val state = if (on) PackageManager.COMPONENT_ENABLED_STATE_DEFAULT else PackageManager.COMPONENT_ENABLED_STATE_DISABLED
            if (pm.getComponentEnabledSetting(name) != state) {
                pm.setComponentEnabledSetting(name, state, PackageManager.DONT_KILL_APP)
            }
        }
    }

    private inner class HostImpl(private val plugin: Plugin) : PluginHost {
        override val context get() = app
        override fun peers() = if (isEnabled(plugin.id)) app.engine.peersWith(plugin.id) else emptyList()
        override fun send(peer: Peer, type: String, body: JSONObject) =
            isEnabled(plugin.id) && app.engine.send(peer.id, plugin.id, type, body)
        override suspend fun sendChunk(peer: Peer, streamId: UUID, seq: Int, data: ByteArray, offset: Int, length: Int) =
            app.engine.sendChunk(peer.id, streamId, seq, data, offset, length)
        override fun notify(title: String, text: String) = Notifications.event(app, title, text)
    }

    private companion object {
        const val TAG = "PluginRegistry"
    }
}

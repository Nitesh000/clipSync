package dev.clipsync

import android.app.Application
import android.content.Context
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import dev.clipsync.core.AppSettings
import dev.clipsync.core.Identity
import dev.clipsync.core.Notifications
import dev.clipsync.core.PairingClient
import dev.clipsync.core.PeerStore
import dev.clipsync.core.SyncEngine
import dev.clipsync.core.SyncService
import dev.clipsync.plugin.PluginRegistry
import dev.clipsync.plugins.clipboard.ClipboardPlugin
import dev.clipsync.plugins.fastlane.FastLanePlugin
import dev.clipsync.plugins.files.FilesPlugin

class App : Application() {
    /** For short user-triggered work that outlives an activity (e.g. "send clipboard" from the tile). */
    val appScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)

    lateinit var settings: AppSettings; private set
    lateinit var identity: Identity; private set
    lateinit var peers: PeerStore; private set
    lateinit var registry: PluginRegistry; private set
    lateinit var engine: SyncEngine; private set
    lateinit var pairing: PairingClient; private set

    override fun onCreate() {
        super.onCreate()
        Notifications.createChannels(this)
        val plugins = listOf(ClipboardPlugin(), FilesPlugin(), FastLanePlugin())
        // Everything on by default, fast transfer included (it's an option of Files in the UI).
        settings = AppSettings(this, defaultPlugins = plugins.map { it.id }.toSet())
        identity = Identity(this)
        peers = PeerStore(this)
        engine = SyncEngine(this)
        registry = PluginRegistry(this, plugins)
        registry.init()
        pairing = PairingClient(this)
    }

    /** Starts the foreground service if there's something to sync with. */
    fun ensureSyncRunning(): Boolean {
        if (!settings.syncEnabled.value || peers.peers.value.isEmpty()) return false
        // Already up: don't restart it. A restart re-posts the ongoing notification, and when that
        // happens as the shade closes (Send clipboard button), the shade animation stutters.
        if (SyncService.running) return true
        SyncService.start(this)
        return true
    }
}

val Context.app: App get() = applicationContext as App

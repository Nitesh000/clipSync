package dev.clipsync.core

import android.content.Context
import androidx.core.content.edit
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

enum class FileAcceptMode { AUTO, ASK }

/** User preferences. Small and read synchronously, so plain SharedPreferences. */
class AppSettings(context: Context, defaultPlugins: Set<String>) {
    private val prefs = context.getSharedPreferences("settings", Context.MODE_PRIVATE)

    private val _enabledPlugins = MutableStateFlow(prefs.getStringSet(K_PLUGINS, null)?.toSet() ?: defaultPlugins)
    val enabledPlugins: StateFlow<Set<String>> = _enabledPlugins.asStateFlow()

    private val _fileAcceptMode = MutableStateFlow(
        runCatching { FileAcceptMode.valueOf(prefs.getString(K_ACCEPT, null)!!) }.getOrDefault(FileAcceptMode.AUTO),
    )
    val fileAcceptMode: StateFlow<FileAcceptMode> = _fileAcceptMode.asStateFlow()

    private val _startOnBoot = MutableStateFlow(prefs.getBoolean(K_BOOT, true))
    val startOnBoot: StateFlow<Boolean> = _startOnBoot.asStateFlow()

    /** The app's main on/off switch. Off: no service, no connection, nothing in the background. */
    private val _syncEnabled = MutableStateFlow(prefs.getBoolean(K_SYNC, true))
    val syncEnabled: StateFlow<Boolean> = _syncEnabled.asStateFlow()

    fun setSyncEnabled(value: Boolean) {
        if (_syncEnabled.value == value) return
        prefs.edit { putBoolean(K_SYNC, value) }
        _syncEnabled.value = value
    }

    fun setPluginEnabled(id: String, enabled: Boolean) {
        val next = if (enabled) _enabledPlugins.value + id else _enabledPlugins.value - id
        prefs.edit { putStringSet(K_PLUGINS, next) }
        _enabledPlugins.value = next
    }

    fun setFileAcceptMode(mode: FileAcceptMode) {
        prefs.edit { putString(K_ACCEPT, mode.name) }
        _fileAcceptMode.value = mode
    }

    fun setStartOnBoot(value: Boolean) {
        prefs.edit { putBoolean(K_BOOT, value) }
        _startOnBoot.value = value
    }

    private companion object {
        const val K_PLUGINS = "enabled_plugins"
        const val K_ACCEPT = "file_accept_mode"
        const val K_BOOT = "start_on_boot"
        const val K_SYNC = "sync_enabled"
    }
}

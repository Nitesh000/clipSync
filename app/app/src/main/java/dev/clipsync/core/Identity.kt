package dev.clipsync.core

import android.content.Context
import android.os.Build
import android.provider.Settings
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import androidx.core.content.edit
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.json.JSONArray
import org.json.JSONObject
import java.security.KeyStore
import java.util.UUID
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** This device's own identity: a stable id and a user-editable display name. */
class Identity(private val context: Context) {
    private val prefs = context.getSharedPreferences("identity", Context.MODE_PRIVATE)

    val deviceId: String = prefs.getString(K_ID, null) ?: UUID.randomUUID().toString().also {
        prefs.edit { putString(K_ID, it) }
    }

    private val _name = MutableStateFlow(prefs.getString(K_NAME, null) ?: defaultName())
    val name: StateFlow<String> = _name.asStateFlow()

    fun rename(newName: String) {
        val n = newName.trim().take(64).ifEmpty { defaultName() }
        prefs.edit { putString(K_NAME, n) }
        _name.value = n
    }

    private fun defaultName(): String =
        Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)?.takeIf { it.isNotBlank() }
            ?: Build.MODEL

    private companion object {
        const val K_ID = "device_id"
        const val K_NAME = "device_name"
    }
}

data class PairedPeer(
    val id: String,
    val name: String,
    /** Last address seen via discovery or used successfully. */
    val lastHost: String? = null,
    val lastPort: Int = 0,
    /** "Connect by IP" fallback set by the user, for networks that block mDNS. */
    val manualHost: String? = null,
    val manualPort: Int = 0,
    /** The Mac's IPv6 from its pairing code (link-local, no zone), tried when IPv4 fails. */
    val host6: String? = null,
) {
    internal fun toJson() = JSONObject()
        .put("id", id).put("name", name)
        .put("lastHost", lastHost ?: JSONObject.NULL).put("lastPort", lastPort)
        .put("manualHost", manualHost ?: JSONObject.NULL).put("manualPort", manualPort)
        .put("host6", host6 ?: JSONObject.NULL)

    internal companion object {
        fun fromJson(o: JSONObject) = PairedPeer(
            id = o.getString("id"),
            name = o.optString("name", "Unknown"),
            lastHost = o.optString("lastHost").takeIf { it.isNotEmpty() && !o.isNull("lastHost") },
            lastPort = o.optInt("lastPort"),
            manualHost = o.optString("manualHost").takeIf { it.isNotEmpty() && !o.isNull("manualHost") },
            manualPort = o.optInt("manualPort"),
            host6 = o.optString("host6").takeIf { it.isNotEmpty() && !o.isNull("host6") },
        )
    }
}

/**
 * Paired peers and their device keys. Keys are wrapped with an Android Keystore AES-GCM key,
 * so the raw device keys never touch disk in the clear. Never log them.
 */
class PeerStore(context: Context) {
    private val prefs = context.getSharedPreferences("peers", Context.MODE_PRIVATE)
    private val wrapper = KeyWrapper()
    private val keyCache = HashMap<String, ByteArray>()

    private val _peers = MutableStateFlow(load())
    val peers: StateFlow<List<PairedPeer>> = _peers.asStateFlow()

    fun get(id: String): PairedPeer? = _peers.value.firstOrNull { it.id == id }

    @Synchronized
    fun key(id: String): ByteArray? {
        keyCache[id]?.let { return it }
        val blob = prefs.getString(K_KEY + id, null) ?: return null
        return runCatching { wrapper.unwrap(Base64.decode(blob, Base64.NO_WRAP)) }.getOrNull()
            ?.also { keyCache[id] = it }
    }

    @Synchronized
    fun add(peer: PairedPeer, deviceKey: ByteArray) {
        require(deviceKey.size == Crypto.KEY_LEN)
        val wrapped = Base64.encodeToString(wrapper.wrap(deviceKey), Base64.NO_WRAP)
        prefs.edit { putString(K_KEY + peer.id, wrapped) }
        keyCache[peer.id] = deviceKey.copyOf()
        save(_peers.value.filterNot { it.id == peer.id } + peer)
    }

    @Synchronized
    fun remove(id: String) {
        keyCache.remove(id)?.fill(0)
        prefs.edit { remove(K_KEY + id) }
        save(_peers.value.filterNot { it.id == id })
    }

    @Synchronized
    fun update(id: String, transform: (PairedPeer) -> PairedPeer) {
        val list = _peers.value
        val old = list.firstOrNull { it.id == id } ?: return
        val new = transform(old)
        if (new != old) save(list.map { if (it.id == id) new else it })
    }

    private fun save(list: List<PairedPeer>) {
        prefs.edit { putString(K_LIST, JSONArray(list.map { it.toJson() }).toString()) }
        _peers.value = list
    }

    private fun load(): List<PairedPeer> {
        val raw = prefs.getString(K_LIST, null) ?: return emptyList()
        return runCatching {
            val arr = JSONArray(raw)
            List(arr.length()) { PairedPeer.fromJson(arr.getJSONObject(it)) }
        }.getOrDefault(emptyList())
    }

    private companion object {
        const val K_LIST = "list"
        const val K_KEY = "key."
    }
}

/** Wraps secrets with a non-exportable AES-256-GCM key held in the Android Keystore. */
internal class KeyWrapper(private val alias: String = "clipsync.peer-keys") {
    private fun secretKey(): SecretKey {
        val ks = KeyStore.getInstance(PROVIDER).apply { load(null) }
        (ks.getKey(alias, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER)
        gen.init(
            KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }

    fun wrap(plain: ByteArray): ByteArray {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, secretKey())
        return cipher.iv + cipher.doFinal(plain)
    }

    fun unwrap(blob: ByteArray): ByteArray {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, secretKey(), GCMParameterSpec(128, blob, 0, IV_LEN))
        return cipher.doFinal(blob, IV_LEN, blob.size - IV_LEN)
    }

    private companion object {
        const val PROVIDER = "AndroidKeyStore"
        const val TRANSFORMATION = "AES/GCM/NoPadding"
        const val IV_LEN = 12
    }
}

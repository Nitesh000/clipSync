package dev.clipsync.core

import android.annotation.SuppressLint
import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.util.Log
import androidx.annotation.RequiresApi
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.channels.trySendBlocking
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.callbackFlow
import java.net.Inet4Address
import java.net.InetAddress
import java.util.concurrent.Executors

data class ServerInfo(
    val serviceName: String,
    /** Server device id from TXT `id`; empty if the record didn't carry one. */
    val id: String,
    val name: String,
    val host: String,
    val port: Int,
    val protocol: Int,
)

sealed class DiscoveryEvent {
    data class Found(val info: ServerInfo) : DiscoveryEvent()
    data class Lost(val serviceName: String) : DiscoveryEvent()
}

/**
 * Browses `_clipsync._tcp` with NsdManager. Holds a MulticastLock only while collected.
 * Before API 34 `resolveService` handles one request at a time, so requests are queued;
 * on 34+ `registerServiceInfoCallback` is used, which also reports address changes.
 */
class Discovery(context: Context) {
    private val appContext = context.applicationContext
    private val nsd = appContext.getSystemService(NsdManager::class.java)
    private val wifi = appContext.getSystemService(WifiManager::class.java)

    fun browse(): Flow<DiscoveryEvent> = callbackFlow {
        val lock = wifi.createMulticastLock("clipsync-discovery").apply {
            setReferenceCounted(false)
            acquire()
        }
        val emit: (DiscoveryEvent) -> Unit = { trySendBlocking(it) }
        val resolver: Resolver =
            if (Build.VERSION.SDK_INT >= 34) CallbackResolver(nsd, emit) else QueueResolver(nsd, emit)

        val listener = object : NsdManager.DiscoveryListener {
            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                close(IllegalStateException("NSD discovery failed to start: $errorCode"))
            }
            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
            override fun onDiscoveryStarted(serviceType: String) { Log.d(TAG, "discovery started") }
            override fun onDiscoveryStopped(serviceType: String) { Log.d(TAG, "discovery stopped") }
            override fun onServiceFound(info: NsdServiceInfo) = resolver.resolve(info)
            override fun onServiceLost(info: NsdServiceInfo) {
                resolver.forget(info.serviceName)
                emit(DiscoveryEvent.Lost(info.serviceName))
            }
        }
        nsd.discoverServices(SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, listener)

        awaitClose {
            runCatching { nsd.stopServiceDiscovery(listener) }
            resolver.stop()
            if (lock.isHeld) lock.release()
        }
    }

    private interface Resolver {
        fun resolve(info: NsdServiceInfo)
        fun forget(serviceName: String)
        fun stop()
    }

    @RequiresApi(34)
    private class CallbackResolver(
        private val nsd: NsdManager,
        private val emit: (DiscoveryEvent) -> Unit,
    ) : Resolver {
        private val callbacks = HashMap<String, NsdManager.ServiceInfoCallback>()

        @Synchronized
        override fun resolve(info: NsdServiceInfo) {
            if (callbacks.containsKey(info.serviceName)) return
            val cb = object : NsdManager.ServiceInfoCallback {
                override fun onServiceInfoCallbackRegistrationFailed(errorCode: Int) {
                    Log.w(TAG, "service info callback failed: $errorCode")
                    synchronized(this@CallbackResolver) { callbacks.remove(info.serviceName) }
                }
                override fun onServiceUpdated(updated: NsdServiceInfo) {
                    toServerInfo(updated, updated.hostAddresses)?.let { emit(DiscoveryEvent.Found(it)) }
                }
                override fun onServiceLost() {}
                override fun onServiceInfoCallbackUnregistered() {}
            }
            callbacks[info.serviceName] = cb
            runCatching { nsd.registerServiceInfoCallback(info, CALLBACK_EXECUTOR, cb) }
                .onFailure { callbacks.remove(info.serviceName) }
        }

        @Synchronized
        override fun forget(serviceName: String) {
            callbacks.remove(serviceName)?.let { runCatching { nsd.unregisterServiceInfoCallback(it) } }
        }

        @Synchronized
        override fun stop() {
            callbacks.values.forEach { runCatching { nsd.unregisterServiceInfoCallback(it) } }
            callbacks.clear()
            // Don't shut the executor down: unregistering is asynchronous, and NsdManager still
            // delivers onServiceInfoCallbackUnregistered (and possibly a last update) to it
            // afterwards. A shut-down executor rejects that on NsdManager's thread, which crashed
            // the whole app each time discovery stopped (i.e. right after connecting in the
            // background), so the service restarted and reconnected in a loop.
        }
    }

    /** Serial resolve queue for API < 34. */
    private class QueueResolver(
        private val nsd: NsdManager,
        private val emit: (DiscoveryEvent) -> Unit,
    ) : Resolver {
        private val queue = ArrayDeque<NsdServiceInfo>()
        private var busy = false
        private var stopped = false

        @Synchronized
        override fun resolve(info: NsdServiceInfo) {
            if (stopped || queue.any { it.serviceName == info.serviceName }) return
            queue.addLast(info)
            next()
        }

        @Synchronized
        override fun forget(serviceName: String) {
            queue.removeAll { it.serviceName == serviceName }
        }

        @Synchronized
        override fun stop() {
            stopped = true
            queue.clear()
        }

        @Suppress("DEPRECATION")
        private fun next() {
            if (busy || stopped) return
            val info = queue.removeFirstOrNull() ?: return
            busy = true
            nsd.resolveService(info, object : NsdManager.ResolveListener {
                override fun onResolveFailed(serviceInfo: NsdServiceInfo, errorCode: Int) {
                    Log.w(TAG, "resolve failed: $errorCode")
                    done()
                }
                override fun onServiceResolved(resolved: NsdServiceInfo) {
                    toServerInfo(resolved, listOfNotNull(resolved.host))?.let { emit(DiscoveryEvent.Found(it)) }
                    done()
                }
            })
        }

        @Synchronized
        private fun done() {
            busy = false
            next()
        }
    }

    companion object {
        const val SERVICE_TYPE = "_clipsync._tcp"
        private const val TAG = "Discovery"

        /**
         * One thread for NsdManager service-info callbacks, for the life of the process. It must
         * outlive every browse session (see [CallbackResolver.stop]). Idle, it costs nothing.
         */
        private val CALLBACK_EXECUTOR = Executors.newSingleThreadExecutor { r ->
            Thread(r, "nsd-callbacks").apply { isDaemon = true }
        }

        @SuppressLint("NewApi")
        internal fun toServerInfo(info: NsdServiceInfo, addresses: List<InetAddress>): ServerInfo? {
            val host = pickAddress(addresses) ?: return null
            val attrs = info.attributes ?: emptyMap()
            fun attr(k: String) = attrs[k]?.toString(Charsets.UTF_8)
            return ServerInfo(
                serviceName = info.serviceName,
                id = attr("id").orEmpty(),
                name = attr("n")?.takeIf { it.isNotBlank() } ?: info.serviceName,
                host = host,
                port = info.port,
                protocol = attr("v")?.toIntOrNull() ?: 0,
            )
        }

        /** Prefer IPv4; avoid link-local IPv6 (needs a scope id that URLs handle poorly). */
        private fun pickAddress(addresses: List<InetAddress>): String? {
            addresses.firstOrNull { it is Inet4Address }?.let { return it.hostAddress }
            return addresses.firstOrNull { !it.isLinkLocalAddress }?.hostAddress
        }
    }
}

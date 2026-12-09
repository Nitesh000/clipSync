package dev.clipsync.core

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import okhttp3.Dns
import java.net.ConnectException
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress
import java.net.NetworkInterface
import java.net.NoRouteToHostException
import java.net.Socket
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import javax.net.SocketFactory

/**
 * Addresses on the local network, as ClipSync stores and shows them: an IPv4 literal, an IPv6
 * literal without brackets or zone ("fe80::1"), or a host name.
 *
 * Why IPv6 at all: on some Wi-Fi networks IPv4 between two devices fails (ARP never completes)
 * while IPv6 link-local between them works. See PROTOCOL-NOTES.md → "IPv6 fallback".
 */
object LanAddress {
    private const val V6_PREFIX = "v6-"
    private const val V6_SUFFIX = ".clipsync.invalid"

    fun isIpv6(host: String) = ':' in host

    /** "192.168.1.6:57889" or "[fe80::1]:57889". */
    fun format(host: String, port: Int) = if (isIpv6(host)) "[$host]:$port" else "$host:$port"

    /** Strips brackets and a zone ("[fe80::1%wlan0]" → "fe80::1"); IPv6 comes out in canonical form. */
    fun normalize(raw: String): String {
        val h = raw.trim().removePrefix("[").removeSuffix("]").substringBefore('%')
        if (!isIpv6(h)) return h
        return ipv6Bytes(h)?.let(::canonical) ?: h
    }

    /** RFC 5952 text ("fe80::1"), the same on every runtime (Java's own differs between JVMs). */
    fun canonical(bytes: ByteArray): String {
        val groups = IntArray(8) { ((bytes[it * 2].toInt() and 0xff) shl 8) or (bytes[it * 2 + 1].toInt() and 0xff) }
        var bestStart = -1
        var bestLen = 1 // a single zero group isn't shortened
        var i = 0
        while (i < 8) {
            if (groups[i] == 0) {
                var j = i
                while (j < 8 && groups[j] == 0) j++
                if (j - i > bestLen) { bestStart = i; bestLen = j - i }
                i = j
            } else {
                i++
            }
        }
        fun hex(range: IntRange) = range.joinToString(":") { Integer.toHexString(groups[it]) }
        if (bestStart < 0) return hex(0..7)
        return hex(0 until bestStart) + "::" + hex(bestStart + bestLen..7)
    }

    /** "192.168.1.6:57889", "[fe80::1]:57889" or a bare host → (host, port?). */
    fun parseHostPort(raw: String): Pair<String, Int?>? {
        val s = raw.trim()
        if (s.isEmpty()) return null
        if (s.startsWith("[")) {
            val end = s.indexOf(']').takeIf { it > 0 } ?: return null
            return normalize(s.substring(0, end + 1)) to s.substring(end + 1).removePrefix(":").toIntOrNull()
        }
        // More than one colon and no brackets: a bare IPv6 address.
        if (s.count { it == ':' } > 1) return normalize(s) to null
        return s.substringBefore(':') to s.substringAfter(':', "").toIntOrNull()
    }

    fun ipv6Bytes(host: String): ByteArray? {
        if (!isIpv6(host)) return null
        // A literal: no lookup happens for a numeric address.
        return runCatching { InetAddress.getByName(host.substringBefore('%')) }.getOrNull()
            ?.takeIf { it is Inet6Address }?.address
    }

    fun isLinkLocal(host: String): Boolean {
        val b = ipv6Bytes(host) ?: return false
        return b[0] == 0xfe.toByte() && (b[1].toInt() and 0xc0) == 0x80
    }

    /** IPv6 addresses to try, best first: global or unique-local before link-local. */
    fun orderIpv6(hosts: List<String>): List<String> =
        hosts.map(::normalize).filter(::isIpv6).distinct().sortedBy { if (isLinkLocal(it)) 1 else 0 }

    /**
     * What goes in an OkHttp URL. An IPv6 link-local address needs a zone, which URLs can't carry,
     * so it becomes a placeholder name that [LanDns] turns back into the address on Wi-Fi.
     */
    fun urlHost(host: String): String {
        val bytes = ipv6Bytes(host) ?: return host
        return V6_PREFIX + bytes.toHex() + V6_SUFFIX
    }

    /** The address a [urlHost] placeholder stands for, or null for any other name. */
    fun fromUrlHost(name: String): ByteArray? {
        if (!name.startsWith(V6_PREFIX) || !name.endsWith(V6_SUFFIX)) return null
        val hex = name.removePrefix(V6_PREFIX).removeSuffix(V6_SUFFIX)
        if (hex.length != 32) return null
        return runCatching { ByteArray(16) { hex.substring(it * 2, it * 2 + 2).toInt(16).toByte() } }.getOrNull()
    }
}

/**
 * The phone's Wi-Fi network, for pinning ClipSync's local connections to it: some phones move
 * traffic to mobile data while Wi-Fi still shows as connected, and LAN traffic must never go there.
 */
class LanNetwork(context: Context) {
    private val cm = context.applicationContext.getSystemService(ConnectivityManager::class.java)

    /** The Wi-Fi network the phone is a client of, or null (no Wi-Fi, or the phone hosts a hotspot). */
    @Suppress("DEPRECATION") // allNetworks: there's no other synchronous way to list networks
    fun wifi(): Network? {
        val caps = { n: Network -> cm.getNetworkCapabilities(n) }
        cm.activeNetwork?.takeIf { caps(it)?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true }?.let { return it }
        return cm.allNetworks.firstOrNull { n ->
            caps(n)?.let { it.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) && !it.hasTransport(NetworkCapabilities.TRANSPORT_VPN) } == true
        }
    }

    fun vpnActive(): Boolean =
        cm.activeNetwork?.let { cm.getNetworkCapabilities(it)?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) } == true

    /** The Wi-Fi interface ("wlan0"), for the zone of a link-local IPv6 address. */
    fun wifiInterface(): NetworkInterface? {
        val name = wifi()?.let { cm.getLinkProperties(it)?.interfaceName }
        return name?.let { runCatching { NetworkInterface.getByName(it) }.getOrNull() }
            ?: runCatching { NetworkInterface.getByName("wlan0") }.getOrNull()
    }

    /**
     * Sockets bound to Wi-Fi when the phone is on Wi-Fi. Not while a VPN is on (binding past it
     * may be refused; the VPN decides about local traffic) and not without Wi-Fi (e.g. the phone
     * hosts a hotspot the Mac joined): then the system picks, as before.
     */
    val socketFactory: SocketFactory = object : SocketFactory() {
        private fun pick(): SocketFactory =
            (if (vpnActive()) null else wifi()?.socketFactory) ?: getDefault()

        override fun createSocket(): Socket = pick().createSocket()
        override fun createSocket(host: String, port: Int): Socket = pick().createSocket(host, port)
        override fun createSocket(host: String, port: Int, localHost: InetAddress, localPort: Int): Socket =
            pick().createSocket(host, port, localHost, localPort)
        override fun createSocket(host: InetAddress, port: Int): Socket = pick().createSocket(host, port)
        override fun createSocket(address: InetAddress, port: Int, localAddress: InetAddress, localPort: Int): Socket =
            pick().createSocket(address, port, localAddress, localPort)
    }

    /** Resolves [LanAddress.urlHost] placeholders, adding the Wi-Fi zone to link-local addresses. */
    val dns: Dns = Dns { hostname ->
        val bytes = LanAddress.fromUrlHost(hostname) ?: return@Dns Dns.SYSTEM.lookup(hostname)
        val linkLocal = bytes[0] == 0xfe.toByte() && (bytes[1].toInt() and 0xc0) == 0x80
        if (!linkLocal) return@Dns listOf(InetAddress.getByAddress(bytes))
        val nif = wifiInterface() ?: throw UnknownHostException("no Wi-Fi interface for a link-local address")
        listOf(Inet6Address.getByAddress(null, bytes, nif))
    }

    /** Why connecting failed, in plain words. [errors] are the failures of every address tried. */
    fun explain(errors: List<Throwable>, macName: String): String = ConnectFailure.explain(
        errors, onWifi = wifi() != null, vpn = vpnActive(), macName = macName,
    )
}

/** Turns connection failures into a sentence for people. Pure, so it's unit-tested. */
object ConnectFailure {
    enum class Kind { NO_ROUTE, REFUSED, TIMEOUT, NO_NETWORK, OTHER }

    fun kind(t: Throwable): Kind {
        var e: Throwable? = t
        while (e != null) {
            val m = e.message.orEmpty()
            when {
                e is NoRouteToHostException || "EHOSTUNREACH" in m || "No route to host" in m -> return Kind.NO_ROUTE
                "ECONNREFUSED" in m || "Connection refused" in m -> return Kind.REFUSED
                e is SocketTimeoutException || "ETIMEDOUT" in m || "timed out" in m -> return Kind.TIMEOUT
                "ENETUNREACH" in m || "Network is unreachable" in m || e is UnknownHostException -> return Kind.NO_NETWORK
                e is ConnectException -> Unit // look at the cause for the specific errno
            }
            e = e.cause
        }
        return Kind.OTHER
    }

    fun explain(errors: List<Throwable>, onWifi: Boolean, vpn: Boolean, macName: String): String {
        val kinds = errors.map(::kind).toSet()
        return when {
            !onWifi -> "Your phone isn't on Wi-Fi. Connect it to the same Wi-Fi as $macName."
            vpn -> "A VPN is on on this phone, and it can keep your phone from reaching $macName. Turn the VPN off, or allow local network access in it, then try again."
            // Every address answered with "no route": the Wi-Fi isn't letting the two devices talk.
            kinds.isNotEmpty() && kinds.all { it == Kind.NO_ROUTE || it == Kind.NO_NETWORK } ->
                "Your phone can't reach $macName on this Wi-Fi, even though both are connected. Some routers keep devices apart (a guest network, or a setting called \"AP isolation\" or \"client isolation\"). Use your main Wi-Fi, or turn that setting off."
            Kind.REFUSED in kinds && Kind.TIMEOUT !in kinds && Kind.NO_ROUTE !in kinds ->
                "$macName is on the network, but ClipSync on it didn't answer. Make sure ClipSync is running on $macName."
            Kind.TIMEOUT in kinds -> "$macName didn't answer. Make sure it's awake, ClipSync is running on it, and both are on the same Wi-Fi."
            else -> "Couldn't reach $macName. Make sure both devices are on the same Wi-Fi."
        }
    }
}

/** Resolved addresses → (IPv4 literals, IPv6 literals best first). */
internal fun List<InetAddress>.split(): Pair<List<String>, List<String>> =
    filterIsInstance<Inet4Address>().mapNotNull { it.hostAddress } to
        LanAddress.orderIpv6(filterIsInstance<Inet6Address>().map { LanAddress.canonical(it.address) })

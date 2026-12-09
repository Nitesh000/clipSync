package dev.clipsync.core

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.ConnectException
import java.net.InetAddress
import java.net.SocketTimeoutException

class LanTest {
    @Test
    fun normalizesAndFormatsBothFamilies() {
        assertEquals("fe80::141f:e0e8:48fe:ffd9", LanAddress.normalize("[fe80::141f:e0e8:48fe:ffd9%wlan0]"))
        assertEquals("fe80::1", LanAddress.normalize("FE80:0:0:0:0:0:0:1"))
        assertEquals("192.168.1.6", LanAddress.normalize(" 192.168.1.6 "))
        assertEquals("[fe80::1]:57889", LanAddress.format("fe80::1", 57889))
        assertEquals("192.168.1.6:57889", LanAddress.format("192.168.1.6", 57889))
    }

    @Test
    fun writesIpv6InTheStandardShortForm() {
        fun c(t: String) = LanAddress.canonical(InetAddress.getByName(t).address)
        assertEquals("fe80::1", c("fe80:0:0:0:0:0:0:1"))
        assertEquals("2001:db8::1:0:0:1", c("2001:db8:0:0:1:0:0:1")) // first of two equal runs
        assertEquals("2001:db8:0:1:1:1:1:1", c("2001:db8:0:1:1:1:1:1")) // a lone zero stays
        assertEquals("::", c("::"))
        assertEquals("::1", c("::1"))
        assertEquals("fe80::", c("fe80::"))
    }

    @Test
    fun parsesTypedAddresses() {
        assertEquals("192.168.1.6" to 57889, LanAddress.parseHostPort("192.168.1.6:57889"))
        assertEquals("192.168.1.6" to null, LanAddress.parseHostPort("192.168.1.6"))
        assertEquals("fe80::1" to 57889, LanAddress.parseHostPort("[fe80::1%en0]:57889"))
        assertEquals("fe80::1" to null, LanAddress.parseHostPort("fe80::1"))
        assertNull(LanAddress.parseHostPort("  "))
    }

    @Test
    fun ipv6TravelsThroughAUrlSafePlaceholder() {
        val host = "fe80::141f:e0e8:48fe:ffd9"
        val placeholder = LanAddress.urlHost(host)
        assertTrue(placeholder.matches(Regex("[a-z0-9.-]+")))
        assertArrayEquals(InetAddress.getByName(host).address, LanAddress.fromUrlHost(placeholder))
        // IPv4 and names pass through; other names aren't mistaken for placeholders.
        assertEquals("192.168.1.6", LanAddress.urlHost("192.168.1.6"))
        assertNull(LanAddress.fromUrlHost("example.com"))
        assertNull(LanAddress.fromUrlHost("v6-zz.clipsync.invalid"))
    }

    @Test
    fun linkLocalGoesAfterGlobal() {
        assertTrue(LanAddress.isLinkLocal("fe80::1"))
        assertFalse(LanAddress.isLinkLocal("fd00::1"))
        assertFalse(LanAddress.isLinkLocal("192.168.1.6"))
        assertEquals(listOf("2001:db8::1", "fd00::1", "fe80::1"), LanAddress.orderIpv6(listOf("fe80::1", "2001:db8::1", "fd00::1", "fe80::1")))
    }

    @Test
    fun pairingLinkCarriesIpv6() {
        val k = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" // 32 zero bytes, base64url without padding
        val link = PairLink.parse("clipsync://pair?v=1&id=mac&n=Y%C3%BAu&k=$k&h=192.168.1.6&p=57889&h6=fe80%3A%3A141f%3Ae0e8%3A48fe%3Affd9")!!
        assertEquals("192.168.1.6", link.host)
        assertEquals(57889, link.port)
        assertEquals("fe80::141f:e0e8:48fe:ffd9", link.host6)
        // Older Macs: no h6. Junk h6 is ignored.
        assertNull(PairLink.parse("clipsync://pair?v=1&id=mac&n=M&k=$k&h=192.168.1.6&p=57889")!!.host6)
        assertNull(PairLink.parse("clipsync://pair?v=1&id=mac&n=M&k=$k&h6=nonsense")!!.host6)
    }

    @Test
    fun explainsFailuresInPlainWords() {
        val noRoute = ConnectException("failed to connect to /192.168.1.6 (port 57889) after 5000ms: isConnected failed: EHOSTUNREACH (No route to host)")
        val refused = ConnectException("failed to connect: ECONNREFUSED (Connection refused)")
        val timeout = SocketTimeoutException("failed to connect to /192.168.1.6 (port 57889) after 5000ms")
        assertEquals(ConnectFailure.Kind.NO_ROUTE, ConnectFailure.kind(noRoute))
        assertEquals(ConnectFailure.Kind.REFUSED, ConnectFailure.kind(refused))
        assertEquals(ConnectFailure.Kind.TIMEOUT, ConnectFailure.kind(timeout))

        fun say(vararg e: Throwable, wifi: Boolean = true, vpn: Boolean = false) = ConnectFailure.explain(e.toList(), wifi, vpn, "Yúu")
        assertTrue("Wi-Fi" in say(noRoute, wifi = false))
        assertTrue("VPN" in say(noRoute, vpn = true))
        assertTrue("keep devices apart" in say(noRoute, noRoute))
        assertTrue("ClipSync is running" in say(refused))
        assertTrue("didn't answer" in say(timeout, noRoute))
    }
}

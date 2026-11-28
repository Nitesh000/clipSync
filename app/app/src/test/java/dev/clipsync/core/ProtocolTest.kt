package dev.clipsync.core

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Base64
import java.util.UUID

class ProtocolTest {
    private val key = ByteArray(32) { (it + 1).toByte() }
    private val k = Base64.getUrlEncoder().withoutPadding().encodeToString(key)

    @Test fun parsesPairLink() {
        val link = PairLink.parse("clipsync://pair?v=1&id=mac-123&n=Yuu%27s%20MacBook%20Pro&k=$k")
        assertNotNull(link)
        link!!
        assertEquals("mac-123", link.serverId)
        assertEquals("Yuu's MacBook Pro", link.name)
        assertArrayEquals(key, link.pairingKey)
        assertNull(link.host)
    }

    @Test fun parsesOptionalAddress() {
        val link = PairLink.parse("clipsync://pair?v=1&id=a&n=M&k=$k&h=192.168.1.5&p=52000")!!
        assertEquals("192.168.1.5", link.host)
        assertEquals(52000, link.port)
    }

    @Test fun percentEncodedPlusIsLiteral() {
        assertEquals("C++ Mac", PairLink.parse("clipsync://pair?v=1&id=a&n=C%2B%2B%20Mac&k=$k")!!.name)
    }

    @Test fun rejectsBadLinks() {
        assertNull(PairLink.parse("clipsync://pair?v=2&id=a&n=M&k=$k"))
        assertNull(PairLink.parse("clipsync://pair?v=1&n=M&k=$k"))
        assertNull(PairLink.parse("clipsync://pair?v=1&id=a&n=M&k=AAAA"))
        assertNull(PairLink.parse("https://pair?v=1&id=a&n=M&k=$k"))
        assertNull(PairLink.parse("not a link"))
    }

    @Test fun replayWindowRejectsDuplicatesAndForgetsOld() {
        val w = ReplayWindow(capacity = 3)
        assertTrue(w.add("a"))
        assertFalse(w.add("a"))
        assertTrue(w.add("b")); assertTrue(w.add("c")); assertTrue(w.add("d"))
        assertTrue(w.add("a")) // evicted, so accepted again
    }

    @Test fun clockSkew() {
        val now = 1_700_000_000_000L
        assertTrue(Protocol.withinClockSkew(now + 120_000, now))
        assertFalse(Protocol.withinClockSkew(now - 120_001, now))
    }

    @Test fun uuidIsRfc4122OrderOnTheWire() {
        val id = UUID.fromString("123e4567-e89b-12d3-a456-426614174000")
        val enc = Frame.encodeChunk(id, 0, ByteArray(0))
        assertEquals("123e4567e89b12d3a456426614174000", enc.copyOfRange(1, 17).toHex())
        assertEquals("123e4567-e89b-12d3-a456-426614174000", id.toString())
    }

    /**
     * Informational only: desktop SunJCE GCM is much slower than Android's Conscrypt/BoringSSL.
     * The real throughput check is the instrumented PipelineBenchmarkTest.
     */
    @Test fun sealThroughput() {
        val chunk = Frame.encodeChunk(UUID.randomUUID(), 0, ByteArray(64 * 1024))
        repeat(200) { Crypto.seal(key, chunk) } // warm up
        val n = 2000
        val t0 = System.nanoTime()
        repeat(n) { Crypto.seal(key, chunk) }
        val mbps = n * 64.0 / 1024 / ((System.nanoTime() - t0) / 1e9)
        println("AES-GCM seal: %.0f MB/s".format(mbps))
        assertTrue(mbps > 0)
    }
}

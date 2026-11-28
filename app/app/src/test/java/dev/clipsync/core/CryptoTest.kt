package dev.clipsync.core

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.util.UUID

class CryptoTest {
    private val key = ByteArray(32) { it.toByte() }
    private val nonce = ByteArray(12) { it.toByte() }
    private val plaintext =
        byteArrayOf(0x01) + """{"id":"m1","ns":"core","type":"ping","ts":1700000000000,"body":{}}""".toByteArray()
    private val vector = ("000102030405060708090a0b4679f472a1c7f839e070b5a793870b4fb9f4e45b821e7d501a139cf5" +
        "784b3a907179c09b8ded30ec078645dcbfb71808de6950bd6ae693ea13b548767c9ad7d48b41bb0a85a6f48b1867c0e195b3a94dbfd63b")
        .hexToBytes()

    @Test fun vectorIs95Bytes() = assertEquals(95, vector.size)

    @Test fun decryptsTestVector() {
        assertArrayEquals(plaintext, Crypto.open(key, vector))
    }

    @Test fun encryptsTestVectorWithFixedNonce() {
        assertEquals(vector.toHex(), Crypto.seal(key, plaintext, nonce).toHex())
    }

    @Test fun decodesTestVectorEnvelope() {
        val frame = Frame.decode(Crypto.open(key, vector)) as Frame.Message
        with(frame.envelope) {
            assertEquals("m1", id)
            assertEquals("core", ns)
            assertEquals("ping", type)
            assertEquals(1700000000000L, ts)
            assertEquals(0, body.length())
        }
    }

    @Test fun tamperedFrameFails() {
        val bad = vector.copyOf().also { it[20] = (it[20].toInt() xor 1).toByte() }
        try {
            Crypto.open(key, bad); fail()
        } catch (_: CryptoException) {
        }
    }

    @Test fun randomNonceRoundTrip() {
        val a = Crypto.seal(key, plaintext)
        val b = Crypto.seal(key, plaintext)
        assertTrue(!a.contentEquals(b))
        assertArrayEquals(plaintext, Crypto.open(key, a))
    }

    @Test fun chunkRoundTrip() {
        val id = UUID.fromString("00112233-4455-6677-8899-aabbccddeeff")
        val data = ByteArray(1000) { (it * 7).toByte() }
        val enc = Frame.encodeChunk(id, 0x01020304, data)
        assertEquals("02" + "00112233445566778899aabbccddeeff" + "01020304", enc.copyOfRange(0, 21).toHex())
        val dec = Frame.decode(enc) as Frame.Chunk
        assertEquals(id, dec.streamId)
        assertEquals(0x01020304, dec.seq)
        assertArrayEquals(data, dec.data)
    }

    @Test fun envelopeRoundTrip() {
        val env = Envelope.create("clipboard", "text", org.json.JSONObject().put("text", "héllo"))
        val dec = (Frame.decode(Frame.encode(Frame.Message(env))) as Frame.Message).envelope
        assertEquals(env.id, dec.id)
        assertEquals("héllo", dec.body.getString("text"))
    }
}

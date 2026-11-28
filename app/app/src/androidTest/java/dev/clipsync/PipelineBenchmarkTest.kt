package dev.clipsync

import android.util.Log
import androidx.test.ext.junit.runners.AndroidJUnit4
import dev.clipsync.core.Crypto
import dev.clipsync.core.Frame
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import java.security.MessageDigest
import java.util.UUID
import javax.crypto.Cipher

/**
 * Measures the per-byte CPU cost of the file pipeline on a real Android crypto provider:
 * SHA-256 + chunk framing + AES-256-GCM seal (sender) and open + SHA-256 (receiver).
 * Wi-Fi tops out around 100-150 MB/s, so anything well above that means the pipeline
 * is not the bottleneck.
 */
@RunWith(AndroidJUnit4::class)
class PipelineBenchmarkTest {
    private val key = ByteArray(32) { it.toByte() }

    @Test
    fun sendAndReceivePipelineIsFasterThanWifi() {
        Log.i(TAG, "AES/GCM provider: ${Cipher.getInstance("AES/GCM/NoPadding").provider.name}")
        val id = UUID.randomUUID()
        val block = ByteArray(1024 * 1024) { (it * 31).toByte() }
        val totalMb = 256
        val sealed = Crypto.seal(key, Frame.encodeChunk(id, 0, block, 0, 65536))

        fun sendPass(): Double {
            val sha = MessageDigest.getInstance("SHA-256")
            val t0 = System.nanoTime()
            var seq = 0
            repeat(totalMb) {
                sha.update(block)
                var off = 0
                while (off < block.size) {
                    Crypto.seal(key, Frame.encodeChunk(id, seq++, block, off, 65536))
                    off += 65536
                }
            }
            sha.digest()
            return totalMb / ((System.nanoTime() - t0) / 1e9)
        }

        fun receivePass(): Double {
            val sha = MessageDigest.getInstance("SHA-256")
            val t0 = System.nanoTime()
            repeat(totalMb * 16) {
                val chunk = Frame.decode(Crypto.open(key, sealed)) as Frame.Chunk
                sha.update(chunk.data)
            }
            sha.digest()
            return totalMb / ((System.nanoTime() - t0) / 1e9)
        }

        fun bench(name: String, mb: Int, body: () -> Unit) {
            body()
            val t0 = System.nanoTime()
            repeat(mb * 16) { body() }
            Log.i(TAG, "%s: %.0f MB/s".format(name, mb / ((System.nanoTime() - t0) / 1e9)))
        }
        val sha = MessageDigest.getInstance("SHA-256")
        Log.i(TAG, "SHA-256 provider: ${sha.provider.name}")
        val plain = Frame.encodeChunk(id, 0, block, 0, 65536)
        bench("sha256 64K", 128) { sha.update(block, 0, 65536) }
        bench("encodeChunk", 128) { Frame.encodeChunk(id, 0, block, 0, 65536) }
        bench("seal", 128) { Crypto.seal(key, plain) }
        bench("open", 128) { Crypto.open(key, sealed) }

        sendPass(); receivePass() // warm up
        val send = sendPass()
        val recv = receivePass()
        Log.i(TAG, "pipeline: send %.0f MB/s, receive %.0f MB/s".format(send, recv))
        println("pipeline: send %.0f MB/s, receive %.0f MB/s".format(send, recv))
        assertArrayEquals(block.copyOfRange(0, 65536), (Frame.decode(Crypto.open(key, sealed)) as Frame.Chunk).data)
        assertTrue("send pipeline too slow: $send MB/s", send > 200)
        assertTrue("receive pipeline too slow: $recv MB/s", recv > 200)
    }

    private companion object {
        const val TAG = "PipelineBenchmark"
    }
}

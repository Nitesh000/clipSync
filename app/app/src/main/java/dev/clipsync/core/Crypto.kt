package dev.clipsync.core

import java.security.GeneralSecurityException
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

class CryptoException(message: String, cause: Throwable? = null) : Exception(message, cause)

/**
 * Wire encryption (protocol v1):
 * frame = nonce(12) || AES-256-GCM(plaintext) || tag(16), no AAD.
 */
object Crypto {
    const val KEY_LEN = 32
    const val NONCE_LEN = 12
    const val TAG_LEN = 16
    private const val TRANSFORMATION = "AES/GCM/NoPadding"

    private val random = SecureRandom()

    // Cipher.getInstance is comparatively slow; reuse one instance per thread. A fresh nonce is
    // supplied on every init, so reuse is safe for GCM.
    private val ciphers = ThreadLocal.withInitial { Cipher.getInstance(TRANSFORMATION) }

    fun randomBytes(n: Int): ByteArray = ByteArray(n).also { random.nextBytes(it) }

    fun seal(key: ByteArray, plaintext: ByteArray, nonce: ByteArray = randomBytes(NONCE_LEN)): ByteArray {
        require(key.size == KEY_LEN) { "key must be 32 bytes" }
        require(nonce.size == NONCE_LEN) { "nonce must be 12 bytes" }
        val cipher = ciphers.get()!!
        cipher.init(Cipher.ENCRYPT_MODE, SecretKeySpec(key, "AES"), GCMParameterSpec(TAG_LEN * 8, nonce))
        val out = ByteArray(NONCE_LEN + cipher.getOutputSize(plaintext.size))
        System.arraycopy(nonce, 0, out, 0, NONCE_LEN)
        cipher.doFinal(plaintext, 0, plaintext.size, out, NONCE_LEN)
        return out
    }

    @Throws(CryptoException::class)
    fun open(key: ByteArray, frame: ByteArray): ByteArray {
        if (key.size != KEY_LEN) throw CryptoException("bad key length")
        if (frame.size < NONCE_LEN + TAG_LEN) throw CryptoException("frame too short")
        return try {
            val cipher = ciphers.get()!!
            cipher.init(
                Cipher.DECRYPT_MODE,
                SecretKeySpec(key, "AES"),
                GCMParameterSpec(TAG_LEN * 8, frame, 0, NONCE_LEN),
            )
            cipher.doFinal(frame, NONCE_LEN, frame.size - NONCE_LEN)
        } catch (e: GeneralSecurityException) {
            throw CryptoException("decrypt failed", e)
        }
    }
}

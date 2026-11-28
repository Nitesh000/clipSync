package dev.clipsync.core

import org.json.JSONObject
import java.nio.ByteBuffer
import java.util.UUID

/** JSON envelope carried by kind-0x01 frames. */
data class Envelope(
    val id: String,
    val ns: String,
    val type: String,
    val ts: Long,
    val body: JSONObject,
) {
    fun toJson(): String = JSONObject()
        .put("id", id)
        .put("ns", ns)
        .put("type", type)
        .put("ts", ts)
        .put("body", body)
        .toString()

    /** Short description safe for logs: never includes the body. */
    override fun toString(): String = "Envelope($ns.$type id=$id)"

    companion object {
        fun create(ns: String, type: String, body: JSONObject = JSONObject(), now: Long = System.currentTimeMillis()) =
            Envelope(UUID.randomUUID().toString(), ns, type, now, body)

        @Throws(FrameException::class)
        fun fromJson(json: String): Envelope = try {
            val o = JSONObject(json)
            Envelope(
                id = o.getString("id"),
                ns = o.getString("ns"),
                type = o.getString("type"),
                ts = o.getLong("ts"),
                body = o.optJSONObject("body") ?: JSONObject(),
            )
        } catch (e: Exception) {
            throw FrameException("bad envelope", e)
        }
    }
}

class FrameException(message: String, cause: Throwable? = null) : Exception(message, cause)

/** Decrypted plaintext of a WebSocket frame: kind(1) || payload. */
sealed class Frame {
    data class Message(val envelope: Envelope) : Frame()

    class Chunk(val streamId: UUID, val seq: Int, val data: ByteArray) : Frame() {
        override fun toString() = "Chunk($streamId #$seq ${data.size}B)"
    }

    companion object {
        const val KIND_MESSAGE: Byte = 0x01
        const val KIND_CHUNK: Byte = 0x02
        private const val CHUNK_HEADER = 1 + 16 + 4

        fun encode(frame: Frame): ByteArray = when (frame) {
            is Message -> {
                val json = frame.envelope.toJson().toByteArray(Charsets.UTF_8)
                ByteArray(1 + json.size).also {
                    it[0] = KIND_MESSAGE
                    System.arraycopy(json, 0, it, 1, json.size)
                }
            }
            is Chunk -> encodeChunk(frame.streamId, frame.seq, frame.data)
        }

        fun encodeChunk(streamId: UUID, seq: Int, data: ByteArray, offset: Int = 0, length: Int = data.size): ByteArray {
            val buf = ByteBuffer.allocate(CHUNK_HEADER + length) // big-endian by default
            buf.put(KIND_CHUNK)
            buf.putLong(streamId.mostSignificantBits)
            buf.putLong(streamId.leastSignificantBits)
            buf.putInt(seq)
            buf.put(data, offset, length)
            return buf.array()
        }

        @Throws(FrameException::class)
        fun decode(plaintext: ByteArray): Frame {
            if (plaintext.isEmpty()) throw FrameException("empty frame")
            return when (plaintext[0]) {
                KIND_MESSAGE -> Message(Envelope.fromJson(String(plaintext, 1, plaintext.size - 1, Charsets.UTF_8)))
                KIND_CHUNK -> {
                    if (plaintext.size < CHUNK_HEADER) throw FrameException("chunk too short")
                    val buf = ByteBuffer.wrap(plaintext)
                    buf.get()
                    val id = UUID(buf.long, buf.long)
                    val seq = buf.int
                    Chunk(id, seq, plaintext.copyOfRange(CHUNK_HEADER, plaintext.size))
                }
                else -> throw FrameException("unknown kind ${plaintext[0]}")
            }
        }
    }
}

fun ByteArray.toHex(): String = joinToString("") { "%02x".format(it) }

fun String.hexToBytes(): ByteArray {
    require(length % 2 == 0)
    return ByteArray(length / 2) { substring(it * 2, it * 2 + 2).toInt(16).toByte() }
}

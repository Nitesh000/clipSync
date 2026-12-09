package dev.clipsync.plugins.files

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.nio.file.Files
import java.util.UUID

class ResumeTest {
    private val uri = "content://com.android.externalstorage.documents/tree/primary%3ADCIM/document/primary%3ADCIM%2Fa.jpg"

    @Test
    fun fileKeyIsStableAndChangesWithTheContent() {
        val key = ResumeKeys.forFile(uri, 1000, 1_700_000_000_000)!!
        assertEquals(32, key.length)
        assertEquals(key, ResumeKeys.valid(key))
        assertEquals(key, ResumeKeys.forFile(uri, 1000, 1_700_000_000_000))
        assertNotEquals(key, ResumeKeys.forFile(uri, 1001, 1_700_000_000_000))
        assertNotEquals(key, ResumeKeys.forFile(uri, 1000, 1_700_000_000_001))
        assertNotEquals(key, ResumeKeys.forFile("$uri2", 1000, 1_700_000_000_000))
    }

    private val uri2 get() = uri.replace("a.jpg", "b.jpg")

    @Test
    fun noTrustworthyTimeMeansNotResumable() {
        assertNull(ResumeKeys.forFile(uri, 1000, null))
        assertNull(ResumeKeys.forFile(uri, 1000, 0))
        assertNull(ResumeKeys.forBatch(listOf(ResumeKeys.forFile(uri, 1, 5), null)))
        assertNull(ResumeKeys.forBatch(emptyList()))
    }

    @Test
    fun batchKeyFollowsTheSelectionInOrder() {
        val a = ResumeKeys.forFile(uri, 1, 5)
        val b = ResumeKeys.forFile(uri2, 2, 5)
        val key = ResumeKeys.forBatch(listOf(a, b))!!
        assertEquals(key, ResumeKeys.forBatch(listOf(a, b)))
        assertNotEquals(key, ResumeKeys.forBatch(listOf(b, a)))
    }

    @Test
    fun rejectsMalformedKeys() {
        assertNull(ResumeKeys.valid(null))
        assertNull(ResumeKeys.valid("short"))
        assertNull(ResumeKeys.valid("UPPERCASE-NOT-ALLOWED-1234"))
        assertNull(ResumeKeys.valid("../../etc/passwd/../../../x"))
        assertNull(ResumeKeys.valid("a".repeat(129)))
        assertEquals("a".repeat(128), ResumeKeys.valid("a".repeat(128)))
    }

    @Test
    fun batchKeyTravelsOnTheWireAndIsOptional() {
        val key = "0123456789abcdef0123456789abcdef"
        val b = Batch(UUID.randomUUID(), "Photos", 3, 30, key)
        assertEquals(b, Batch.parse(b.toJson()))
        val noKey = Batch(UUID.randomUUID(), "Photos", 3, 30)
        assertNull(Batch.parse(noKey.toJson())!!.key)
        // A malformed key is dropped, not trusted.
        assertNull(Batch.parse(noKey.toJson().put("key", "NOPE"))!!.key)
        assertTrue(!JSONObject(noKey.toJson().toString()).has("key"))
    }

    @Test
    fun storeKeepsPartialsPerPeerAndSurvivesARestart() {
        val file = tempFile()
        var clock = 1_000L
        val store = ResumeStore(file) { clock }
        store.putPartial("mac-1", "k1", "content://media/external/downloads/7", 500)
        assertNotNull(store.partial("mac-1", "k1"))
        assertNull(store.partial("mac-2", "k1")) // another peer can't continue it

        val reloaded = ResumeStore(file) { clock }
        assertEquals("content://media/external/downloads/7", reloaded.partial("mac-1", "k1")!!.uri)
        assertEquals(500, reloaded.partial("mac-1", "k1")!!.size)
        reloaded.removePartial("mac-1", "k1")
        assertNull(ResumeStore(file) { clock }.partial("mac-1", "k1"))
    }

    @Test
    fun storeKeepsBatchNotes() {
        val file = tempFile()
        val store = ResumeStore(file) { 1_000L }
        store.putFolder("mac-1", "bk", "Photos", "Photos (1)")
        store.putFinished("mac-1", "bk", "k1", ResumeStore.Finished("content://x/1", "Photos/a.jpg", 10, "ab"))
        val note = ResumeStore(file) { 1_000L }.batch("mac-1", "bk")!!
        assertEquals("Photos (1)", note.folders["Photos"])
        assertEquals("Photos/a.jpg", note.files["k1"]!!.path)
        store.forgetFinished("mac-1", "bk", "k1")
        assertNull(store.batch("mac-1", "bk")!!.files["k1"])
        store.removeBatch("mac-1", "bk")
        assertNull(store.batch("mac-1", "bk"))
    }

    @Test
    fun anythingUntouchedForADayIsDropped() {
        var clock = 0L
        val store = ResumeStore(tempFile()) { clock }
        store.putPartial("mac-1", "old", "content://x/old", 1)
        store.putFolder("mac-1", "oldBatch", "A", "A")
        clock = ResumeStore.MAX_AGE_MS - 1
        store.putPartial("mac-1", "fresh", "content://x/fresh", 1)
        clock = ResumeStore.MAX_AGE_MS + 1
        assertEquals(listOf("content://x/old"), store.expire()) // its file gets deleted by the caller
        assertNull(store.partial("mac-1", "old"))
        assertNull(store.batch("mac-1", "oldBatch"))
        assertNotNull(store.partial("mac-1", "fresh"))
    }

    @Test
    fun aBrokenFileStartsEmpty() {
        val file = tempFile().apply { writeText("{not json") }
        assertNull(ResumeStore(file).partial("mac-1", "k1"))
    }

    private fun tempFile(): File = File(Files.createTempDirectory("resume").toFile(), "resume.json")
}

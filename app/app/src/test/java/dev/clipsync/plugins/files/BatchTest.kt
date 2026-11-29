package dev.clipsync.plugins.files

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import java.util.UUID

class BatchTest {
    @Test
    fun foldersDropTheFileNameAndKeepTheTree() {
        assertEquals(listOf("Photos", "2024"), BatchPaths.folders("Photos/2024/IMG_1.jpg"))
        assertEquals(emptyList<String>(), BatchPaths.folders("IMG_1.jpg"))
        assertEquals(emptyList<String>(), BatchPaths.folders(null))
        assertEquals(emptyList<String>(), BatchPaths.folders(""))
    }

    @Test
    fun foldersCannotEscapeTheDownloadFolder() {
        assertEquals(listOf("etc"), BatchPaths.folders("../../etc/passwd"))
        assertEquals(listOf("a", "b"), BatchPaths.folders("/a/./b//x.txt"))
        assertEquals(listOf("a", "b"), BatchPaths.folders("a\\b\\x.txt"))
        // Hidden-looking components lose their leading dots instead of becoming hidden folders.
        assertEquals(listOf("ssh"), BatchPaths.folders(".ssh/id"))
        // Characters that aren't allowed in names are removed.
        assertEquals(listOf("ab"), BatchPaths.folders("a:b?/x"))
    }

    @Test
    fun foldersStopAtSixteenLevels() {
        val deep = (1..20).joinToString("/") { "d$it" } + "/file.txt"
        val folders = BatchPaths.folders(deep)
        assertEquals(BatchPaths.MAX_DEPTH, folders.size)
        assertEquals("d16", folders.last())
    }

    @Test
    fun uniqueAddsANumberOnlyWhenNeeded() {
        assertEquals("Photos", BatchPaths.unique("Photos") { false })
        val taken = setOf("Photos", "Photos (1)")
        assertEquals("Photos (2)", BatchPaths.unique("Photos") { it in taken })
    }

    @Test
    fun parsesTheBatchObject() {
        val id = UUID.randomUUID()
        val b = Batch.parse(JSONObject().put("id", id.toString()).put("name", "Photos").put("files", 120).put("bytes", 1_200_000_000L))
        assertEquals(Batch(id, "Photos", 120, 1_200_000_000L), b)
        // Round trip.
        assertEquals(b, Batch.parse(b!!.toJson()))
    }

    @Test
    fun rejectsBrokenBatches() {
        assertNull(Batch.parse(null))
        assertNull(Batch.parse(JSONObject().put("id", "nope").put("files", 1).put("bytes", 1)))
        assertNull(Batch.parse(JSONObject().put("id", UUID.randomUUID().toString()).put("files", 0).put("bytes", 1)))
        val unnamed = Batch.parse(JSONObject().put("id", UUID.randomUUID().toString()).put("name", "../").put("files", 2).put("bytes", 0))
        assertEquals("Files", unnamed?.name)
    }

    @Test
    fun sharedFolderKeepsItsTreeBelowTheCommonFolder() {
        val tree = BatchPaths.sharedTree(
            listOf(
                listOf("root", "storage", "emulated", "0", "DCIM", "Trip"),
                listOf("root", "storage", "emulated", "0", "DCIM", "Trip", "Day 2"),
                listOf("root", "storage", "emulated", "0", "DCIM", "Trip", "Day 2", "raw"),
            ),
        )!!
        assertEquals("Trip", tree.root)
        assertEquals("Trip/a.jpg", tree.path(0, "a.jpg"))
        assertEquals("Trip/Day 2/b.jpg", tree.path(1, "b.jpg"))
        assertEquals("Trip/Day 2/raw/c.dng", tree.path(2, "c.dng"))
    }

    @Test
    fun sharedFilesStayLooseUnlessTheyClearlyCameFromAFolderTree() {
        // All in one folder: a Gallery selection, sent loose.
        assertNull(BatchPaths.sharedTree(listOf(listOf("DCIM", "Camera"), listOf("DCIM", "Camera"))))
        // One file whose folder is unknown.
        assertNull(BatchPaths.sharedTree(listOf(listOf("DCIM", "Trip"), null)))
        // Nothing in common, or only a storage root in common.
        assertNull(BatchPaths.sharedTree(listOf(listOf("DCIM"), listOf("Download"))))
        assertNull(BatchPaths.sharedTree(listOf(listOf("storage", "emulated", "0", "DCIM"), listOf("storage", "emulated", "0", "Download"))))
        // A single file is never a tree.
        assertNull(BatchPaths.sharedTree(listOf(listOf("DCIM", "Trip"))))
    }

    @Test
    fun itemsLabel() {
        assertEquals("1 item", BatchPaths.itemsLabel(1))
        assertEquals("3 items", BatchPaths.itemsLabel(3))
    }
}

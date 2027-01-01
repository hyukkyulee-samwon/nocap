package com.nocap.mobile

import com.nocap.mobile.ui.KoAsrModel
import java.io.File
import java.net.URL
import java.security.MessageDigest
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class KoAsrModelTest {
    @get:Rule val temp = TemporaryFolder()
    private val content = ByteArray(300_000) { it.toByte() }
    private val checksum = MessageDigest.getInstance("SHA-256").digest(content)
        .joinToString("") { "%02x".format(it) }

    @Test fun redirectsStayOnHuggingFaceHttps() {
        assertTrue(KoAsrModel.trustedSource(URL("https://huggingface.co/model")))
        assertTrue(KoAsrModel.trustedSource(URL("https://us.aws.cdn.hf.co/model")))
        assertFalse(KoAsrModel.trustedSource(URL("http://huggingface.co/model")))
        assertFalse(KoAsrModel.trustedSource(URL("https://huggingface.co.example.org/model")))
        assertFalse(KoAsrModel.trustedSource(URL("https://examplehf.co/model")))
        assertFalse(KoAsrModel.trustedSource(URL("https://example.org@huggingface.co/model")))
    }

    @Test fun verifiedDownloadReplacesPreviousOnlyAfterFinalChunk() = runBlocking {
        val destination = temp.newFile("model").apply { writeText("old") }
        val stale = temp.newFile("model.part").apply { writeText("partial") }
        val progress = mutableListOf<Int>()
        assertTrue(KoAsrModel.install(content.inputStream(), destination, content.size.toLong(), checksum) {
            if (it < 100) assertEquals("old", destination.readText())
            else assertTrue(destination.readBytes().contentEquals(content))
            progress += it
        })
        assertFalse(stale.exists())
        assertEquals(100, progress.last())
        assertTrue(progress.zipWithNext().all { (before, after) -> before < after })
    }

    @Test fun partialCorruptAndOversizedFilesAreNeverPublished() = runBlocking {
        val destination = temp.newFile("model").apply { writeText("old") }
        for (size in listOf(content.size - 1, content.size, content.size + 1)) {
            assertFalse(KoAsrModel.install(ByteArray(size).inputStream(), destination, content.size.toLong(), checksum) {
                assertTrue(it < 100)
            })
            assertEquals("old", destination.readText())
            assertFalse(File(temp.root, "model.part").exists())
        }
    }

    @Test fun cancellationCleansPartialAndPreservesPrevious() = runBlocking {
        val destination = temp.newFile("model").apply { writeText("old") }
        val result = runCatching {
            KoAsrModel.install(content.inputStream(), destination, content.size.toLong(), checksum) {
                throw CancellationException("cancelled by user")
            }
        }
        assertTrue(result.exceptionOrNull() is CancellationException)
        assertEquals("old", destination.readText())
        assertFalse(File(temp.root, "model.part").exists())
    }
}

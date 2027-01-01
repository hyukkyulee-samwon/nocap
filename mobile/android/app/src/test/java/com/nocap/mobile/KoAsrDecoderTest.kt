package com.nocap.mobile

import com.nocap.mobile.ui.KoAsrSession
import java.io.File
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test

class KoAsrDecoderTest {
    @Test fun warmAndRecordShareOneHandleAndReleaseIsIdempotent() = runBlocking {
        val opens = AtomicInteger()
        val closes = mutableListOf<Long>()
        val session = KoAsrSession({ opens.incrementAndGet().toLong() }, { id, _ -> "ok-$id" }, { closes.add(it) })
        val file = File("sample.gguf")
        assertTrue(List(8) { async(Dispatchers.IO) { session.prepare(file) } }.awaitAll().all { it })
        assertEquals(1, opens.get())
        assertEquals("ok-1", session.decode(floatArrayOf(0.2f)))
        session.release()
        session.release()
        assertEquals(listOf(1L), closes)
        assertNull(session.decode(floatArrayOf(0.2f)))
        assertTrue(session.prepare(file))
        assertEquals("ok-2", session.decode(floatArrayOf(0.2f)))
    }

    @Test fun failedVerificationDoesNotCacheSuccessOrCallNativeCode() = runBlocking {
        var valid = false
        val session = KoAsrSession({ if (valid) 7L else 0L }, { _, _ -> error("unexpected decode") }, { fail() })
        val file = File("sample.gguf")
        assertFalse(session.prepare(file))
        assertNull(session.decode(floatArrayOf(0.2f)))
        session.release()
        valid = true
        assertTrue(session.prepare(file))
        assertNull(session.decode(floatArrayOf()))
    }
}

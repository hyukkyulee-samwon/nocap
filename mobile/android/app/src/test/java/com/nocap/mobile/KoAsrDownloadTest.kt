package com.nocap.mobile

import com.nocap.mobile.ui.KoAsrDownload
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.yield
import org.junit.Assert.*
import org.junit.Test

class KoAsrDownloadTest {
    @Test fun waitsForConsentAndCoalescesRepeatedTaps() = runBlocking {
        val done = CompletableDeferred<Boolean>()
        var starts = 0
        val download = KoAsrDownload(this) { update ->
            starts++
            update(53)
            done.await()
        }
        assertEquals(0, starts)
        download.start()
        download.start()
        assertEquals(53, download.progress)
        assertFalse(download.completed)
        done.complete(true)
        yield()
        assertTrue(download.completed)
        assertNull(download.progress)
        download.start()
        assertEquals(1, starts)
    }

    @Test fun cancellationAndFailureAllowRetryWithoutReportingSuccess() = runBlocking {
        var starts = 0
        val download = KoAsrDownload(this) {
            when (++starts) {
                1 -> awaitCancellation()
                2 -> false
                else -> true
            }
        }
        download.start()
        download.cancel()
        yield()
        assertFalse(download.stopping)
        assertFalse(download.failed)
        assertFalse(download.completed)
        assertNull(download.progress)
        download.start()
        assertTrue(download.failed)
        assertFalse(download.completed)
        download.start()
        assertTrue(download.completed)
        assertFalse(download.failed)
    }
}

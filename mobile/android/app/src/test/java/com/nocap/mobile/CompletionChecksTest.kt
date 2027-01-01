package com.nocap.mobile

import com.nocap.mobile.ui.checksPassed
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test

class CompletionChecksTest {
    @Test fun requiresFinalStatusAndAllSelectedChecks() {
        val data = Json.parseToJsonElement("""{"ready":true,"checks":{"test":{"status":"passed"},"build":{"status":"stale"}}}""").jsonObject
        assertTrue(data.checksPassed(listOf("test")))
        assertFalse(data.checksPassed(emptyList()))
        assertFalse(data.checksPassed(listOf("test", "build")))
        assertFalse(data.checksPassed(listOf("check")))
        assertFalse(JsonObject(data - "ready").checksPassed(listOf("test")))
    }
}

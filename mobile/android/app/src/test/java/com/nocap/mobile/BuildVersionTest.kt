package com.nocap.mobile

import com.nocap.mobile.ui.isBetaVersion
import com.nocap.mobile.ui.versionLabel
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class BuildVersionTest {
    @Test fun labelsTheInstalledAppAndOnlyShowsBetaForBetaVersions() {
        assertEquals("nocap v${BuildConfig.VERSION_NAME}", versionLabel)
        assertTrue(isBetaVersion("0.9.35-beta.1"))
        assertTrue(isBetaVersion("1.9.35-beta.2+build.10"))
        assertFalse(isBetaVersion("1.9.34"))
        assertTrue(isBetaVersion("0.0.20"))
        assertFalse(isBetaVersion("1.0.0"))
        assertFalse(isBetaVersion("1.9.35+test-beta.1"))
        assertFalse(isBetaVersion("1.9.35-rc.1"))
    }
}

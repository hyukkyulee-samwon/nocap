package com.nocap.mobile.ui

import com.nocap.mobile.BuildConfig

/** Everything before 1.0 is a beta. */
internal fun isBetaVersion(version: String): Boolean =
    version.startsWith("0.") || version.substringBefore('+').substringAfter('-', "").substringBefore('.') == "beta"

internal val betaBuild = isBetaVersion(BuildConfig.VERSION_NAME)
internal val versionLabel = "nocap v${BuildConfig.VERSION_NAME}"

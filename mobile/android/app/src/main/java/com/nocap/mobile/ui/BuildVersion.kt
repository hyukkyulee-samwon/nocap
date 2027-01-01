package com.nocap.mobile.ui

import com.nocap.mobile.BuildConfig

internal fun isBetaVersion(version: String): Boolean =
    version.substringBefore('+').substringAfter('-', "").substringBefore('.') == "beta"

internal val betaBuild = isBetaVersion(BuildConfig.VERSION_NAME)
internal val versionLabel = "nocap v${BuildConfig.VERSION_NAME}"

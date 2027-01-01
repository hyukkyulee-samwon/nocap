package com.nocap.mobile.ui

import android.content.Context
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.net.URL
import java.nio.file.Files
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import java.nio.file.StandardCopyOption.REPLACE_EXISTING
import java.nio.file.StandardOpenOption.CREATE_NEW
import java.security.MessageDigest
import javax.net.ssl.HttpsURLConnection
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** Optional, local-only weights. Keep these pins in sync with macos/koasr/install-model.sh. */
internal object KoAsrModel {
    private const val NAME = "koasr-nano-450m-v5.1.3-Q8_0.gguf"
    private const val REVISION = "f052263e538c844f503483e1acc9aaec262c75d9"
    private const val SHA256 = "6d622caeccf1562ae0ba5a58f62c0210abed43f0be16b093015fbf25ab18c93d"
    private const val BYTES = 527797280L
    private const val SOURCE = "https://huggingface.co/minpeter/koasr-nano-450m-gguf/resolve/$REVISION/$NAME"
    private val installing = Mutex()

    fun file(context: Context) = File(context.noBackupFilesDir, "koasr/$NAME")

    // Fast metadata check for the UI. The decoder verifies contents on its worker before opening.
    fun installed(context: Context) = file(context).let { it.isFile && it.length() == BYTES }

    private fun MessageDigest.hex() = digest().joinToString("") { "%02x".format(it) }

    fun verify(file: File): Boolean {
        if (!file.isFile || file.length() != BYTES) return false
        return try {
            val digest = MessageDigest.getInstance("SHA-256")
            file.inputStream().use { input ->
                val buffer = ByteArray(1024 * 1024)
                while (true) {
                    val read = input.read(buffer)
                    if (read == -1) break
                    digest.update(buffer, 0, read)
                }
            }
            digest.hex() == SHA256
        } catch (_: IOException) {
            false
        }
    }

    /** Only called after explicit opt-in. No session, account or device data is needed. */
    suspend fun download(context: Context, onProgress: (Int) -> Unit = {}): Boolean =
        withContext(Dispatchers.IO) {
            installing.withLock {
                val destination = file(context)
                if (verify(destination)) return@withLock true
                currentCoroutineContext().ensureActive()
                try {
                    val directory = destination.parentFile ?: return@withLock false
                    if (!directory.isDirectory && !directory.mkdirs()) return@withLock false
                    fetch(destination) { percent ->
                        withContext(Dispatchers.Main.immediate) { onProgress(percent) }
                    }
                } catch (_: IOException) {
                    false
                } catch (_: SecurityException) {
                    false
                }
            }
        }

    internal fun trustedSource(url: URL): Boolean =
        url.protocol == "https" && url.userInfo == null && (url.port == -1 || url.port == 443) &&
            (url.host == "huggingface.co" || url.host.endsWith(".huggingface.co") || url.host.endsWith(".hf.co"))

    private suspend fun fetch(destination: File, progress: suspend (Int) -> Unit): Boolean {
        var url = URL(SOURCE)
        repeat(6) {
            currentCoroutineContext().ensureActive()
            if (!trustedSource(url)) return false
            val connection = url.openConnection() as HttpsURLConnection
            try {
                connection.instanceFollowRedirects = false
                connection.useCaches = false
                connection.connectTimeout = 20_000
                connection.readTimeout = 20_000
                connection.setRequestProperty("Accept-Encoding", "identity")
                when (connection.responseCode) {
                    301, 302, 303, 307, 308 ->
                        url = URL(url, connection.getHeaderField("Location") ?: return false)
                    200 -> {
                        val size = connection.contentLengthLong
                        if (size != -1L && size != BYTES) return false
                        return connection.inputStream.use { install(it, destination, BYTES, SHA256, progress) }
                    }
                    else -> return false
                }
            } finally {
                connection.disconnect()
            }
        }
        return false
    }

    /** A partial or corrupt file is never visible to the decoder, even during replacement. */
    internal suspend fun install(
        input: InputStream,
        destination: File,
        bytes: Long,
        sha256: String,
        progress: suspend (Int) -> Unit,
    ): Boolean {
        val temp = destination.resolveSibling(destination.name + ".part").toPath()
        Files.deleteIfExists(temp) // Reclaim a previous interrupted download after a process kill.
        try {
            val digest = MessageDigest.getInstance("SHA-256")
            val buffer = ByteArray(128 * 1024)
            var received = 0L
            var lastPercent = 0
            Files.newOutputStream(temp, CREATE_NEW).use { output ->
                while (true) {
                    currentCoroutineContext().ensureActive()
                    val read = input.read(buffer)
                    if (read == -1) break
                    received += read
                    if (received > bytes) return false
                    output.write(buffer, 0, read)
                    digest.update(buffer, 0, read)
                    val percent = (received * 100 / bytes).toInt()
                    if (percent > lastPercent && percent < 100) {
                        progress(percent)
                        lastPercent = percent
                    }
                }
            }
            if (received != bytes || digest.hex() != sha256) return false
            currentCoroutineContext().ensureActive()
            Files.move(temp, destination.toPath(), ATOMIC_MOVE, REPLACE_EXISTING)
            progress(100)
            return true
        } finally {
            Files.deleteIfExists(temp)
        }
    }
}

package com.tulipskun.aixodia.local

import android.content.Context
import android.system.Os
import java.io.BufferedInputStream
import java.io.File
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URL
import java.util.zip.GZIPInputStream

object RootfsInstaller {
    const val ASSET_NAME_TGZ = "debian13-arm64.tgz"
    const val ASSET_NAME = "debian13-arm64.tar.gz"
    const val ASSET_NAME_TAR = "debian13-arm64.tar"
    const val DEFAULT_DOWNLOAD_URL = "https://github.com/Tulipskun/aixodia-app/releases/download/rootfs-debian13/debian13-arm64.tgz"

    private fun openBundledAsset(context: Context): Pair<String, InputStream>? {
        for (name in listOf(ASSET_NAME_TGZ, ASSET_NAME, ASSET_NAME_TAR)) {
            val stream = runCatching { context.assets.open(name) }.getOrNull()
            if (stream != null) return name to stream
        }
        return null
    }

    fun hasBundledAsset(context: Context): Boolean =
        openBundledAsset(context)?.let { (_, stream) ->
            runCatching { stream.close() }
            true
        } ?: false

    fun extractFromAssets(context: Context, onProgress: (String) -> Unit): Result<Int> = runCatching {
        val dest = LocalRuntime.rootfsDir(context)
        val (name, raw) = openBundledAsset(context)
            ?: error("Bundled rootfs asset not found ($ASSET_NAME_TGZ, $ASSET_NAME or $ASSET_NAME_TAR)")
        raw.use {
            val buffered = BufferedInputStream(it, 64 * 1024)
            val input = if (name.endsWith(".gz") || name.endsWith(".tgz")) GZIPInputStream(buffered) else buffered
            input.use { stream ->
                extractTar(stream, dest, onProgress)
            }
        }
    }


    fun downloadAndExtract(
        context: Context,
        url: String = DEFAULT_DOWNLOAD_URL,
        onProgress: (String) -> Unit,
    ): Result<Int> = runCatching {
        val tempFile = File.createTempFile("debian13-rootfs-", ".tgz", context.cacheDir)
        try {
            onProgress("Downloading rootfs from $url...")
            val conn = (URL(url).openConnection() as HttpURLConnection).apply {
                instanceFollowRedirects = true
                connectTimeout = 30_000
                readTimeout = 60_000
                requestMethod = "GET"
            }
            try {
                conn.connect()
                val code = conn.responseCode
                if (code !in 200..299) error("HTTP $code while downloading rootfs")
                val total = conn.contentLengthLong
                var downloaded = 0L
                var lastPct = -1
                conn.inputStream.use { input ->
                    tempFile.outputStream().use { output ->
                        val buf = ByteArray(64 * 1024)
                        while (true) {
                            val n = input.read(buf)
                            if (n <= 0) break
                            output.write(buf, 0, n)
                            downloaded += n
                            if (total > 0) {
                                val pct = ((downloaded * 100L) / total).toInt().coerceIn(0, 100)
                                if (pct != lastPct && (pct % 5 == 0 || pct == 100)) {
                                    lastPct = pct
                                    onProgress("Downloading rootfs: $pct% (${downloaded / (1024 * 1024)}/${total / (1024 * 1024)} MiB)")
                                }
                            }
                        }
                    }
                }
            } finally {
                conn.disconnect()
            }
            onProgress("Extracting rootfs...")
            val dest = LocalRuntime.rootfsDir(context)
            val count = tempFile.inputStream().buffered().use { raw ->
                GZIPInputStream(raw).use { gz -> extractTar(gz, dest, onProgress) }
            }
            onProgress("Extracted $count entries.")
            count
        } finally {
            tempFile.delete()
        }
    }

    private fun extractTar(input: InputStream, dest: File, onProgress: (String) -> Unit): Int {
        val header = ByteArray(512)
        val copyBuf = ByteArray(32 * 1024)
        var count = 0
        while (true) {
            if (readFully(input, header) < 512) break
            if (header.all { it == 0.toByte() }) break
            val name = cstr(header, 0, 100)
            val prefix = cstr(header, 345, 155)
            val clean = (if (prefix.isNotEmpty()) "$prefix/$name" else name).removePrefix("./").trimStart('/')
            val size = cstr(header, 124, 12).trim().toLongOrNull(8) ?: 0L
            val type = header[156].toInt().toChar()
            val linkTarget = cstr(header, 157, 100)
            if (clean.isNotEmpty() && !clean.split('/').contains("..")) {
                val outFile = File(dest, clean)
                when (type) {
                    '5' -> outFile.mkdirs()
                    '1' -> {
                        val linkClean = linkTarget.removePrefix("./").trimStart('/')
                        if (linkClean.isNotEmpty() && !linkClean.split('/').contains("..")) {
                            val srcFile = File(dest, linkClean)
                            outFile.parentFile?.mkdirs()
                            outFile.delete()
                            if (srcFile.exists()) {
                                runCatching { Os.link(srcFile.absolutePath, outFile.absolutePath) }.onFailure { srcFile.copyTo(outFile, overwrite = true) }
                                count++
                            }
                        }
                    }
                    '2' -> {
                        outFile.parentFile?.mkdirs()
                        outFile.delete()
                        runCatching { Os.symlink(linkTarget, outFile.absolutePath) }
                        count++
                    }
                    '0', '\u0000' -> {
                        outFile.parentFile?.mkdirs()
                outFile.delete()
                        outFile.outputStream().use { out ->
                            var rem = size
                            while (rem > 0) {
                                val n = input.read(copyBuf, 0, minOf(rem, copyBuf.size.toLong()).toInt())
                                if (n <= 0) break
                                out.write(copyBuf, 0, n); rem -= n
                            }
                        }
                        val mode = cstr(header, 100, 8).trim().toLongOrNull(8) ?: 0L
                        outFile.setExecutable((mode and 0b001_001_001L) != 0L, false)
                        if (++count % 400 == 0) onProgress("Extracted $count entries...")
                    }
                    else -> skipBytes(input, size)
                }
            } else skipBytes(input, size)
            val pad = (512 - (size % 512)) % 512
            if (pad > 0) skipBytes(input, pad)
        }
        return count
    }

    private fun readFully(input: InputStream, buf: ByteArray): Int {
        var total = 0
        while (total < buf.size) {
            val n = input.read(buf, total, buf.size - total)
            if (n <= 0) break
            total += n
        }
        return total
    }

    private fun skipBytes(input: InputStream, count: Long) {
        var rem = count; val tmp = ByteArray(8192)
        while (rem > 0) {
            val n = input.read(tmp, 0, minOf(rem, tmp.size.toLong()).toInt())
            if (n <= 0) break; rem -= n
        }
    }

    private fun cstr(b: ByteArray, off: Int, len: Int): String {
        var end = off; val max = off + len
        while (end < max && b[end] != 0.toByte()) end++
        return String(b, off, end - off, Charsets.UTF_8)
    }
}

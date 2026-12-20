package com.tulipskun.aixodia.local

import android.content.Context
import android.system.Os
import java.io.BufferedInputStream
import java.io.File
import java.io.InputStream
import java.util.zip.GZIPInputStream

object RootfsInstaller {
    const val ASSET_NAME = "debian13-arm64.tar.gz"

    fun hasBundledAsset(context: Context): Boolean =
        runCatching { context.assets.open(ASSET_NAME).close(); true }.getOrDefault(false)

    fun extractFromAssets(context: Context, onProgress: (String) -> Unit): Result<Int> = runCatching {
        val dest = LocalRuntime.rootfsDir(context)
        context.assets.open(ASSET_NAME).use { raw ->
            extractTar(GZIPInputStream(BufferedInputStream(raw, 64 * 1024)), dest, onProgress)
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
                    '2' -> {
                        outFile.parentFile?.mkdirs()
                        if (outFile.exists()) outFile.delete()
                        runCatching { Os.symlink(linkTarget, outFile.absolutePath) }
                        count++
                    }
                    '0', '\u0000' -> {
                        outFile.parentFile?.mkdirs()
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

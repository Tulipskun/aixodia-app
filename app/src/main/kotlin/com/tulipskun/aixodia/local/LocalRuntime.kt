package com.tulipskun.aixodia.local

import android.content.Context
import java.io.File

object LocalRuntime {
    @Volatile
    private var loadError: Throwable? = null
    @Volatile
    private var loaded: Boolean = false

    fun ensureLoaded(): Result<Unit> {
        if (loaded) return Result.success(Unit)
        loadError?.let { return Result.failure(it) }
        return synchronized(this) {
            if (loaded) return@synchronized Result.success(Unit)
            loadError?.let { return@synchronized Result.failure(it) }
            runCatching {
                System.loadLibrary("aixodia_runtime")
                loaded = true
            }.onFailure { loadError = it }
        }
    }

    external fun nativeCreate(rootfsPath: String): Long
    external fun nativeDestroy(handle: Long)
    external fun nativeDrainStdout(handle: Long): ByteArray
    external fun nativeWriteStdin(handle: Long, data: ByteArray)
    external fun nativeRunElf(handle: Long, guestElfPath: String, maxSteps: Int): Int

    fun rootfsDir(context: Context): File =
        File(context.filesDir, "debian13-arm64").apply { mkdirs() }

    fun isInstalled(context: Context): Boolean =
        File(rootfsDir(context), "bin/sh").exists() || File(rootfsDir(context), "usr/bin/dash").exists()
}

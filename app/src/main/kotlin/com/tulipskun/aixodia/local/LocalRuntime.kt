package com.tulipskun.aixodia.local

import android.content.Context
import java.io.File

/**
 * Clean-room in-process ARM64 Linux runtime backed by libaixodia_runtime.so.
 * Targets Debian 13 (trixie) arm64 rootfs inside the app's private storage.
 */
object LocalRuntime {
    init {
        System.loadLibrary("aixodia_runtime")
    }

    external fun nativeCreate(rootfsPath: String): Long
    external fun nativeDestroy(handle: Long)
    external fun nativeDrainStdout(handle: Long): ByteArray
    external fun nativeRunElf(handle: Long, guestElfPath: String, maxSteps: Int): Int

    fun rootfsDir(context: Context): File =
        File(context.filesDir, "debian13-arm64").apply { mkdirs() }

    fun isInstalled(context: Context): Boolean =
        File(rootfsDir(context), "bin/sh").exists() || File(rootfsDir(context), "usr/bin/dash").exists()
}

package com.tulipskun.aixodia

import android.content.Context
import android.os.Build
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.view.View
import androidx.compose.runtime.compositionLocalOf

/**
 * How hard the phone kicks back under a thumb: a key press in the
 * terminal, a long-press in the screen. [OFF] is a real setting, not the
 * absence of one — a reader who turns haptics off gets silence everywhere
 * these are used, and the choice is kept in the store like any other.
 */
enum class HapticStrength {
    OFF, LIGHT, MEDIUM, STRONG;

    companion object {
        /** Anything unrecognised (including never chosen) is [LIGHT]. */
        fun parse(raw: String?): HapticStrength =
            entries.firstOrNull { it.name == raw } ?: LIGHT
    }
}

/** The strength the key chips press with; the window provides it. */
val LocalHapticStrength = compositionLocalOf { HapticStrength.LIGHT }

/**
 * One kick at [strength]'s amplitude, longer and harder when [strong]
 * (a long-press acknowledgement rather than a key tap). A device without
 * amplitude control still gets the duration. [HapticStrength.OFF] and a
 * device with no vibrator are both silent no-ops.
 */
fun Context.vibrateHaptic(strength: HapticStrength, strong: Boolean = false) {
    if (strength == HapticStrength.OFF) return
    val vibrator: Vibrator = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
        getSystemService(VibratorManager::class.java)?.defaultVibrator ?: return
    } else {
        @Suppress("DEPRECATION")
        getSystemService(Vibrator::class.java) ?: return
    }
    if (!vibrator.hasVibrator()) return
    val (durationMs, amplitude) = when (strength) {
        HapticStrength.OFF -> return
        HapticStrength.LIGHT -> if (strong) 35L to 140 else 12L to 60
        HapticStrength.MEDIUM -> if (strong) 60L to 200 else 22L to 120
        HapticStrength.STRONG -> if (strong) 100L to 255 else 40L to 255
    }
    vibrator.vibrate(VibrationEffect.createOneShot(durationMs, amplitude))
}

/** The same kick from a [View] that owns no strength of its own. */
fun View.vibrateHaptic(strength: HapticStrength, strong: Boolean = false) {
    context.vibrateHaptic(strength, strong)
}

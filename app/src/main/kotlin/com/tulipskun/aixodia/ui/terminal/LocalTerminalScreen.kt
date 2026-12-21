package com.tulipskun.aixodia.ui.terminal

import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalContext
import com.tulipskun.aixodia.HapticStrength
import com.tulipskun.aixodia.local.LocalTerminalBackend

/**
 * The on-device shell in the same window as an engine terminal.
 *
 * There is no separate local screen any more: this delegates to
 * [TerminalWindow] with a [LocalTerminalBackend], so the grid, key bar,
 * composer, direct typing and selection are literally the same code path
 * as an engine shell — local differs only in where the bytes come from.
 */
@Composable
fun LocalTerminalScreen(onBack: () -> Unit) {
    val context = LocalContext.current
    val backend = remember { LocalTerminalBackend(context.applicationContext) }
    val ui = remember(backend) { TerminalUiState(backend) }
    DisposableEffect(backend) {
        onDispose { backend.close() }
    }
    TerminalWindow(
        socket = backend,
        ui = ui,
        onLeave = onBack,
        haptics = HapticStrength.LIGHT,
    )
}

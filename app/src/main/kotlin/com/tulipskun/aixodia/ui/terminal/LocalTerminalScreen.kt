package com.tulipskun.aixodia.ui.terminal

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.tulipskun.aixodia.HapticStrength
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.local.LocalTerminalBackend
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.launch

/**
 * The local terminal as a place of its own: the same window the engine
 * terminal uses, over a backend whose shell runs inside this process
 * instead of on the engine ([LocalTerminalBackend]).
 *
 * Leaving destroys the guest — unlike a remote shell it has no other host
 * to keep it — and coming back starts a fresh one.
 */
@Composable
fun LocalTerminalScreen(
    settings: SettingsStore,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    var backend by remember { mutableStateOf<LocalTerminalBackend?>(null) }
    var ui by remember { mutableStateOf<TerminalUiState?>(null) }
    LaunchedEffect(Unit) {
        val created = LocalTerminalBackend(context)
        backend = created
        ui = TerminalUiState(created)
    }
    DisposableEffect(backend) {
        val created = backend
        onDispose { created?.close() }
    }
    val currentBackend = backend
    val currentUi = ui
    if (currentBackend == null || currentUi == null) {
        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            CircularProgressIndicator()
        }
        return
    }
    // Keep the grid current while the window is up, exactly as the engine
    // terminal's host does for its tabs.
    LaunchedEffect(currentBackend) {
        currentBackend.sessions.collectLatest { sessions ->
            if (sessions.isNotEmpty()) currentUi.pump(sessions)
        }
    }
    val haptics by settings.hapticStrengthFlow.collectAsStateWithLifecycle(
        initialValue = HapticStrength.LIGHT,
    )
    val debugMode by settings.debugModeFlow.collectAsStateWithLifecycle(initialValue = true)
    val terminalFontSize by settings.terminalFontSizeFlow.collectAsStateWithLifecycle(initialValue = 13f)
    val terminalCursorStyle by settings.terminalCursorStyleFlow.collectAsStateWithLifecycle(initialValue = 0)
    val keyboardHeightPx by settings.keyboardHeightFlow.collectAsStateWithLifecycle(initialValue = 0)
    val scope = rememberCoroutineScope()
    TerminalWindow(
        socket = currentBackend,
        ui = currentUi,
        onLeave = onBack,
        haptics = haptics,
        debugMode = debugMode,
        terminalFontSize = terminalFontSize,
        terminalCursorStyle = terminalCursorStyle,
        keyboardHeightPx = keyboardHeightPx,
        onKeyboardHeightSettled = { px -> scope.launch { settings.saveKeyboardHeight(px) } },
    )
}

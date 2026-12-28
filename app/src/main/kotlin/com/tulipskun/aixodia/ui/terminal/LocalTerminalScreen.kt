package com.tulipskun.aixodia.ui.terminal

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.runtime.Composable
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
import kotlinx.coroutines.launch

/**
 * The local backend and its grids, kept for the life of the process.
 *
 * The guests live in this process, so the only thing that has to survive
 * leaving the screen — or rotating the phone, which recreates the activity
 * — is a reference to them. Held in `remember`, rotation disposed the
 * backend and destroyed every guest mid-program; held here, the shells,
 * their tabs and their scrollback are exactly where they were left.
 * Process death is the real end: the backend reopens the same number of
 * fresh shells on the next entry.
 */
private object LocalTerminalHolder {
    var backend: LocalTerminalBackend? = null
    var ui: TerminalUiState? = null
}

/**
 * The local terminal as a place of its own: the same window the engine
 * terminal uses, over a backend whose shells run inside this process
 * instead of on the engine ([LocalTerminalBackend]).
 */
@Composable
fun LocalTerminalScreen(
    settings: SettingsStore,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    var backend by remember { mutableStateOf(LocalTerminalHolder.backend) }
    var ui by remember { mutableStateOf(LocalTerminalHolder.ui) }
    LaunchedEffect(Unit) {
        if (LocalTerminalHolder.backend == null) {
            val created = LocalTerminalBackend(context)
            LocalTerminalHolder.backend = created
            LocalTerminalHolder.ui = TerminalUiState(created)
        }
        backend = LocalTerminalHolder.backend
        ui = LocalTerminalHolder.ui
    }
    // No dispose-close: leaving or rotating keeps the guests running, the
    // same promise the remote terminal makes. A tab ends from the drawer.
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
    val pumpScope = rememberCoroutineScope()
    LaunchedEffect(currentBackend) {
        currentBackend.sessions.collect { sessions ->
            if (sessions.isNotEmpty()) currentUi.ensurePumps(sessions, pumpScope)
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

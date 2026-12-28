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
import com.tulipskun.aixodia.data.remote.ClientToken
import com.tulipskun.aixodia.data.remote.HistoryApi
import com.tulipskun.aixodia.data.remote.RemoteTerminalBackend
import com.tulipskun.aixodia.data.remote.RoomClient
import com.tulipskun.aixodia.data.remote.TerminalSocket
import com.tulipskun.aixodia.HapticStrength
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.term.TerminalConnections
import com.tulipskun.aixodia.term.TerminalLiveService
import kotlinx.coroutines.launch

/**
 * The terminal as a place of its own: it owns the socket and the emulator
 * state the window draws from, instead of borrowing them from a chat host.
 *
 * The shells are the engine's and keep running on the engine's host after
 * this screen is left; what dies here is the phone's own connection and the
 * view state, rebuilt on the next entry.
 */
@Composable
fun TerminalHost(
    settings: SettingsStore,
    history: HistoryApi,
    room: RoomClient,
    clientToken: ClientToken,
    onLeave: () -> Unit,
) {
    var runtime by remember(settings, history, room, clientToken) {
        mutableStateOf<Pair<TerminalSocket, TerminalUiState>?>(null)
    }
    LaunchedEffect(runtime) {
        if (runtime == null) {
            val socket = TerminalSocket(settings, history, room, clientToken)
            runtime = socket to TerminalUiState(RemoteTerminalBackend(socket))
        }
    }
    val context = LocalContext.current
    DisposableEffect(runtime) {
        val socket = runtime?.first
        if (socket != null) TerminalConnections.attach(socket)
        onDispose {
            if (socket != null) {
                socket.close()
                TerminalConnections.detach(socket)
                TerminalLiveService.stop(context)
            }
        }
    }
    // Keep the retained terminal grids current while the window is up.
    val pumpScope = rememberCoroutineScope()
    LaunchedEffect(runtime) {
        val r = runtime ?: return@LaunchedEffect
        r.first.sessions.collect { sessions ->
            if (sessions.isNotEmpty()) r.second.ensurePumps(sessions, pumpScope)
        }
    }
    val current = runtime
    if (current == null) {
        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            CircularProgressIndicator()
        }
        return
    }
    val (socket, ui) = current
    val backend = remember(socket) { RemoteTerminalBackend(socket) }
    val haptics by settings.hapticStrengthFlow.collectAsStateWithLifecycle(
        initialValue = HapticStrength.LIGHT,
    )
    val debugMode by settings.debugModeFlow.collectAsStateWithLifecycle(initialValue = true)
    val terminalFontSize by settings.terminalFontSizeFlow.collectAsStateWithLifecycle(initialValue = 13f)
    val terminalCursorStyle by settings.terminalCursorStyleFlow.collectAsStateWithLifecycle(initialValue = 0)
    val keyboardHeightPx by settings.keyboardHeightFlow.collectAsStateWithLifecycle(initialValue = 0)
    val scope = rememberCoroutineScope()
    TerminalWindow(
        socket = backend,
        ui = ui,
        onLeave = onLeave,
        haptics = haptics,
        debugMode = debugMode,
        terminalFontSize = terminalFontSize,
        terminalCursorStyle = terminalCursorStyle,
        keyboardHeightPx = keyboardHeightPx,
        onKeyboardHeightSettled = { px -> scope.launch { settings.saveKeyboardHeight(px) } },
    )
}

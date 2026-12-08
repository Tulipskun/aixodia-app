package com.tulipskun.aixodia.ui.engine

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.data.remote.ClientToken
import com.tulipskun.aixodia.data.remote.EngineDirectory
import com.tulipskun.aixodia.data.remote.HistoryApi
import com.tulipskun.aixodia.data.remote.ScreenSocket
import com.tulipskun.aixodia.data.remote.TerminalSocket
import com.tulipskun.aixodia.term.TerminalConnections
import com.tulipskun.aixodia.term.TerminalLiveService
import com.tulipskun.aixodia.ui.display.SetupNeeded
import com.tulipskun.aixodia.ui.files.FilesScreen
import com.tulipskun.aixodia.ui.nav.Nav
import com.tulipskun.aixodia.ui.nav.Place
import com.tulipskun.aixodia.ui.screen.ScreenPanel
import com.tulipskun.aixodia.ui.settings.BackupScreen
import com.tulipskun.aixodia.ui.settings.SettingsScreen
import com.tulipskun.aixodia.ui.terminal.TerminalUiState
import com.tulipskun.aixodia.ui.terminal.TerminalWindow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch

/**
 * One engine's panes: terminal, screen, files, backup and settings.
 *
 * This host used to be the chat screen with the other panes beside the
 * thread. Chat is gone, so the host is what remains: it owns the terminal
 * socket (whose tabs and emulators outlive whichever pane is showing) and
 * routes [Nav] places to their screens. Back only hides the terminal
 * window: every socket stays attached and every emulator keeps its screen,
 * so returning lands on the same tab with the same scrollback instead of
 * redialing or starting a new shell.
 */
@Composable
fun EngineScreen(
    settings: SettingsStore,
    history: HistoryApi,
    clientToken: ClientToken = ClientToken.shared,
    engines: EngineDirectory? = null,
    nav: Nav,
) {
    val isSignedIn by settings.isSignedInFlow.collectAsStateWithLifecycle(initialValue = false)
    val daemonUrl by settings.daemonUrlFlow.collectAsStateWithLifecycle(initialValue = "")

    // Resolve the stored Engine session before choosing the first screen.
    val configuredScope = rememberCoroutineScope()
    var hasResolvedToken by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) {
        configuredScope.launch {
            runCatching { settings.isSignedInFlow.first() }.getOrNull()
            hasResolvedToken = true
        }
    }
    if (!hasResolvedToken) {
        Box(Modifier.fillMaxSize()) {}
        return
    }
    val configured = isSignedIn

    // The terminal's sockets, tabs and grids belong to this host, not to
    // the visible window. Leaving the terminal only hides it; a shell is
    // ended from its drawer, one tab at a time, by holding the row that
    // names it.
    val terminalContext = LocalContext.current
    val terminalSocket = remember(settings, history, clientToken) {
        TerminalSocket(settings, history, clientToken, appContext = terminalContext.applicationContext)
    }
    val terminalUi = remember(terminalSocket) { TerminalUiState(terminalSocket) }
    val terminalSessions by terminalSocket.sessions.collectAsStateWithLifecycle(initialValue = emptyList())
    DisposableEffect(terminalSocket) {
        TerminalConnections.attach(terminalSocket)
        onDispose {
            // This host is going away for good (activity finish, process
            // teardown): now the sockets really do hang up. Navigator
            // changes above never reach this block because the host stays
            // composed while any of its panes is showing.
            terminalSocket.close()
            TerminalConnections.detach(terminalSocket)
            TerminalLiveService.stop(terminalContext)
        }
    }
    // Keep every open tab's grid current even while the terminal window is
    // hidden. The shells keep printing behind the scenes; draining here
    // means returning to the window shows the live screen without replaying
    // a backlog through the socket's channel.
    LaunchedEffect(terminalSocket, terminalSessions) {
        if (terminalSessions.isNotEmpty()) {
            terminalUi.pump(terminalSessions)
        }
    }

    if (nav.current == Place.Files) {
        FilesScreen(settings = settings, clientToken = clientToken, onBack = { nav.back() })
        return
    }

    if (nav.current == Place.Backup) {
        BackupScreen(history = history, onBack = { nav.back() })
        return
    }

    if (nav.current == Place.Settings) {
        SettingsScreen(
            settings = settings, history = history,
            onBack = { nav.back() }, engines = engines,
        )
        return
    }

    // Unconfigured installs stop here — before any socket is dialled — so a
    // first launch cannot reach the network layer and crash. Settings
    // above still opens from here, or there would be no way to fix it.
    if (!configured) {
        SetupNeeded(
            daemonUrl = daemonUrl,
            onOpenSettings = { nav.open(Place.Settings) },
            onSignedIn = {
                // The token is on disk now, so the very next request can use it.
                configuredScope.launch {
                    hasResolvedToken = true
                }
            },
        )
        return
    }

    if (nav.current == Place.Screen) {
        // The socket belongs to this branch: a screen nobody is looking at
        // is a socket the engine has to keep encoding for, so it is closed
        // on the way out rather than kept warm like the terminal's.
        val screenSocket = remember(settings, clientToken) { ScreenSocket(settings, clientToken) }
        ScreenPanel(
            socket = screenSocket,
            baseUrl = daemonUrl,
            onLeave = { nav.back() },
            modifier = Modifier.fillMaxSize(),
        )
        return
    }

    if (nav.current == Place.Terminal) {
        // The socket and the per-tab emulators were created above and
        // outlive this branch. Back leaves for the engine list — the
        // terminal is opened from a card, so that is the screen behind it.
        TerminalWindow(
            socket = terminalSocket,
            ui = terminalUi,
            onLeave = { nav.back() },
        )
        return
    }

    // The remaining places (the engines list, the DroidIME devices) are
    // homes MainActivity shows itself; this host only composes panes.
    Box(Modifier.fillMaxSize()) {}
}

package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.term.TerminalModes
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.StateFlow

/**
 * The transport behind the one terminal window.
 *
 * The window draws tabs, grids, keys and the composer; it never knows where
 * the bytes go. A tab's shell may live on the engine over a WebSocket
 * ([RemoteTerminalBackend]) or inside this process in the local runtime
 * (LocalTerminalBackend) — either way the window sees the same contract:
 * live tab/state flows, one output stream per tab, raw bytes in, resize out.
 */
interface TerminalBackend {
    val state: StateFlow<TermState>
    val sessions: StateFlow<List<String>>
    val sessionPids: StateFlow<Map<String, Int>>
    val sessionTitles: StateFlow<Map<String, String>>
    val activeSessionId: StateFlow<String>
    val error: StateFlow<Int>
    val detail: StateFlow<String>
    val events: Flow<TabEvent>

    fun rememberedModes(id: String): TerminalModes?
    fun rememberModes(id: String, modes: TerminalModes)
    fun outputFor(id: String): Flow<ByteArray>?
    fun tabReady(id: String): TermEvent.Ready?
    fun lastEvent(id: String): TermEvent?

    fun open()
    fun close()
    fun send(bytes: ByteArray): Boolean
    fun resize(cols: Int, rows: Int): Boolean
    fun refreshSessions()
    fun setAppVisible(visible: Boolean)
    fun switchSession(id: String)
    fun newSession()
    fun closeSession(id: String)

    /**
     * Whether showing the window should hold a foreground service. Remote
     * tabs keep their sockets in the background that way; a shell running
     * inside this process needs no service to stay reachable.
     */
    val keepProcessAlive: Boolean get() = false
}

/** The engine terminal as a [TerminalBackend]: a straight forwarding wrapper. */
class RemoteTerminalBackend(val socket: TerminalSocket) : TerminalBackend {
    override val state: StateFlow<TermState> get() = socket.state
    override val sessions: StateFlow<List<String>> get() = socket.sessions
    override val sessionPids: StateFlow<Map<String, Int>> get() = socket.sessionPids
    override val sessionTitles: StateFlow<Map<String, String>> get() = socket.sessionTitles
    override val activeSessionId: StateFlow<String> get() = socket.activeSessionId
    override val error: StateFlow<Int> get() = socket.error
    override val detail: StateFlow<String> get() = socket.detail
    override val events: Flow<TabEvent> get() = socket.events

    override fun rememberedModes(id: String) = socket.rememberedModes(id)
    override fun rememberModes(id: String, modes: TerminalModes) = socket.rememberModes(id, modes)
    override fun outputFor(id: String) = socket.outputFor(id)
    override fun tabReady(id: String) = socket.tabReady(id)
    override fun lastEvent(id: String) = socket.lastEvent(id)

    override fun open() = socket.open()
    override fun close() = socket.close()
    override fun send(bytes: ByteArray) = socket.send(bytes)
    override fun resize(cols: Int, rows: Int) = socket.resize(cols, rows)
    override fun refreshSessions() = socket.refreshSessions()
    override fun setAppVisible(visible: Boolean) = socket.setAppVisible(visible)
    override fun switchSession(id: String) = socket.switchSession(id)
    override fun newSession() = socket.newSession()
    override fun closeSession(id: String) = socket.closeSession(id)

    override val keepProcessAlive: Boolean get() = true
}

package com.tulipskun.aixodia.ui.terminal

import com.tulipskun.aixodia.data.remote.TermEvent
import com.tulipskun.aixodia.data.remote.TermState
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.StateFlow

/**
 * One shell session, whichever machine it runs on.
 *
 * The terminal window is one window: engine shells over the room socket and
 * the on-device shell go through this same surface, so there is exactly one
 * grid, one key bar, one composer and one direct mode. A session owns its
 * output flow (the same shape the engine socket exposes), its ready/exit
 * events, and the mode snapshot used when reattaching.
 */
interface TerminalBackend {
    /** The engine session id of the visible tab ("" for a new local shell). */
    val activeTabId: String get() = activeSessionId.value

    /** Output bytes for this tab, kept across reconnects (engine) or for the
     *  life of the shell (local). Null until the tab's link exists. */
    fun outputFor(id: String): Flow<ByteArray>?

    /** The ready frame, once the shell is up. */
    fun tabReady(id: String): TermEvent.Ready?

    /** The last exit/failure for the tab, so switching back restores its banner. */
    fun lastEvent(id: String): TermEvent?

    /** The tab's modes, remembered across window hides (engine parity). */
    fun rememberedModes(id: String): com.tulipskun.aixodia.term.TerminalModes?
    fun rememberModes(id: String, modes: com.tulipskun.aixodia.term.TerminalModes)

    /** Bytes in: keystrokes, pastes, composer lines — the active tab only. */
    fun send(bytes: ByteArray): Boolean

    /** Resize the shell (and the engine/local instance) to the grid. */
    fun resize(cols: Int, rows: Int): Boolean

    /** Start a fresh shell (the "+" / Retry action). */
    fun newSession()

    /** End the session with this id. */
    fun closeSession(id: String)

    /** Make [id] the visible tab. */
    fun switchSession(id: String)

    /** Re-read the engine tab list (local: no-op, one shell). */
    fun refreshSessions()

    /** Open/govern the links. Local shells start lazily on first open. */
    fun open()

    /** Background/foreground hint (engine socket polls; local ignores). */
    fun setAppVisible(visible: Boolean)

    /** Window-level state line, for the header status. */
    val state: StateFlow<TermState>
    val error: StateFlow<Int>
    val detail: StateFlow<String>
    val activeSessionId: StateFlow<String>
    val sessionTitles: StateFlow<Map<String, String>>
    val sessions: StateFlow<List<String>>
    val sessionPids: StateFlow<Map<String, Int>>
    val events: Flow<com.tulipskun.aixodia.data.remote.TabEvent>
}


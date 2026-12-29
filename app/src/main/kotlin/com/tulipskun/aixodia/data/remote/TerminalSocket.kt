package com.tulipskun.aixodia.data.remote

import android.util.Log
import com.tulipskun.aixodia.EngineCatalog
import com.tulipskun.aixodia.R
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.data.runCatchingCancellable
import com.tulipskun.aixodia.term.TerminalModes
import java.io.IOException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.locks.ReentrantLock
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeoutOrNull
import okio.ByteString.Companion.toByteString
import org.json.JSONObject
import kotlin.concurrent.withLock
import kotlin.random.Random

private const val TAG = "TerminalSocket"

/** The first interval between connection attempts. */
private const val RETRY_MS = 1_500L

/** How long a retry curve is allowed to grow to. */
private const val MAX_BACKOFF_MS = 10_000L

/**
 * How long a link has to hold, once the engine has answered, to count as a
 * session rather than a refusal. Anything under this is a connection the engine
 * let go again on purpose, and the redial does not get to start fresh.
 */
private const val LONG_SESSION_MS = 10_000L

/**
 * How long to wait for the Engine to acknowledge an open terminal stream.
 */
private const val READY_TIMEOUT = 10_000L

/** Where the terminal window stands, for the header line. */
enum class TermState { CLOSED, CONNECTING, OPEN, ENDED }

/**
 * What the engine says on the text channel. These are control frames only —
 * everything the shell prints travels as raw bytes (see [TerminalSocket.outputFor]).
 */
sealed interface TermEvent {
    /** The shell is up: what it is and where it starts. */
    data class Ready(
        val shell: String,
        val cwd: String,
        val cols: Int,
        val rows: Int,
        val id: String = "",
        val pid: Int = 0,
    ) : TermEvent

    /** The shell ended on its own, with this exit code. The stream closes after. */
    data class Exit(val code: Int) : TermEvent

    /** Something failed after the handshake; the stream closes after this too. */
    data class Failed(val message: String) : TermEvent
}

/** A control frame tagged with the tab it belongs to. */
data class TabEvent(val sessionId: String, val event: TermEvent)

/**
 * The terminal's tabs, each carried by a logical stream on the shared room.
 *
 * A tab is a shell on the engine, keyed by the persisted session id. All live
 * tabs stay attached for as long as this socket is owned by the chat screen:
 * switching a tab only changes which emulator is on screen, it never hangs up
 * and redials. Leaving the terminal for the chat only hides the window, so the
 * same tabs and streams are still there when it is shown again. The app itself
 * draws every cell with its own terminal emulator.
 *
 * Detaching the streams leaves the shells in their Engine holders. Reopening
 * the room reattaches by shell id and receives the shell's screen replay.
 */
class TerminalSocket(
    private val settings: SettingsStore,
    private val history: HistoryApi,
    private val room: RoomClient,
    private val clientToken: ClientToken = ClientToken.passThrough,
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    // The initial dial and the periodic refresh both reconcile the tab list.
    // Serializing them keeps an older answer from overwriting a newer one.
    private val sessionSync = Mutex()

    private val _state = MutableStateFlow(TermState.CLOSED)
    val state: StateFlow<TermState> = _state

    /** Known session ids on the engine, in creation order. */
    private val _sessions = MutableStateFlow<List<String>>(emptyList())
    val sessions: StateFlow<List<String>> = _sessions

    /** The pid the engine named for each known session id. */
    private val _sessionPids = MutableStateFlow<Map<String, Int>>(emptyMap())
    val sessionPids: StateFlow<Map<String, Int>> = _sessionPids

    /** What the program in each shell calls itself (OSC 0/2), from the engine. */
    private val _sessionTitles = MutableStateFlow<Map<String, String>>(emptyMap())
    val sessionTitles: StateFlow<Map<String, String>> = _sessionTitles

    /** The id of the tab on screen (empty while a brand-new shell starts). */
    private val _activeSessionId = MutableStateFlow("")
    val activeSessionId: StateFlow<String> = _activeSessionId

    /** A string resource id for why the active tab is not up; 0 when nothing is wrong. */
    private val _error = MutableStateFlow(0)
    val error: StateFlow<Int> = _error

    /** Detailed, English, human-readable status for the panel — no logcat needed. */
    private val _detail = MutableStateFlow("")
    val detail: StateFlow<String> = _detail

    /**
     * Control frames from every tab, tagged with its session id. The panel only
     * acts on the tab it is showing; [lastEvent] lets it restore the exit
     * banner when the user switches back.
     */
    private val _events = Channel<TabEvent>(Channel.UNLIMITED)
    val events: Flow<TabEvent> = _events.receiveAsFlow()

    /**
     * The last modes seen for a session. The engine replays only the tail of a
     * session's output, so a window that reattaches to a running program gets
     * pixels but not always every mode sequence. The panel puts these back
     * before the replay is drawn.
     */
    private val sessionModes = ConcurrentHashMap<String, TerminalModes>()

    /**
     * Guards [links], [activeLink], [dialJob] and [refreshJob].
     *
     * A lock rather than `synchronized`: `synchronized` compiles to a monitor,
     * and ART's verifier rejects a monitor-held instruction that sits in a
     * suspend function's try range without a catch-all. A lock emits no monitor
     * opcodes, so R8 inlining a helper into the dial loop cannot bring it back.
     */
    private val lock = ReentrantLock()

    // All live tabs, keyed by session id (the empty string is the one pending
    // new shell). Guarded by [lock].
    private val links = HashMap<String, TabLink>()
    private var activeLink: TabLink? = null

    // The one reconcile/dial coroutine. open() and close() cancel it before
    // starting a new one, so a stream that is being replaced can never race its
    // successor back to life.
    private var dialJob: Job? = null

    // The periodic tab refresh, so a slow list call cannot queue one per tick.
    private var refreshJob: Job? = null

    // Whether the window wants its terminals. open() sets it, close() clears it.
    @Volatile
    private var wanted = false

    // Whether the app is on screen. Backgrounding only stops the periodic tab
    // list poll; the foreground service keeps the streams attached.
    @Volatile
    private var appVisible = true

    // Whether an empty tab list should start a fresh shell. Opening the window
    // (and losing every shell) does; closing the last tab on purpose does not,
    // because that screen is showing its finished state and offers "open new".
    @Volatile
    private var autoNew = true

    /** The last size the view reported, sent to every stream when it opens. */
    @Volatile
    private var pendingSize: Pair<Int, Int>? = null

    // The engine address the live links and the saved tabs belong to, and that
    // engine's scope in settings. A tab dials the address its iteration reads,
    // but a room stream that is already open never re-reads it — so when the
    // stored address moves (another engine is picked, or discovery adopts a
    // different one), the links have to be hung up and rebound from here, or
    // the terminal keeps belonging to the machine it dialled while every
    // other transport has already moved.
    @Volatile
    private var boundUrl = ""

    @Volatile
    private var engineScope = ""

    /** How the last list read failed, so the waiting text can say which. */
    @Volatile
    private var syncFailure: TerminalShells = TerminalShells.Unreachable

    init {
        scope.launch {
            settings.daemonUrlFlow.collect { url -> rebindIfEngineMoved(url) }
        }
    }

    fun rememberedModes(id: String): TerminalModes? =
        if (id.isBlank()) null else sessionModes[id]

    fun rememberModes(id: String, modes: TerminalModes) {
        if (id.isNotBlank()) sessionModes[id] = modes
    }

    /**
     * One tab's output. The channel is created before the dial starts and is
     * kept across reconnects, so a late reader still receives the engine's
     * replay. Returns null until that tab's link exists.
     */
    fun outputFor(id: String): Flow<ByteArray>? = lock.withLock {
        links[id]?.output?.receiveAsFlow()
    }

    /** The state of one tab, for the tab list and for restoring the header. */
    fun tabState(id: String): TermState? = lock.withLock { links[id]?.state?.value }

    /** The ready frame of one tab, if it has attached. */
    fun tabReady(id: String): TermEvent.Ready? = lock.withLock { links[id]?.readyEvent }

    /** The last exit/failure of one tab, so switching back restores its banner. */
    fun lastEvent(id: String): TermEvent? = lock.withLock { links[id]?.lastEvent }

    /** Opens every saved tab, if the window is not already up. */
    fun open() {
        lock.withLock {
            Log.i(TAG, "open(): links=${links.keys.take(6)} wanted=$wanted")
            wanted = true
            autoNew = true
            // A window that is already dialing or up owns its links. This also makes
            // the initial open and the lifecycle's start callback harmless together.
            if (links.isNotEmpty()) {
                if (activeLink == null) activeLink = links.values.firstOrNull()
                publishActive()
                // The address collector may not have processed a switch yet; the
                // refresh re-reads the current engine's list, and syncSessions
                // refuses to reconcile a list fetched under the old binding.
                refreshSessions()
                return
            }
            startDial()
        }
    }

    /**
     * The one reconcile pass: load this engine's saved tabs, wait until the
     * engine answers what it holds, then bring the links in line. Call under
     * [lock].
     */
    private fun startDial() {
        dialJob?.cancel()
        _error.value = 0
        // Events from a previous open are still sitting in the unbounded
        // channel if nobody was collecting when they arrived. Draining them
        // keeps a reopened window from instantly showing the old exit.
        drainEvents()
        _state.value = TermState.CONNECTING
        dialJob = scope.launch {
            loadSavedTabs()
            if (!wanted) return@launch
            // Nothing is dialed until the engine says what it actually holds. A
            // stopped or restarting engine answers nothing, and opening the saved
            // tabs against that silence would start fresh shells under ids that
            // name shells the user believes are still running.
            while (!syncSessions()) {
                if (!wanted) return@launch
                val authFailed = syncFailure == TerminalShells.AuthFailed
                _detail.value = if (authFailed) {
                    "engine refused this sign-in; waiting for discovery to renew it"
                } else {
                    "engine has not answered /api/terminals; waiting before opening shells"
                }
                _error.value = if (authFailed) R.string.offline_auth else 0
                delay(RETRY_MS)
            }
            if (!wanted) return@launch
            reconcileLinks()
        }
    }

    /**
     * The stored address changed under the live links. Hanging up is not
     * ending the shells — they stay in their holder on the engine just left,
     * and switching back reattaches them by the ids that engine's scope kept.
     * The first address seen only records the binding; there is nothing to
     * hang up yet.
     */
    private fun rebindIfEngineMoved(url: String) {
        val clean = url.trim().trimEnd('/')
        if (clean.isBlank()) return
        lock.withLock {
            if (!engineMoved(boundUrl, clean)) {
                // The binding was never recorded: recording it is all there
                // is to do, because nothing is dialled against it yet.
                if (boundUrl.isBlank()) {
                    boundUrl = clean
                    engineScope = EngineCatalog.engineScopeOf(clean)
                }
                return
            }
            boundUrl = clean
            engineScope = EngineCatalog.engineScopeOf(clean)
            Log.i(TAG, "engine address moved to $clean; hanging up its terminal links")
            links.values.forEach { it.pause() }
            links.clear()
            activeLink = null
            sessionModes.clear()
            _sessions.value = emptyList()
            _sessionPids.value = emptyMap()
            _sessionTitles.value = emptyMap()
            _activeSessionId.value = ""
            _error.value = 0
            _detail.value = ""
            _state.value = TermState.CLOSED
            refreshJob?.cancel()
            refreshJob = null
            // The dial pass that was loading the old engine's tabs would
            // otherwise finish against the new binding; startDial cancels it
            // and loads the new engine's own saved tabs instead.
            if (wanted) startDial()
        }
    }

    /**
     * Re-reads the engine's list of live shells while the window is open. A
     * shell can be killed from another terminal, or another phone can open one,
     * long after the initial dial.
     */
    fun refreshSessions() {
        lock.withLock {
            if (!wanted || !appVisible) return
            if (refreshJob?.isActive == true) return
            refreshJob = scope.launch {
                if (!syncSessions()) return@launch
                if (!wanted || !appVisible) return@launch
                reconcileLinks()
            }
        }
    }

    /**
     * The activity came on or went off screen. Backgrounding must not hang up
     * anything. It only stops refreshing the tab list while nobody can see it.
     */
    fun setAppVisible(visible: Boolean) {
        lock.withLock {
            appVisible = visible
            if (!visible) {
                refreshJob?.cancel()
                refreshJob = null
                return
            }
            refreshSessions()
        }
    }

    /**
     * Ends the current shell and opens a new one. Used after an exit or an
     * error, where the stream is already gone and only a fresh one can give
     * back a prompt.
     */
    fun restart() {
        close()
        open()
    }

    /**
     * Switches the visible tab. The other tabs keep their streams and emulators
     * alive; this never hangs up or replays the tab being left.
     */
    fun switchSession(id: String) {
        lock.withLock {
            if (id.isBlank()) return
            if (activeLink?.id == id) return
            val link = links[id] ?: createLink(id).also { it.open() }
            activate(link)
        }
    }

    /**
     * Adds a brand-new shell and makes it the visible tab. The shells already
     * open stay attached; only their tab labels are left behind.
     */
    fun newSession() {
        lock.withLock {
            autoNew = true
            // An ended tab is not a place a new shell can run. Drop its stale link
            // (the shell is already gone) before making the new one.
            activeLink?.takeIf { it.state.value == TermState.ENDED }?.let { dropLink(it, kill = false) }

            val pending = links[""]
            if (pending != null && pending.state.value != TermState.ENDED) {
                activate(pending)
                pending.open()
                return
            }
            if (pending != null) dropLink(pending, kill = false)

            val link = TabLink("", locallyCreated = true)
            links[""] = link
            activate(link)
            link.open()
        }
    }

    /**
     * Kills one shell and forgets its tab, whichever tab is on screen. Other tabs
     * stay attached; the tab left visible is the next live one, and once nothing
     * is left a single fresh shell opens. A closed tab is never the shell that
     * comes back, but an empty terminal is not a state the user is left sitting in.
     */
    fun closeSession(id: String) {
        lock.withLock {
            if (id.isBlank()) return
            val link = links[id]
            val wasActive = if (link != null) {
                activeLink === link
            } else {
                // No link, and this id is the one the screen is showing: the window
                // listed its tabs before any of them was attached.
                activeLink == null && _activeSessionId.value == id
            }
            if (link != null) {
                dropLink(link, kill = true)
            } else {
                // Listed but never attached (the engine has not answered yet): there
                // is still a shell behind that id and a tab that must go.
                forgetClosed(id, kill = true)
            }
            if (!wasActive) return

            val next = _sessions.value.lastOrNull { candidate ->
                candidate != id && links[candidate]?.state?.value != TermState.ENDED
            }
            if (next != null) {
                links[next]?.let(::activate) ?: switchSession(next)
                return
            }
            autoNew = true
            activeLink = null
            _activeSessionId.value = ""
            _error.value = 0
            _detail.value = ""
            _state.value = TermState.CONNECTING
            val engineKey = engineScope
            scope.launch { settings.clearTerminalSessionId(engineKey) }
            reconcileLinks()
        }
    }

    /** Hangs up every tab. The engine keeps the shells for a later reattach. */
    fun close() {
        lock.withLock {
            wanted = false
            dialJob?.cancel()
            dialJob = null
            refreshJob?.cancel()
            refreshJob = null
            links.values.forEach { it.pause() }
            links.clear()
            activeLink = null
            _state.value = TermState.CLOSED
        }
    }

    /**
     * True while any tab is dialing or up — the terminal is doing something and
     * does not need to be poked.
     */
    fun isLive(): Boolean {
        if (!wanted) return false
        return lock.withLock {
            links.values.any {
                it.state.value == TermState.OPEN || it.state.value == TermState.CONNECTING
            }
        }
    }

    /**
     * Keystrokes to the active shell, exactly as typed: control characters are
     * bytes, not commands (Ctrl-C is 0x03). False when that tab is not up.
     */
    fun send(bytes: ByteArray): Boolean {
        if (bytes.isEmpty()) return false
        val link = lock.withLock { activeLink } ?: return false
        return link.send(bytes)
    }

    /** Tells every live shell its window changed, so full-screen programs redraw. */
    fun resize(cols: Int, rows: Int): Boolean {
        if (cols <= 0 || rows <= 0) return false
        // The view reports its size as soon as it is laid out, which is usually
        // before the streams are up. Keeping it means every shell is never left
        // at the default 80x24. Every tab gets the same size because every tab
        // is shown in the same view.
        pendingSize = cols to rows
        var sent = false
        lock.withLock {
            links.values.forEach { if (it.resize(cols, rows)) sent = true }
        }
        return sent
    }

    // =======================================================================
    // tab reconciliation
    // =======================================================================

    private suspend fun loadSavedTabs() {
        val config = try {
            settings.current()
        } catch (t: Throwable) {
            Log.w(TAG, "settings unreadable", t)
            return
        }
        // One snapshot for the binding and the reads: the address the tabs
        // belong to and the scope they are read under are the same decision,
        // and a switch landing between the two must not load the new engine's
        // address with the old engine's tabs (or the reverse).
        boundUrl = config.daemonUrl.trim().trimEnd('/')
        engineScope = EngineCatalog.engineScopeOf(boundUrl)
        val engineKey = engineScope
        val savedActive = try {
            settings.currentTerminalSessionId(engineKey)
        } catch (t: Throwable) {
            Log.w(TAG, "settings unreadable", t)
            ""
        }
        val savedIds = try {
            settings.currentTerminalSessionIds(engineKey)
        } catch (t: Throwable) {
            emptyList()
        }
        val savedPids = try {
            settings.currentTerminalSessionPids(engineKey)
        } catch (t: Throwable) {
            emptyMap()
        }
        // Tabs closed in an earlier process are still closed: their DELETE may
        // have been lost, and the engine's list is the only thing that can say
        // the shell is gone.
        try {
            closingIds.addAll(settings.currentTerminalClosedIds(engineKey))
        } catch (t: Throwable) {
            Log.w(TAG, "closed tab ids unreadable", t)
        }
        _activeSessionId.value = savedActive
        _sessions.value = savedIds
        _sessionPids.value = savedPids
    }

    /**
     * Aligns the tab list and pid labels with the engine's live shells.
     *
     * True when the engine answered; an engine too old to list counts as having
     * answered, and the saved tabs are left alone either way. False means nothing
     * was learned, and the caller must not dial on the strength of the saved ids:
     * a restarted engine holds nothing in memory, so attaching a saved id there
     * starts a brand-new shell under the tab the user thought was still running,
     * at a pid the tab does not name.
     *
     * A shell id is not a shell: dropping the ids the engine no longer reports is
     * what makes a reconnect land on the right shell — or on one new tab when
     * every shell really is gone.
     */
    private suspend fun syncSessions(): Boolean {
        var owed: List<String> = emptyList()
        // The binding this list will be saved under, taken before the call: a
        // switch during the round trip must not write the new engine's shells
        // into the old engine's scope (or dial them as the old engine's).
        val boundAtStart = boundUrl
        val engineKey = engineScope
        // Whether the stored address moved while the list was in flight. A
        // moved-away answer learns nothing usable here — the rebind restarts
        // the pass against the new binding — so it reads as "not answered".
        suspend fun movedAway(): Boolean =
            boundAtStart.isNotBlank() &&
                settings.current().daemonUrl.trim().trimEnd('/') != boundAtStart
        val answered = sessionSync.withLock {
            val rows = when (val shells = withTimeoutOrNull(5_000) { history.terminalShells() }) {
                is TerminalShells.Listed -> shells.rows
                // An engine that cannot list still answered: there is nothing to
                // learn from it, so the tabs the app already has stay as they are.
                TerminalShells.Unlisted -> return@withLock !movedAway()
                // The engine answered and refused the credential. That is not
                // silence: discovery has to trade a fresh session for this
                // engine, and the waiting text must say so.
                TerminalShells.AuthFailed -> {
                    syncFailure = TerminalShells.AuthFailed
                    return@withLock false
                }
                null, TerminalShells.Unreachable -> {
                    syncFailure = TerminalShells.Unreachable
                    return@withLock false
                }
            }
            if (movedAway()) return@withLock false

            val ids = mutableListOf<String>()
            val pids = mutableMapOf<String, Int>()
            val titles = mutableMapOf<String, String>()
            for (o in rows) {
                val id = o.optString("id").trim()
                // The engine already checks the pid; the alive flag keeps an
                // older engine's finished rows out of the tabs as well.
                if (id.isEmpty() || !o.optBoolean("alive", true)) continue
                ids += id
                val pid = o.optInt("pid", 0)
                if (pid > 0) pids[id] = pid
                val title = o.optString("title").trim()
                if (title.isNotEmpty()) titles[id] = title
            }

            // A closed shell can still be listed by the engine for a moment
            // (the DELETE is still in flight). Keeping it out
            // of the tab list is what stops a closed tab from reattaching; the
            // tombstone is dropped as soon as the engine agrees it is gone.
            val (done, stillListed) = splitClosed(ids.toSet(), closingIds.toSet())
            if (done.isNotEmpty()) {
                closingIds.removeAll(done)
                settings.saveTerminalClosedIds(engineKey, closingIds.sorted())
            }
            ids.removeAll(closingIds)
            // A shell created here while this list was in flight is missing
            // from the answer through no fault of its own. Keep it (and keep
            // it marked until a list names it) instead of letting the stale
            // answer close the tab the user just opened.
            lock.withLock {
                val local = links.values.filter { it.locallyCreated && it.id.isNotBlank() }
                local.forEach { if (it.id in ids) it.locallyCreated = false }
                val kept = keepLocalCreations(ids, local.map { it.id })
                ids.clear(); ids.addAll(kept)
            }
            pids.keys.retainAll(ids.toSet())
            titles.keys.retainAll(ids.toSet())

            // The engine's answer is the whole truth: persist it in one edit so
            // a crash between the list and the map cannot leave them
            // disagreeing. Unchanged polls do not write DataStore.
            if (settings.currentTerminalSessionIds(engineKey) != ids) {
                settings.saveTerminalSessionIds(engineKey, ids)
            }
            if (settings.currentTerminalSessionPids(engineKey) != pids) {
                settings.saveTerminalSessionPids(engineKey, pids)
            }
            _sessions.value = ids
            _sessionPids.value = pids
            _sessionTitles.value = titles

            val before = _activeSessionId.value
            // A brand-new shell that has not answered ready yet is an explicit
            // choice, not a missing active tab. Do not switch away from it when
            // the periodic list still lacks its id.
            val pendingNew = lock.withLock {
                activeLink?.id == "" && activeLink?.state?.value != TermState.ENDED
            }
            if (!pendingNew) {
                val active = before.ifBlank { settings.currentTerminalSessionId(engineKey) }
                _activeSessionId.value = when {
                    active.isNotBlank() && active in ids -> active
                    ids.isNotEmpty() -> ids.last()
                    else -> ""
                }
            }
            owed = stillListed
            true
        }
        if (!answered) return false

        // The engine still names a shell the user closed, so the close never
        // reached it — the window for that is an engine restart, and the holder
        // keeps the shell across one. Retrying here is what stops the closed tab from
        // coming back with the next list, or after the app is restarted. Laid
        // off the caller: a dial must not wait on shells that are on their way
        // out, and the next poll retries whatever a slow DELETE left behind.
        owed.forEach { id -> scope.launch { history.closeTerminal(id) } }
        return true
    }

    /**
     * Brings the live links in line with [sessions]: stale sockets are hung up,
     * missing tabs are attached, and the visible tab is kept if it still
     * exists.
     */
    private fun reconcileLinks() {
        lock.withLock {
            Log.i(TAG, "reconcileLinks(): wanted=$wanted ids=${_sessions.value.take(6)} links=${links.keys.take(6)}")
            if (!wanted) return
            val ids = _sessions.value

            // The engine no longer has these shells. Hang up the links; the shells
            // are already gone, so this only prevents dialing a dead id.
            links.values.toList().forEach { link ->
                if (link.id.isNotBlank() && link.id !in ids && !link.locallyCreated) {
                    link.pause()
                    links.remove(link.id)
                    if (activeLink === link) activeLink = null
                    sessionModes.remove(link.id)
                    _sessionPids.value = _sessionPids.value - link.id
                    _sessionTitles.value = _sessionTitles.value - link.id
                }
            }
            // A pending shell that failed to start cannot be retried by the list.
            links[""]?.let { link ->
                if (link.state.value == TermState.ENDED && link !== activeLink) {
                    link.pause()
                    links.remove("")
                }
            }

            if (ids.isEmpty()) {
                val pending = links[""]
                if (pending == null) {
                    if (!autoNew) return
                    val link = TabLink("", locallyCreated = true)
                    links[""] = link
                    activate(link)
                    link.open()
                } else {
                    if (pending.state.value == TermState.CLOSED) pending.open()
                    if (activeLink == null) activate(pending)
                }
                return
            }

            Log.i(TAG, "reconcile: sessions=${ids.size} ${ids.take(6)} links=${links.keys.take(6)} active=${activeLink?.id ?: "none"}")
            ids.forEach { id ->
                val link = links[id]
                when {
                    link == null -> {
                        Log.i(TAG, "reconcile: attaching $id (no link for it yet)")
                        createLink(id).open()
                    }
                    link.state.value == TermState.CLOSED -> {
                        Log.i(TAG, "reconcile: re-opening $id (link was CLOSED)")
                        link.open()
                    }
                }
            }

            val current = activeLink
            val chosen = when {
                current?.id == "" && current.state.value != TermState.ENDED -> current
                current != null && current.id in ids -> current
                _activeSessionId.value in ids -> links[_activeSessionId.value]
                else -> links[ids.last()]
            }
            activate(chosen)
        }
    }

    private fun createLink(id: String): TabLink {
        val link = TabLink(id)
        links[id] = link
        return link
    }

    private fun activate(link: TabLink?) {
        lock.withLock {
            if (activeLink === link) {
                publishActive()
                return
            }
            activeLink = link
            _activeSessionId.value = link?.id.orEmpty()
            publishActive()
            val id = link?.id.orEmpty()
            val engineKey = engineScope
            scope.launch {
                if (id.isBlank()) settings.clearTerminalSessionId(engineKey)
                else settings.saveTerminalSessionId(engineKey, id)
            }
        }
    }

    private fun publishActive() {
        lock.withLock {
            val link = activeLink
            _state.value = link?.state?.value ?: TermState.CLOSED
            _error.value = link?.error ?: 0
            _detail.value = link?.detail.orEmpty()
        }
    }

    /** A link changed one of its visible fields; mirror it when it is active. */
    private fun onLinkChanged(link: TabLink) {
        lock.withLock {
            if (activeLink === link) publishActive()
        }
    }

    private fun dropLink(link: TabLink, kill: Boolean) {
        val id = link.id
        link.pause()
        links.remove(id)
        if (activeLink === link) activeLink = null
        if (id.isNotBlank()) forgetClosed(id, kill)
    }

    /**
     * Forgets one tab and, when [kill] is set, ends its shell on the engine.
     * `kill = false` is a stream that went away while the shell stays alive —
     * a shell that exited on its own has nothing left to end.
     */
    private fun forgetClosed(id: String, kill: Boolean) {
        // Remember that this id is on its way out, so the next list poll cannot
        // attach it again while the engine is still tearing the shell down.
        if (kill) closingIds.add(id)
        _sessions.value = _sessions.value - id
        _sessionPids.value = _sessionPids.value - id
        _sessionTitles.value = _sessionTitles.value - id
        sessionModes.remove(id)
        val engineKey = engineScope
        scope.launch {
            settings.removeTerminalSessionId(engineKey, id)
            if (kill) {
                // Written before the DELETE is even attempted: if the engine is
                // restarting the DELETE is lost, and the held shell it should
                // have ended would otherwise come back as a tab after the next
                // list — or after the next launch.
                settings.addTerminalClosedId(engineKey, id)
                history.closeTerminal(id)
            }
        }
    }

    // =======================================================================
    // one tab's stream
    // =======================================================================

    /**
     * One shell and its room stream. Output goes to a channel that survives
     * reconnects; the panel owns the emulator that drains it.
     */
    private inner class TabLink(var id: String, var locallyCreated: Boolean = false) {
        // locallyCreated: this shell was asked for here and the engine's list
        // has not named it yet. A list poll that started before the shell
        // existed answers without its id; that stale answer must not close
        // the new tab. Cleared once a list actually names the id.
        /**
         * The scope this link dialled, so a ready frame is saved under the
         * engine that issued it even if the binding has since moved.
         */
        @Volatile
        var engineScope: String = ""

        val output = Channel<ByteArray>(Channel.UNLIMITED)
        private val _state = MutableStateFlow(TermState.CLOSED)
        val state: StateFlow<TermState> = _state

        @Volatile
        var error = 0
        @Volatile
        var detail = ""
        @Volatile
        var readyEvent: TermEvent.Ready? = null
        @Volatile
        var lastEvent: TermEvent? = null
        @Volatile
        var socket: RoomSocket? = null

        private var job: Job? = null

        fun setState(next: TermState) {
            if (_state.value == next) return
            _state.value = next
            onLinkChanged(this)
        }

        fun open() {
            job?.cancel()
            closeSocket()
            _state.value = TermState.CONNECTING
            onLinkChanged(this)
            job = scope.launch { dialLink(this@TabLink) }
        }

        fun pause() {
            job?.cancel()
            job = null
            closeSocket()
            _state.value = TermState.CLOSED
            onLinkChanged(this)
        }

        private fun closeSocket() {
            socket?.close()
            socket = null
        }

        fun send(bytes: ByteArray): Boolean {
            if (_state.value != TermState.OPEN) return false
            val ws = socket ?: return false
            return ws.send(bytes.toByteString())
        }

        fun resize(cols: Int, rows: Int): Boolean {
            if (_state.value != TermState.OPEN) return false
            val ws = socket ?: return false
            return ws.send(resizeFrame(cols, rows))
        }
    }

    /**
     * Opens one room stream for [link] and pumps it until the shell ends, the
     * stream drops, or this coroutine is cancelled.
     *
     * Every guarded update is a plain helper called from here, and the guard is
     * [lock] rather than `synchronized`: a monitor held inside a suspend
     * function's try/catch/finally is emitted without a catch-all covering the
     * monitor-held range, and ART's verifier rejects the class (VerifyError) the
     * first time a terminal is opened. The stream is closed once, after the
     * try/catch, on every exit path.
     */
    private suspend fun dialLink(link: TabLink) {
        val coroutine = currentCoroutineContext()
        var backoff = RETRY_MS
        // Give the first layout a chance to report the grid before reattaching
        // a full-screen program at a different size.
        withTimeoutOrNull(1_000L) { while (pendingSize == null) delay(16) }
        while (coroutine.isActive) {
            var readyAt: Long? = null
            val (cols, rows) = pendingSize ?: (80 to 24)
            var stream: RoomSocket? = null
            var ended = false
            var signedOut = false
            var cancelled: CancellationException? = null
            try {
                val config = settings.current()
                link.engineScope = EngineCatalog.engineScopeOf(config.daemonUrl)
                // No credential at all: neither the GitHub token presented
                // directly nor a traded session. A blank session token alone
                // proves nothing any more — the GitHub token opens the engine
                // by itself, so the gate has to ask what would actually be
                // presented.
                val credential = runCatchingCancellable { clientToken.get(settings) }
                    .getOrNull().orEmpty()
                if (credential.isBlank()) {
                    coroutine.ensureActive()
                    failNoToken(link)
                    signedOut = true
                } else {
                    val metadata = JSONObject().put("id", link.id).put("cols", cols).put("rows", rows)
                    val opened = room.socket(config.daemonUrl, credential, RoomChannel.TERM, metadata)
                    stream = opened
                    coroutine.ensureActive()
                    attachStream(link, opened)
                    val opening = withTimeoutOrNull(READY_TIMEOUT) { opened.receive() }
                        ?: throw IOException("no answer from the terminal")
                    var message: RoomMessage? = opening
                    var replayLogged = false
                    while (message != null) {
                        val bytes = message.bytes
                        val event = if (message.kind == RoomKind.TEXT) parseEvent(bytes.utf8()) else null
                        coroutine.ensureActive()
                        val applied = applyFrame(link, message, event, cols, rows)
                        if (applied.readyAt != null && readyAt == null) {
                        }
                        if (!replayLogged && message.kind == RoomKind.BINARY) {
                            replayLogged = true
                        }
                        if (applied.readyAt != null) readyAt = applied.readyAt
                        if (applied.ended) {
                            ended = true
                            break
                        }
                        if (readyAt == null) throw IOException("invalid terminal greeting")
                        message = opened.receive()
                    }
                    if (!ended) throw IOException("terminal stream closed")
                }
            } catch (e: CancellationException) {
                cancelled = e
            } catch (e: Exception) {
                Log.w(TAG, "terminal ${link.id}: ${e.message}")
                markDialFailed(link, e)
            }
            stream?.let { closeStream(link, it) }
            cancelled?.let { throw it }
            if (signedOut || ended) return
            val held = readyAt?.let { TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - it) } ?: 0L
            val (wait, next) = redialWaits(held, backoff)
            backoff = next
            delay(jitteredBackoff(wait, Random.nextDouble()))
        }
    }

    /** Not signed in: there is nothing to dial, and no redial. */
    private fun failNoToken(link: TabLink) {
        lock.withLock {
            link.error = R.string.terminal_no_address
            link.detail = "sign in to open a terminal"
            link.setState(TermState.CLOSED)
        }
    }

    private fun attachStream(link: TabLink, stream: RoomSocket) {
        lock.withLock {
            link.socket = stream
            link.detail = "waiting for the shell"
            onLinkChanged(link)
        }
    }

    /** One frame applied under [lock]: when the shell said ready, and whether it ended there. */
    private class FrameApplied(val readyAt: Long?, val ended: Boolean)

    private fun applyFrame(link: TabLink, message: RoomMessage, event: TermEvent?, cols: Int, rows: Int): FrameApplied {
        var readyAt: Long? = null
        var ended = false
        lock.withLock {
            when (event) {
                is TermEvent.Ready -> {
                    onReady(link, event)
                    readyAt = System.nanoTime()
                    sizeToResend(pendingSize, cols, rows)?.let { (latestCols, latestRows) ->
                        link.resize(latestCols, latestRows)
                    }
                }
                is TermEvent.Exit, is TermEvent.Failed -> {
                    link.lastEvent = event
                    link.setState(TermState.ENDED)
                    _events.trySend(TabEvent(link.id, checkNotNull(event)))
                    ended = true
                }
                null -> if (message.kind == RoomKind.BINARY) {
                    link.output.trySend(message.bytes.toByteArray())
                } else {
                    Log.w(TAG, "unreadable terminal frame: ${message.bytes.utf8().take(120)}")
                }
            }
        }
        return FrameApplied(readyAt, ended)
    }

    private fun closeStream(link: TabLink, stream: RoomSocket) {
        stream.close()
        lock.withLock { if (link.socket === stream) link.socket = null }
    }

    private fun markDialFailed(link: TabLink, e: Exception) {
        lock.withLock {
            link.error = if (e is RoomUpgradeException && isAuthFailure(e.status)) R.string.offline_auth else 0
            link.detail = e.message.orEmpty()
            link.setState(TermState.CONNECTING)
            onLinkChanged(link)
        }
    }

    private fun onReady(link: TabLink, ev: TermEvent.Ready) {
        val newId = ev.id
        lock.withLock {
            if (newId.isNotBlank() && link.id != newId) {
                val old = link.id
                if (old.isNotBlank() && links[old] === link) links.remove(old)
                if (links[""] === link) links.remove("")
                link.id = newId
                links[newId] = link
                _sessions.value = (_sessions.value + newId).distinct()
            }
            if (ev.pid > 0 && link.id.isNotBlank()) {
                _sessionPids.value = _sessionPids.value + (link.id to ev.pid)
            }
            link.readyEvent = ev
            link.lastEvent = ev
            link.error = 0
            link.detail = "shell ${ev.shell.ifBlank { "?" }} at ${ev.cwd}"
            if (activeLink === link) _activeSessionId.value = link.id
            publishActive()
        }
        if (newId.isNotBlank()) {
            val engineKey = link.engineScope.ifBlank { engineScope }
            scope.launch {
                settings.saveTerminalSessionId(engineKey, newId)
                settings.addTerminalSessionId(engineKey, newId)
                if (ev.pid > 0) settings.saveTerminalSessionPid(engineKey, newId, ev.pid)
                // A tab closed while this frame was in flight must not return
                // through the saved list. The flow writes are skipped when the
                // binding has moved on: they would repaint the new engine's
                // tabs with the old engine's saved list. The reads happen
                // before the lock — nothing suspends while it is held.
                val ids = settings.currentTerminalSessionIds(engineKey).filter { it !in closingIds }
                val pids = settings.currentTerminalSessionPids(engineKey)
                lock.withLock {
                    if (engineKey == engineScope) {
                        _sessions.value = keepLocalCreations(
                            ids,
                            links.values.filter { it.locallyCreated }.map { it.id },
                        )
                        _sessionPids.value = pids
                    }
                }
            }
        }
        link.setState(TermState.OPEN)
        _events.trySend(TabEvent(link.id, ev))
    }

    private fun drainEvents() {
        while (_events.tryReceive().isSuccess) { /* drop stale events */ }
    }

    companion object {
        /**
         * Ids the user closed on purpose, until the engine's list stops naming
         * them. A close sends a DELETE, which may still be in flight when the
         * next list poll can still report the shell, and without this the tab
         * came back right after it was closed. It is shared by every socket in
         * the process because the window is rebuilt on reopen, and an id is
         * only forgotten once the engine agrees it is gone.
         */
        private val closingIds: MutableSet<String> =
            java.util.concurrent.ConcurrentHashMap.newKeySet()

        /**
         * Splits the tombstones against the engine's list. An id the list no
         * longer names is closed for good and can be forgotten; one it still
         * names is owed another DELETE, because the first one did not land.
         */
        internal fun splitClosed(listed: Set<String>, closed: Set<String>): Pair<Set<String>, List<String>> {
            val owed = closed.filter { it in listed }
            return (closed - owed.toSet()) to owed
        }

    }
}

/**
 * Whether [newUrl] is a different binding than the one live links were
 * dialled under. A blank address on either side is no move at all: a blank
 * new address is discovery not having answered yet, and a blank bound one is
 * the first recording of the binding, with nothing to hang up.
 */
internal fun engineMoved(boundUrl: String, newUrl: String): Boolean {
    val cleanNew = newUrl.trim().trimEnd('/')
    val cleanBound = boundUrl.trim().trimEnd('/')
    if (cleanNew.isBlank() || cleanBound.isBlank()) return false
    return cleanNew != cleanBound
}

/**
 * What a dropped link waits before redialling, and what the wait after the drop
 * that follows it will be.
 *
 * [heldMillis] is how long the connection stayed up once the engine had answered
 * with ready. A link that held was a session, and whatever ended it — the phone
 * backgrounded, a tunnel restarted — says nothing about whether the engine wants
 * us back, so the next dial starts the curve again. A link let go seconds after
 * ready is the engine refusing the reattach politely; resetting for that turns
 * one refusal into a redial every [RETRY_MS] forever, so for those the curve
 * keeps growing up to [MAX_BACKOFF_MS], exactly as the failures before the
 * handshake do.
 */
internal fun redialWaits(heldMillis: Long, backoff: Long): Pair<Long, Long> =
    if (heldMillis >= LONG_SESSION_MS) {
        RETRY_MS to minOf(RETRY_MS * 2, MAX_BACKOFF_MS)
    } else {
        val wait = maxOf(backoff, RETRY_MS)
        wait to minOf(wait * 2, MAX_BACKOFF_MS)
    }

/**
 * The size the view measured after the open frame was already sent. A layout
 * can finish while the socket is being opened; resize() stores that size but
 * cannot send it until the stream is up.
 */
internal fun sizeToResend(
    pending: Pair<Int, Int>?,
    sentCols: Int,
    sentRows: Int,
): Pair<Int, Int>? = pending?.takeIf { (cols, rows) ->
    cols > 0 && rows > 0 && (cols != sentCols || rows != sentRows)
}

/** Parses one control frame; null when it is not one we know. */
internal fun parseEvent(text: String): TermEvent? {
    val f = try {
        JSONObject(text)
    } catch (_: Exception) {
        return null
    }
    return when (f.optString("type")) {
        "ready" -> TermEvent.Ready(
            shell = f.optString("shell"),
            cwd = f.optString("cwd"),
            cols = f.optInt("cols", 0),
            rows = f.optInt("rows", 0),
            id = f.optString("id"),
            pid = f.optInt("pid", 0),
        )
        "exit" -> TermEvent.Exit(f.optInt("code", 0))
        "error" -> TermEvent.Failed(f.optString("error"))
        else -> null
    }
}

/** `{"type":"resize","cols":100,"rows":30}` — both sizes are always sent. */
internal fun resizeFrame(cols: Int, rows: Int): String =
    JSONObject().put("type", "resize").put("cols", cols).put("rows", rows).toString()

/**
 * The engine's list, plus shells created here that no list has named yet.
 * A poll that started before a new shell existed answers without it; the
 * missing id means "not yet listed", not "gone", so the tab stays.
 */
internal fun keepLocalCreations(listed: List<String>, localCreated: List<String>): List<String> =
    listed + localCreated.filter { it.isNotBlank() && it !in listed }

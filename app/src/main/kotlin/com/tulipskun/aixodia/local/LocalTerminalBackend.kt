package com.tulipskun.aixodia.local

import android.content.Context
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.data.remote.TabEvent
import com.tulipskun.aixodia.data.remote.TermEvent
import com.tulipskun.aixodia.data.remote.TermState
import com.tulipskun.aixodia.data.remote.TerminalBackend
import com.tulipskun.aixodia.term.TerminalModes
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import java.io.ByteArrayOutputStream
import java.util.concurrent.ConcurrentHashMap

/**
 * The local runtime as a [TerminalBackend]: shells that live inside this
 * process, behind the same contract the engine's WebSocket tabs expose.
 *
 * Each tab is its own native runtime instance over the shared rootfs, so
 * `newSession` opens another shell instead of restarting the one on screen.
 * A pump drives every running guest on a timer — without it a guest only
 * advanced on keystrokes, and htop, `tail -f` or a streaming build froze
 * between them. Every guest step runs under [runMutex] on IO, so the pump,
 * keystrokes, resizes and tab operations can never drive an interpreter
 * from two threads at once.
 *
 * The tab count is remembered across process death and that many shells are
 * reopened on the next entry. The guests themselves cannot survive the
 * process — they are the process — so a restored tab is a fresh shell in
 * the same rootfs, not the program that was running.
 */
class LocalTerminalBackend(context: Context) : TerminalBackend {
    private val appContext = context.applicationContext
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val runMutex = Mutex()

    private val _state = MutableStateFlow(TermState.CLOSED)
    override val state: StateFlow<TermState> = _state
    private val _sessions = MutableStateFlow<List<String>>(emptyList())
    override val sessions: StateFlow<List<String>> = _sessions
    private val _sessionPids = MutableStateFlow<Map<String, Int>>(emptyMap())
    override val sessionPids: StateFlow<Map<String, Int>> = _sessionPids
    private val _sessionTitles = MutableStateFlow<Map<String, String>>(emptyMap())
    override val sessionTitles: StateFlow<Map<String, String>> = _sessionTitles
    private val _activeSessionId = MutableStateFlow("")
    override val activeSessionId: StateFlow<String> = _activeSessionId
    private val _error = MutableStateFlow(0)
    override val error: StateFlow<Int> = _error
    private val _detail = MutableStateFlow("")
    override val detail: StateFlow<String> = _detail

    private val _events = Channel<TabEvent>(Channel.UNLIMITED)
    override val events: Flow<TabEvent> = _events.receiveAsFlow()

    private val sessionModes = ConcurrentHashMap<String, TerminalModes>()

    /** One tab: a native instance, its output stream and its bookkeeping. */
    private class Session(val id: String) {
        val output = Channel<ByteArray>(Channel.UNLIMITED)

        @Volatile
        var handle: Long = 0L

        @Volatile
        var running = false

        @Volatile
        var readyEvent: TermEvent.Ready? = null

        @Volatile
        var lastEvent: TermEvent? = null
    }

    /** Tabs by id, plus their display order. */
    private val tabs = ConcurrentHashMap<String, Session>()
    private val tabOrder = java.util.concurrent.CopyOnWriteArrayList<String>()
    private var nextTabNumber = 1

    @Volatile
    private var pendingCols = 80

    @Volatile
    private var pendingRows = 24

    @Volatile
    private var opened = false

    /** Identity (DNS/timezone) is refreshed once per backend open. */
    @Volatile
    private var identityRefreshed = false

    /** Native DBT gate is applied once, before the first shell slice. */
    @Volatile
    private var nativeGateApplied = false

    private var pumpJob: Job? = null

    /**
     * A local shell is this process: if Android kills the process in the
     * background the guest dies with it, so the window holds the same
     * foreground service the remote tabs do.
     */
    override val keepProcessAlive: Boolean = true

    override fun rememberedModes(id: String): TerminalModes? =
        if (id.isBlank()) null else sessionModes[id]

    override fun rememberModes(id: String, modes: TerminalModes) {
        if (id.isNotBlank()) sessionModes[id] = modes
    }

    override fun outputFor(id: String): Flow<ByteArray>? =
        tabs[id]?.output?.receiveAsFlow()

    override fun tabReady(id: String): TermEvent.Ready? = tabs[id]?.readyEvent

    override fun lastEvent(id: String): TermEvent? = tabs[id]?.lastEvent

    override fun open() {
        if (opened) return
        opened = true
        scope.launch {
            runMutex.withLock {
                if (tabs.isEmpty()) {
                    // Restore as many shells as were open when the process
                    // last died; at least one, at most a sane handful.
                    val restore = savedTabCount().coerceIn(1, MAX_TABS)
                    repeat(restore) { createTabLocked(switchTo = it == 0) }
                }
            }
            startPump()
        }
    }

    override fun close() {
        opened = false
        pumpJob?.cancel()
        pumpJob = null
        scope.cancel()
        for (session in tabs.values) {
            session.running = false
            val h = session.handle
            session.handle = 0L
            if (h != 0L) runCatching { LocalRuntime.nativeDestroy(h) }
        }
        tabs.clear()
        tabOrder.clear()
        _sessions.value = emptyList()
        _activeSessionId.value = ""
        _state.value = TermState.CLOSED
    }

    override fun send(bytes: ByteArray): Boolean {
        val session = tabs[_activeSessionId.value] ?: return false
        if (session.handle == 0L || !session.running) return false
        scope.launch {
            runMutex.withLock {
                val h = session.handle
                if (h != 0L && session.running) {
                    LocalRuntime.nativeWriteStdin(h, bytes)
                    runSlicesLocked(session, sliceBudget = INPUT_SLICES)
                }
            }
        }
        return true
    }

    override fun resize(cols: Int, rows: Int): Boolean {
        pendingCols = cols.coerceAtLeast(0)
        pendingRows = rows.coerceAtLeast(0)
        // Every tab shares the grid size; background TUIs get the new
        // winsize too, so switching to one does not show a stale layout.
        scope.launch {
            runMutex.withLock {
                for (session in tabs.values) {
                    val h = session.handle
                    if (h != 0L && session.running) {
                        LocalRuntime.nativeSetWinsize(h, pendingCols, pendingRows)
                        runSlicesLocked(session, sliceBudget = INPUT_SLICES)
                    }
                }
            }
        }
        return true
    }

    override fun refreshSessions() = Unit

    override fun setAppVisible(visible: Boolean) = Unit

    override fun switchSession(id: String) {
        if (tabs.containsKey(id)) {
            _activeSessionId.value = id
            _state.value = stateFor(tabs.getValue(id))
        }
    }

    override fun newSession() {
        scope.launch {
            runMutex.withLock {
                if (tabs.size >= MAX_TABS) return@withLock
                createTabLocked(switchTo = true)
                saveTabCount()
            }
            startPump()
        }
    }

    override fun closeSession(id: String) {
        scope.launch {
            runMutex.withLock {
                val session = tabs.remove(id) ?: return@withLock
                tabOrder.remove(id)
                sessionModes.remove(id)
                destroyLocked(session)
                publishTabsLocked()
                if (_activeSessionId.value == id) {
                    val next = tabOrder.lastOrNull().orEmpty()
                    _activeSessionId.value = next
                    _state.value = tabs[next]?.let { stateFor(it) } ?: TermState.ENDED
                }
                saveTabCount()
            }
        }
    }

    private fun stateFor(session: Session): TermState = when {
        session.running -> TermState.OPEN
        session.lastEvent != null -> TermState.ENDED
        else -> TermState.CONNECTING
    }

    private fun publishTabsLocked() {
        _sessions.value = tabOrder.toList()
        _sessionPids.value = tabOrder.associateWith { 1 }
    }

    /** Caller holds [runMutex]. Creates a tab and starts its shell. */
    private suspend fun createTabLocked(switchTo: Boolean) {
        val id = if (nextTabNumber == 1 && tabs.isEmpty()) ID else "local-${nextTabNumber}"
        nextTabNumber++
        val session = Session(id)
        tabs[id] = session
        tabOrder += id
        publishTabsLocked()
        if (switchTo || _activeSessionId.value.isEmpty()) {
            _activeSessionId.value = id
        }
        startShellLocked(session)
        if (_activeSessionId.value == id) _state.value = stateFor(session)
    }

    /**
     * The pump: every tick, each running guest gets a bounded slice of
     * interpreter time. A guest blocked on stdin returns from its slice
     * immediately, so an idle shell costs almost nothing; a busy one
     * (htop repainting, a build) keeps moving without waiting for a key.
     * The tick budget is wall-clock, so input latency stays bounded no
     * matter how many tabs are spinning.
     */
    private fun startPump() {
        if (pumpJob?.isActive == true) return
        pumpJob = scope.launch {
            while (isActive && opened) {
                delay(PUMP_INTERVAL_MS)
                runMutex.withLock {
                    val deadline = System.nanoTime() + PUMP_BUDGET_NS
                    for (id in tabOrder.toList()) {
                        val session = tabs[id] ?: continue
                        if (!session.running) continue
                        runSlicesLocked(session, sliceBudget = PUMP_SLICES, deadlineNs = deadline)
                        if (System.nanoTime() >= deadline) break
                    }
                }
            }
        }
    }

    /** Caller holds [runMutex]. Installs the rootfs if needed, loads /bin/sh. */
    private suspend fun startShellLocked(session: Session) {
        session.running = false
        session.readyEvent = null
        session.lastEvent = null
        if (_activeSessionId.value == session.id) {
            _detail.value = ""
            _state.value = TermState.CONNECTING
        }

        val loadError = LocalRuntime.ensureLoaded().exceptionOrNull()
        if (loadError != null) {
            failLocked(session, "Failed to load local runtime: ${loadError.message ?: loadError}")
            return
        }
        if (!LocalRuntime.isInstalled(appContext) || RootfsInstaller.needsMigration(appContext)) {
            if (RootfsInstaller.needsMigration(appContext)) {
                emitLine(session, "Upgrading rootfs to the packaged generation (keeping /root and /home)...")
            }
            // Cancellation: closing the backend cancels [scope]; the
            // installer polls this between download chunks / tar entries
            // and abandons the staging tree, leaving any previous rootfs
            // untouched.
            val isCancelled = { !scope.isActive }
            val installResult = if (RootfsInstaller.hasBundledAsset(appContext)) {
                RootfsInstaller.extractFromAssets(appContext, isCancelled) { msg ->
                    emitLine(session, msg)
                }
            } else {
                RootfsInstaller.downloadAndExtract(appContext, isCancelled = isCancelled) { msg ->
                    emitLine(session, msg)
                }
            }
            val err = installResult.exceptionOrNull()
            if (err != null) {
                failLocked(session, "Rootfs install failed: ${err.message ?: err}")
                return
            }
            identityRefreshed = true // fresh install already injected identity
        } else if (!identityRefreshed) {
            // DNS servers and timezone change after install (network or
            // zone changes); re-inject once per open so the first shell
            // sees current values. Failure is non-fatal: the baked
            // fallback DNS stays in place.
            identityRefreshed = true
            RootfsInstaller.refreshIdentity(appContext)
                .onFailure { emitLine(session, "Identity refresh skipped: ${it.message ?: it}") }
        }
        // Native DBT gate: arm before the first guest slice (the
        // runtime reads it once per process). Probe denial leaves
        // tier-1 DBT running; say so in the terminal instead of
        // failing the shell.
        if (!nativeGateApplied) {
            nativeGateApplied = true
            val wantNative = runCatching { SettingsStore(appContext).nativeDbt() }
                .getOrDefault(false)
            if (wantNative) {
                val armed = runCatching { LocalRuntime.nativeSetNativeEnabled(true) }
                    .getOrDefault(false)
                emitLine(
                    session,
                    if (armed) "[aixodia] native DBT armed (W^X probe ok)"
                    else "[aixodia] native DBT unavailable (W^X probe denied); tier-1 DBT",
                )
            }
        }
        val h = LocalRuntime.nativeCreate(LocalRuntime.rootfsDir(appContext).absolutePath)
        if (h == 0L) {
            failLocked(session, "Failed to create local runtime instance.")
            return
        }
        session.handle = h
        LocalRuntime.nativeSetWinsize(h, pendingCols, pendingRows)
        val r = LocalRuntime.nativeRunElf(h, "/bin/sh", SLICE_STEPS)
        drainLocked(session)
        if (r != -5) {
            onGuestExitLocked(session, r)
            return
        }
        session.running = true
        val ready = TermEvent.Ready(
            shell = "/bin/sh",
            cwd = "/root",
            cols = pendingCols,
            rows = pendingRows,
            id = session.id,
            pid = 1,
        )
        session.readyEvent = ready
        if (_activeSessionId.value == session.id) _state.value = TermState.OPEN
        _events.trySend(TabEvent(session.id, ready))
        // The first slice may already have produced a prompt; keep going
        // until the guest blocks for input or exits.
        runSlicesLocked(session, sliceBudget = INPUT_SLICES)
    }

    /**
     * Caller holds [runMutex]. Runs slices until the guest blocks, exits,
     * or the budget is spent. A slice that produced output earns another:
     * a program printing a screenful should not wait for the next tick.
     */
    private fun runSlicesLocked(
        session: Session,
        sliceBudget: Int,
        deadlineNs: Long = Long.MAX_VALUE,
    ) {
        val h = session.handle
        if (h == 0L || !session.running) return
        LocalRuntime.nativeSetWinsize(h, pendingCols, pendingRows)
        var slices = 0
        while (slices++ < sliceBudget && session.handle == h && session.running) {
            val r = LocalRuntime.nativeRun(h, SLICE_STEPS)
            val produced = drainLocked(session)
            if (r != -5) {
                onGuestExitLocked(session, r)
                return
            }
            if (!produced && slices >= MIN_SLICES) break
            if (slices >= MIN_SLICES && System.nanoTime() >= deadlineNs) break
        }
    }

    /** Returns true when the guest had output waiting. */
    private fun drainLocked(session: Session): Boolean {
        val h = session.handle
        if (h == 0L) return false
        val stdout = LocalRuntime.nativeDrainStdout(h)
        if (stdout.isEmpty()) return false
        session.output.trySend(normalizeCrlf(stdout))
        return true
    }

    private fun onGuestExitLocked(session: Session, result: Int) {
        session.running = false
        val event = if (result == -6) {
            TermEvent.Failed("local runtime fault")
        } else {
            TermEvent.Exit(result.coerceAtLeast(0))
        }
        session.lastEvent = event
        if (_activeSessionId.value == session.id) _state.value = TermState.ENDED
        _events.trySend(TabEvent(session.id, event))
    }

    private fun failLocked(session: Session, message: String) {
        emitLine(session, message)
        val event = TermEvent.Failed(message)
        session.lastEvent = event
        if (_activeSessionId.value == session.id) {
            _detail.value = message
            _state.value = TermState.ENDED
        }
        _events.trySend(TabEvent(session.id, event))
    }

    private fun destroyLocked(session: Session) {
        session.running = false
        val h = session.handle
        session.handle = 0L
        if (h != 0L) LocalRuntime.nativeDestroy(h)
    }

    private fun emitLine(session: Session, text: String) {
        session.output.trySend(normalizeCrlf((text + "\n").toByteArray(Charsets.UTF_8)))
    }

    private fun savedTabCount(): Int =
        appContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .getInt(KEY_TAB_COUNT, 1)

    private fun saveTabCount() {
        appContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .edit()
            .putInt(KEY_TAB_COUNT, tabs.size.coerceAtLeast(1))
            .apply()
    }

    companion object {
        const val ID = "local"
        private const val MAX_TABS = 8
        private const val SLICE_STEPS = 200_000
        private const val MIN_SLICES = 4
        private const val INPUT_SLICES = 200
        private const val PUMP_SLICES = 60
        private const val PUMP_INTERVAL_MS = 50L
        private const val PUMP_BUDGET_NS = 40_000_000L
        private const val PREFS = "local_terminal"
        private const val KEY_TAB_COUNT = "tab_count"
    }
}

private fun normalizeCrlf(bytes: ByteArray): ByteArray {
    val out = ByteArrayOutputStream(bytes.size + 16)
    var prev: Byte = 0
    for (b in bytes) {
        if (b == 10.toByte() && prev != 13.toByte()) {
            out.write(13)
        }
        out.write(b.toInt())
        prev = b
    }
    return out.toByteArray()
}

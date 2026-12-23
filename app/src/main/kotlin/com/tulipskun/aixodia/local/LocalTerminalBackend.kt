package com.tulipskun.aixodia.local

import android.content.Context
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
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import java.io.ByteArrayOutputStream
import java.util.concurrent.ConcurrentHashMap

/**
 * The local runtime as a [TerminalBackend]: the one shell that lives inside
 * this process, behind the same contract the engine's WebSocket tabs expose.
 *
 * There is exactly one tab. Leaving the window destroys the guest (unlike a
 * remote shell, it has no host to keep it), and "new shell" starts it over.
 * Every guest step runs under [runMutex] on IO, so keystrokes, resizes and a
 * restart can never drive the interpreter from two threads at once.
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

    private val outputChannel = Channel<ByteArray>(Channel.UNLIMITED)
    private val sessionModes = ConcurrentHashMap<String, TerminalModes>()

    @Volatile
    private var handle: Long = 0L

    @Volatile
    private var running = false

    @Volatile
    private var pendingCols = 80

    @Volatile
    private var pendingRows = 24

    @Volatile
    private var opened = false

    @Volatile
    private var readyEvent: TermEvent.Ready? = null

    @Volatile
    private var lastEventValue: TermEvent? = null

    private var startJob: Job? = null

    override fun rememberedModes(id: String): TerminalModes? =
        if (id.isBlank()) null else sessionModes[id]

    override fun rememberModes(id: String, modes: TerminalModes) {
        if (id.isNotBlank()) sessionModes[id] = modes
    }

    override fun outputFor(id: String): Flow<ByteArray>? =
        if (id == ID) outputChannel.receiveAsFlow() else null

    override fun tabReady(id: String): TermEvent.Ready? =
        readyEvent.takeIf { id == ID }

    override fun lastEvent(id: String): TermEvent? =
        lastEventValue.takeIf { id == ID }

    override fun open() {
        if (opened) return
        opened = true
        startJob = scope.launch {
            runMutex.withLock { startShellLocked() }
        }
    }

    override fun close() {
        opened = false
        running = false
        scope.cancel()
        val h = handle
        handle = 0L
        if (h != 0L) runCatching { LocalRuntime.nativeDestroy(h) }
        _state.value = TermState.CLOSED
    }

    override fun send(bytes: ByteArray): Boolean {
        val h = handle
        if (h == 0L || !running) return false
        scope.launch {
            runMutex.withLock {
                if (handle == h && running) {
                    LocalRuntime.nativeWriteStdin(h, bytes)
                    runSlicesLocked(h)
                }
            }
        }
        return true
    }

    override fun resize(cols: Int, rows: Int): Boolean {
        pendingCols = cols.coerceAtLeast(0)
        pendingRows = rows.coerceAtLeast(0)
        if (running) kick()
        return true
    }

    override fun refreshSessions() = Unit

    override fun setAppVisible(visible: Boolean) = Unit

    override fun switchSession(id: String) {
        if (id == ID) _activeSessionId.value = ID
    }

    override fun newSession() {
        scope.launch {
            runMutex.withLock {
                destroyLocked()
                startShellLocked()
            }
        }
    }

    override fun closeSession(id: String) {
        if (id != ID) return
        running = false
        readyEvent = null
        lastEventValue = null
        _sessions.value = emptyList()
        _activeSessionId.value = ""
        _state.value = TermState.ENDED
        scope.launch {
            runMutex.withLock { destroyLocked() }
        }
    }

    private fun kick() {
        scope.launch {
            runMutex.withLock {
                val h = handle
                if (h != 0L && running) runSlicesLocked(h)
            }
        }
    }

    /** Caller holds [runMutex]. Installs the rootfs if needed, loads /bin/sh. */
    private suspend fun startShellLocked() {
        running = false
        readyEvent = null
        lastEventValue = null
        _sessions.value = listOf(ID)
        _activeSessionId.value = ID
        _detail.value = ""
        _state.value = TermState.CONNECTING

        val loadError = LocalRuntime.ensureLoaded().exceptionOrNull()
        if (loadError != null) {
            failLocked("Failed to load local runtime: ${loadError.message ?: loadError}")
            return
        }
        if (!LocalRuntime.isInstalled(appContext)) {
            val installResult = if (RootfsInstaller.hasBundledAsset(appContext)) {
                RootfsInstaller.extractFromAssets(appContext) { msg -> emitLine(msg) }
            } else {
                RootfsInstaller.downloadAndExtract(appContext) { msg -> emitLine(msg) }
            }
            val err = installResult.exceptionOrNull()
            if (err != null) {
                failLocked("Rootfs install failed: ${err.message ?: err}")
                return
            }
        }
        val h = LocalRuntime.nativeCreate(LocalRuntime.rootfsDir(appContext).absolutePath)
        if (h == 0L) {
            failLocked("Failed to create local runtime instance.")
            return
        }
        handle = h
        LocalRuntime.nativeSetWinsize(h, pendingCols, pendingRows)
        val r = LocalRuntime.nativeRunElf(h, "/bin/sh", 200_000)
        drainLocked(h)
        if (r != -5) {
            onGuestExitLocked(r)
            return
        }
        running = true
        val ready = TermEvent.Ready(
            shell = "/bin/sh",
            cwd = "/root",
            cols = pendingCols,
            rows = pendingRows,
            id = ID,
            pid = 1,
        )
        readyEvent = ready
        _state.value = TermState.OPEN
        _events.trySend(TabEvent(ID, ready))
        // The first slice may already have produced a prompt; keep going
        // until the guest blocks for input or exits.
        runSlicesLocked(h)
    }

    /** Caller holds [runMutex]. Runs slices until the guest blocks or exits. */
    private fun runSlicesLocked(h: Long) {
        LocalRuntime.nativeSetWinsize(h, pendingCols, pendingRows)
        var guard = 0
        while (guard++ < 200 && handle == h && running) {
            val r = LocalRuntime.nativeRun(h, 200_000)
            drainLocked(h)
            if (r != -5) {
                onGuestExitLocked(r)
                return
            }
        }
    }

    private fun drainLocked(h: Long) {
        val stdout = LocalRuntime.nativeDrainStdout(h)
        if (stdout.isNotEmpty()) {
            outputChannel.trySend(normalizeCrlf(stdout))
        }
    }

    private fun onGuestExitLocked(result: Int) {
        running = false
        val event = if (result == -6) {
            TermEvent.Failed("local runtime fault")
        } else {
            TermEvent.Exit(result.coerceAtLeast(0))
        }
        lastEventValue = event
        _state.value = TermState.ENDED
        _events.trySend(TabEvent(ID, event))
    }

    private fun failLocked(message: String) {
        emitLine(message)
        val event = TermEvent.Failed(message)
        lastEventValue = event
        _detail.value = message
        _state.value = TermState.ENDED
        _events.trySend(TabEvent(ID, event))
    }

    private fun destroyLocked() {
        running = false
        val h = handle
        handle = 0L
        if (h != 0L) LocalRuntime.nativeDestroy(h)
    }

    private fun emitLine(text: String) {
        outputChannel.trySend(normalizeCrlf((text + "\n").toByteArray(Charsets.UTF_8)))
    }

    companion object {
        const val ID = "local"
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

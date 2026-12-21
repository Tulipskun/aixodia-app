package com.tulipskun.aixodia.local

import android.content.Context
import android.util.Log
import com.tulipskun.aixodia.R
import com.tulipskun.aixodia.data.remote.TabEvent
import com.tulipskun.aixodia.data.remote.TermEvent
import com.tulipskun.aixodia.data.remote.TermState
import com.tulipskun.aixodia.term.TerminalModes
import com.tulipskun.aixodia.ui.terminal.TerminalBackend
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.util.concurrent.ConcurrentHashMap

private const val TAG = "LocalTerminal"

/** Steps the emulated CPU takes per slice while the shell waits for input. */
private const val STEP_SLICE = 50_000

/** How long a slice waits for stdin/stdout progress, in ms. */
private const val SLICE_WAIT_MS = 200L

/**
 * The on-device shell, behind the same [TerminalBackend] the engine socket
 * implements, so the terminal window is one window for both.
 *
 * The shell is continuous, like the engine's: a native instance is created
 * once, `/bin/sh` is started in it exactly once, and from then on this class
 * only steps the CPU in slices and drains stdout — input written between
 * slices is what the shell reads next. (Running the ELF to completion per
 * screenful, as the old local screen did, ends the shell at the first prompt:
 * nothing typed after that is ever read.)
 *
 * Resize cannot ioctl anything (there is no real pty; the guest reads stdin
 * from the instance buffer): the measured grid is recorded for the emulator,
 * and the guest keeps whatever size it booted with. Faking a size with
 * injected `stty` text was considered and rejected — it would type into the
 * user's shell.
 */
class LocalTerminalBackend(private val context: Context) : TerminalBackend {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val _state = MutableStateFlow(TermState.CLOSED)
    override val state: StateFlow<TermState> = _state
    private val _error = MutableStateFlow(0)
    override val error: StateFlow<Int> = _error
    private val _detail = MutableStateFlow("")
    override val detail: StateFlow<String> = _detail
    private val _activeSessionId = MutableStateFlow(LOCAL_ID)
    override val activeSessionId: StateFlow<String> = _activeSessionId
    private val _sessions = MutableStateFlow(listOf(LOCAL_ID))
    override val sessions: StateFlow<List<String>> = _sessions
    private val _sessionPids = MutableStateFlow<Map<String, Int>>(emptyMap())
    override val sessionPids: StateFlow<Map<String, Int>> = _sessionPids
    private val _sessionTitles = MutableStateFlow<Map<String, String>>(emptyMap())
    override val sessionTitles: StateFlow<Map<String, String>> = _sessionTitles

    private val _events = Channel<TabEvent>(Channel.UNLIMITED)
    override val events: Flow<TabEvent> = _events.receiveAsFlow()

    private val output = Channel<ByteArray>(Channel.UNLIMITED)
    private val modes = ConcurrentHashMap<String, TerminalModes>()

    @Volatile
    private var handle: Long = 0L
    @Volatile
    private var running = false
    private var job: Job? = null

    @Volatile
    private var gridCols = 80
    @Volatile
    private var gridRows = 24
    override fun outputFor(id: String): Flow<ByteArray>? =
        if (id == LOCAL_ID || id.isBlank()) output.receiveAsFlow() else null

    override fun tabReady(id: String): TermEvent.Ready? = readyEvent

    override fun lastEvent(id: String): TermEvent? = lastEvent

    override fun rememberedModes(id: String): TerminalModes? = modes[id]

    override fun rememberModes(id: String, modes: TerminalModes) {
        this.modes[id] = modes
    }

    override fun send(bytes: ByteArray): Boolean {
        val h = handle
        if (h == 0L || !running) return false
        scope.launch(Dispatchers.IO) { LocalRuntime.nativeWriteStdin(h, bytes) }
        return true
    }

    override fun resize(cols: Int, rows: Int): Boolean {
        if (cols <= 0 || rows <= 0) return false
        gridCols = cols
        gridRows = rows
        return handle != 0L && running
    }

    override fun newSession() {
        // One on-device shell: "new" means restart it in place.
        stopShell()
        startShell()
    }

    override fun closeSession(id: String) {
        if (id == LOCAL_ID) stopShell()
    }

    override fun switchSession(id: String) {
        _activeSessionId.value = LOCAL_ID
    }

    override fun refreshSessions() = Unit

    override fun setAppVisible(visible: Boolean) = Unit

    override fun open() {
        if (job?.isActive == true) return
        job = scope.launch { boot() }
    }

    private var readyEvent: TermEvent.Ready? = null
    private var lastEvent: TermEvent? = null

    private fun fail(detailText: String, errorRes: Int) {
        _detail.value = detailText
        _error.value = errorRes
        lastEvent = TermEvent.Failed(detailText)
        _state.value = TermState.ENDED
        _events.trySend(TabEvent(LOCAL_ID, TermEvent.Failed(detailText)))
    }

    private suspend fun boot() {
        _state.value = TermState.CONNECTING
        _detail.value = "starting the local shell" 
        LocalRuntime.ensureLoaded().onFailure { err ->
            fail("Failed to load local runtime: ${err.message ?: err}", R.string.terminal_no_address)
            return
        }
        if (!LocalRuntime.isInstalled(context)) {
            _detail.value = "installing the local rootfs…"
            val installResult = withContext(Dispatchers.IO) {
                if (RootfsInstaller.hasBundledAsset(context)) {
                    RootfsInstaller.extractFromAssets(context) { msg -> emitLine(msg) }
                } else {
                    RootfsInstaller.downloadAndExtract(context) { msg -> emitLine(msg) }
                }
            }
            installResult.onFailure { err ->
                fail("Rootfs install failed: ${err.message ?: err}", R.string.terminal_no_address)
                return
            }
        }
        startShell()
    }

    private fun emitLine(text: String) {
        output.trySend((text.replace("\n", "\r\n") + "\r\n").toByteArray(Charsets.UTF_8))
    }

    private fun startShell() {
        if (running) return
        scope.launch {
            val rootfs = LocalRuntime.rootfsDir(context).absolutePath
            val h = withContext(Dispatchers.IO) { LocalRuntime.nativeCreate(rootfs) }
            if (h == 0L) {
                fail("Failed to create local runtime instance.", R.string.terminal_no_address)
                return@launch
            }
            handle = h
            running = true
            readyEvent = TermEvent.Ready(
                shell = "/bin/sh",
                cwd = "/",
                cols = gridCols,
                rows = gridRows,
                id = LOCAL_ID,
                pid = 0,
            )
            _error.value = 0
            _detail.value = "local shell"
            _state.value = TermState.OPEN
            _events.trySend(TabEvent(LOCAL_ID, checkNotNull(readyEvent)))
            // The continuous loop: step a slice, drain whatever the shell
            // printed, repeat. Input lands between slices via send().
            var idleSlices = 0
            while (running) {
                val before = System.nanoTime()
                withContext(Dispatchers.IO) {
                    LocalRuntime.nativeRunElf(h, "/bin/sh", STEP_SLICE)
                }
                val stdout = withContext(Dispatchers.IO) { LocalRuntime.nativeDrainStdout(h) }
                if (stdout.isNotEmpty()) {
                    idleSlices = 0
                    output.trySend(normalizeCrlf(stdout))
                } else {
                    idleSlices++
                }
                // Pace the spin: a slice with nothing to do waits briefly
                // instead of burning a core stepping an idle prompt.
                val elapsedMs = (System.nanoTime() - before) / 1_000_000
                val wait = SLICE_WAIT_MS - elapsedMs
                if (wait > 0) kotlinx.coroutines.delay(wait)
            }
            Log.i(TAG, "local shell loop ended after $idleSlices idle slices")
        }
    }

    private fun stopShell() {
        running = false
        val h = handle
        handle = 0L
        if (h != 0L) scope.launch(Dispatchers.IO) { LocalRuntime.nativeDestroy(h) }
        _state.value = TermState.CLOSED
    }

    /** Tears the shell down for good (window host disposal). */
    fun close() {
        stopShell()
        job?.cancel()
        scope.coroutineContext[kotlinx.coroutines.Job]?.cancel()
    }

    private fun normalizeCrlf(bytes: ByteArray): ByteArray {
        val out = java.io.ByteArrayOutputStream(bytes.size + 16)
        var prev: Byte = 0
        for (b in bytes) {
            if (b == 10.toByte() && prev != 13.toByte()) out.write(13)
            out.write(b.toInt())
            prev = b
        }
        return out.toByteArray()
    }

    companion object {
        const val LOCAL_ID = "local"
    }
}

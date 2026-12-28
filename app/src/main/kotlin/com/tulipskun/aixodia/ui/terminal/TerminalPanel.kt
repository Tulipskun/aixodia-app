@file:OptIn(androidx.compose.foundation.ExperimentalFoundationApi::class)

package com.tulipskun.aixodia.ui.terminal

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.view.Gravity
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.LinearLayout
import androidx.activity.compose.BackHandler
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.LocalIndication
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.PressInteraction
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.DeleteSweep
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Keyboard
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalDrawerSheet
import androidx.compose.material3.ModalNavigationDrawer
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberDrawerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.ComposeView
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick as semanticsOnClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextOverflow
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.rememberUpdatedState
import com.tulipskun.aixodia.HapticStrength
import com.tulipskun.aixodia.LocalHapticStrength
import com.tulipskun.aixodia.R
import com.tulipskun.aixodia.vibrateHaptic
import com.tulipskun.aixodia.data.remote.TermEvent
import com.tulipskun.aixodia.data.remote.TermState
import com.tulipskun.aixodia.data.remote.TerminalBackend
import com.tulipskun.aixodia.term.KeyMods
import com.tulipskun.aixodia.term.TerminalEmulator
import com.tulipskun.aixodia.term.TerminalKeys
import com.tulipskun.aixodia.term.TerminalLiveService
import com.tulipskun.aixodia.term.TerminalOutput
import com.tulipskun.aixodia.term.TerminalView
import com.tulipskun.aixodia.ui.display.drawerFloorGuard
import com.tulipskun.aixodia.ui.theme.AIxodiaTheme
import com.tulipskun.aixodia.ui.theme.Palette
import java.io.ByteArrayOutputStream
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.yield
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * The panel's surfaces, named for what they are in a terminal: the page nearly black,
 * the bar a step above it, and a hairline where the two meet. The values come from the
 * theme's one palette, so a terminal here and a card there cannot drift apart.
 */
private val Ink = Palette.page
private val InkRaised = Palette.surface2
private val InkLine = Palette.line
private val InkSeam = Palette.lineStrong
private val InkActive = Palette.surface3
private val InkText = Palette.ink
private val KeyActiveFill = Palette.surface3
private val KeyActiveText = Palette.ink

/** The arrow glyphs draw smaller than the same size of word, so they carry a size up. */

/** A pressed state layer is a step above the bar it sits on. */
private val KeyPressedFill = Palette.surface3
private val InkDim = Palette.muted
private val Signal = Palette.signal
private val Warn = Palette.warn
private val Danger = Palette.danger

/**
 * A held arrow starts repeating after the first pause, then fires once per
 * repeat window. The first pause is the keyboard's: long enough that a quick
 * tap never doubles, short enough that a held arrow feels live.
 */
private const val WRITE_CHUNK = 16 * 1024

/** How long a just-entered alternate screen may stay blank before the resize bounce asks the program to repaint. */
private const val ALT_BLANK_CHECK_MS = 150L

/** How long after entering the terminal to wait for its replay to land the alternate screen before giving up the blank check. */
private const val ALT_ENTRY_TIMEOUT_MS = 5_000L

private const val KEY_REPEAT_FIRST_MS = 400L
private const val KEY_REPEAT_MS = 100L

/**
 * The parts of the terminal that must outlive the window.
 *
 * Going back to the chat hides the terminal, but its shells and WebSockets stay
 * attached. The grids have to stay too: a new [TerminalEmulator] would be blank
 * until the shell printed again, so returning would look like a reconnect to a
 * fresh page even though the same shell never went away. This holder is created
 * once per screen and handed to every composition of [TerminalWindow].
 */
class TerminalUiState(private val socket: TerminalBackend) {
    /** One emulator per tab, kept across hide/show. Main thread only. */
    val emulators = mutableMapOf<String, TerminalEmulator>()

    /** The view currently drawing (null while the window is hidden). */
    var view: TerminalView? = null

    /** The visible tab's grid when the window was last hidden. */
    var active: TerminalEmulator? = null

    /** The last measured size, so a tab built while hidden already fits. */
    var grid: Pair<Int, Int>? = null



    /** OSC titles and working directories, by tab id. */
    val titles = mutableMapOf<String, String>()
    val cwds = mutableMapOf<String, String>()

    /** Told when a tab's OSC title changes, so the chrome can show it. */
    var onTitle: ((id: String, title: String) -> Unit)? = null

    /**
     * One output per tab. Replies an emulator owes its shell — a DSR, a DA,
     * a graphics OK — must go down that tab's wire, not whichever tab
     * happens to be on screen; a background tab answering a query into the
     * foreground shell typed garbage at its prompt.
     */
    private fun outputFor(id: String): TerminalOutput = object : TerminalOutput {
        override fun write(bytes: ByteArray) {
            if (id.isBlank() || id == socket.activeSessionId.value) {
                socket.send(bytes)
            } else {
                // The backend contract sends to the active tab only; a
                // background tab's reply waits rather than landing in the
                // wrong shell. Its program re-asks or times out.
            }
        }

        override fun onScreenChanged() {
            view?.onContentChanged()
        }

        override fun onTitleChanged(title: String) {
            if (id.isNotBlank()) {
                titles[id] = title
                onTitle?.invoke(id, title)
            }
        }

        override fun onClipboard(text: String) {
            val ctx = view?.context ?: return
            val cm = ctx.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                ?: return
            cm.setPrimaryClip(ClipData.newPlainText("terminal", text))
        }

        override fun onClipboardQuery(selection: String): String? {
            // Only while the window is up: a hidden terminal's program does
            // not get to read the clipboard unseen.
            val ctx = view?.context ?: return null
            val cm = ctx.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                ?: return null
            val clip = cm.primaryClip ?: return null
            if (clip.itemCount == 0) return null
            return clip.getItemAt(0).coerceToText(ctx)?.toString()
        }

        override fun onCwdChanged(path: String) {
            if (id.isNotBlank()) cwds[id] = path
        }

        override fun onNotification(title: String, body: String) {
            val ctx = view?.context ?: return
            val text = listOf(title, body).filter { it.isNotBlank() }.joinToString(": ")
            if (text.isNotBlank()) {
                android.widget.Toast.makeText(ctx, text, android.widget.Toast.LENGTH_LONG).show()
            }
        }
    }

    /** A placeholder size until the view is measured and reports the real one. */
    val placeholder = TerminalEmulator(80, 24, outputFor(""))

    fun emulatorFor(id: String): TerminalEmulator = emulators.getOrPut(id) {
        if (id.isBlank()) {
            placeholder
        } else {
            TerminalEmulator(80, 24, outputFor(id)).also { em ->
                // Reattaching to a session that is already running: put its
                // modes back before the engine's replay lands, so a full-screen
                // program keeps its alternate screen and a swipe stays a wheel.
                socket.rememberedModes(id)?.let(em::applyModes)
                grid?.let { (cols, rows) -> em.resize(cols, rows) }
            }
        }
    }

    private val pumpJobs = mutableMapOf<String, Job>()

    /**
     * Drains every tab's bytes into its grid, one job per tab, started once
     * and kept across session-list changes. Restarting every pump whenever
     * the list changed put two collectors on one output channel, and a
     * channel hands each byte to exactly one of them — output split between
     * a dying collector and its replacement.
     */
    fun ensurePumps(sessions: List<String>, scope: CoroutineScope) {
        val gone = pumpJobs.keys - sessions.toSet()
        for (id in gone) {
            pumpJobs.remove(id)?.cancel()
        }
        for (id in sessions) {
            if (pumpJobs[id]?.isActive == true) continue
            pumpJobs[id] = scope.launch {
                var output = socket.outputFor(id)
                // A tab is listed from the saved state before its link starts.
                // Wait for the link rather than silently dropping its replay.
                while (output == null) {
                    delay(50)
                    output = socket.outputFor(id)
                }
                // Let the view report its real grid before building a new
                // emulator, so the engine's first replay is laid out at the
                // size it will actually be drawn at. A view that never measures
                // still gets the placeholder after a second.
                var waitedForSize = 0L
                while (grid == null && waitedForSize < 1_000L) {
                    delay(16)
                    waitedForSize += 16
                }
                pumpTabOutput(output, emulatorFor(id))
            }
        }
    }
}

/**
 * A terminal on the machine the engine runs on, sliding in over the chat.
 *
 * The rendering and the emulation are the app's own — a native [TerminalView]
 * drawing a [TerminalEmulator] — so a finger is a mouse click, a key is a byte,
 * and nothing stands between the socket and the screen. Every tab owns its own
 * connection and emulator: switching tabs never redials, and every tab keeps
 * running while another is on screen.
 *
 * The shell is the engine's, on the engine's host — this is the phone looking at
 * that machine, not a shell on the phone.
 */
@Composable
fun TerminalWindow(
    socket: TerminalBackend,
    ui: TerminalUiState,
    /** The system back button: leave the window, the shells still running. */
    onLeave: () -> Unit,
    haptics: HapticStrength = HapticStrength.LIGHT,
    debugMode: Boolean = false,
    terminalFontSize: Float = 13f,
    terminalCursorStyle: Int = 0,
    keyboardHeightPx: Int = 0,
    onKeyboardHeightSettled: (Int) -> Unit = {},
) {
    val state by socket.state.collectAsStateWithLifecycle()
    val errorRes by socket.error.collectAsStateWithLifecycle()
    val detail by socket.detail.collectAsStateWithLifecycle()
    val activeSessionId by socket.activeSessionId.collectAsStateWithLifecycle()
    val sessionTitles by socket.sessionTitles.collectAsStateWithLifecycle()
    // Collected once, at the window, so the drawer and its list are drawn from
    // the same snapshot instead of each subscribing for itself.
    val sessions = socket.sessions.collectAsStateWithLifecycle()
    val pids = socket.sessionPids.collectAsStateWithLifecycle()
    // OSC 0/2 titles, fed by the emulators; the backend's own titles (the
    // engine's) win when it has one.
    val oscTitles = remember { mutableStateOf<Map<String, String>>(emptyMap()) }
    DisposableEffect(ui) {
        ui.onTitle = { id, title -> oscTitles.value = oscTitles.value + (id to title) }
        onDispose { ui.onTitle = null }
    }
    val activeTitle = sessionTitles[activeSessionId]?.takeIf { it.isNotBlank() }
        ?: oscTitles.value[activeSessionId].orEmpty()
    val context = LocalContext.current

    var ready by remember { mutableStateOf<TermEvent.Ready?>(null) }
    var ended by remember { mutableStateOf<TermEvent?>(null) }

    // The view is created by Compose, the holder by the screen; each needs the
    // other, so the live view is also stored in the holder the emulators read.
    val terminalView = remember { mutableStateOf<TerminalView?>(null) }
    // The footer is its own composition inside the AndroidView factory, so
    // the strength reaches its keys through an updated state rather than
    // the first composition's capture.
    val hapticsNow by rememberUpdatedState(haptics)
    val keyboardSettledNow by rememberUpdatedState(onKeyboardHeightSettled)
    LaunchedEffect(haptics) { terminalView.value?.hapticStrength = haptics }
    LaunchedEffect(keyboardHeightPx) { terminalView.value?.cachedKeyboardHeightPx = keyboardHeightPx }
    LaunchedEffect(terminalFontSize) { terminalView.value?.setFontSize(terminalFontSize) }
    LaunchedEffect(terminalCursorStyle) { terminalView.value?.forcedCursorStyle = terminalCursorStyle }
    val ctrlOn = remember { mutableStateOf(false) }
    val altOn = remember { mutableStateOf(false) }
    val shiftOn = remember { mutableStateOf(false) }
    val atBottom = remember { mutableStateOf(true) }
    val selecting = remember { mutableStateOf(false) }
    val verticalDrag = remember { mutableStateOf(false) }
    // Two ways to reach the shell. Command mode (the default, and how this
    // screen has always worked) puts the keyboard in the box below and sends a
    // whole line on Enter. Direct mode hands the keyboard to the grid instead,
    // so every keystroke goes straight to the pty as typed — what a full
    // keyboard or a `less`-style program needs. The engine takes raw bytes
    // either way; only which surface holds the IME changes here.
    val directInput = remember { mutableStateOf(false) }

    // The drawer's drag is refused across the footer: a thumb hooking sideways
    // over the keys or the command field is reaching for those, not for the
    // menu. Over the grid the swipe is full width. It is measured from the
    // bottom of the window rather than as the footer's own height, because with
    // the keyboard up the field is lifted a whole IME inset off the bottom, and
    // only its top says where the refusal has to end.
    var footerBandPx by remember { mutableStateOf(0) }

    // TalkBack cannot see a custom-canvas terminal: the grid is drawn with no
    // nodes at all, so the whole screen was silent and a screen-reader user
    // could type into output they could not read. The visible rows are mirrored
    // into the view's content description while the window is open; the keys
    // stay the only controls, which is the same surface a sighted reader has.
    val spokenRows = remember { mutableStateOf("") }
    LaunchedEffect(ui.active) {
        while (true) {
            spokenRows.value = ui.active?.buffer?.spokenTail().orEmpty()
            delay(700)
        }
    }

    // One emulator per tab, not one for the window. A tab keeps receiving its
    // shell's bytes while another tab is on screen, so switching only swaps
    // which grid the view draws — no redial, no replay, no blank page.
    val emulators = ui.emulators
    val placeholder = ui.placeholder

    fun emulatorFor(id: String): TerminalEmulator = ui.emulatorFor(id)

    DisposableEffect(Unit) {
        // The foreground service keeps the process and every tab's socket alive
        // while the terminal has tabs. It is started here, on the first open,
        // and deliberately not stopped when the window is hidden: going back to
        // the chat must not hang up a live shell.
        if (socket.keepProcessAlive) TerminalLiveService.start(context)
        socket.open()
        onDispose {
            // The shell outlives this window; its modes must outlive it too.
            val id = socket.activeSessionId.value
            if (id.isNotBlank()) {
                emulators[id]?.let { socket.rememberModes(id, it.snapshotModes()) }
            }
            // The window is only being hidden (back to chat) or the whole
            // screen is going away; ChatScreen owns the sockets, keeps every
            // tab attached across the hide and closes them only when the whole
            // screen is disposed. Tearing them down here is what made returning
            // to the terminal redial and lose the screen.
            if (ui.view === terminalView.value) ui.view = null
        }
    }

    // Backgrounding is intentionally cheap: the foreground service keeps the
    // process and every WebSocket alive, so START does not redial. It only
    // stops the tab-list poll while the window is not visible and asks for one
    // fresh list when the user comes back.
    val lifecycleOwner = LocalLifecycleOwner.current
    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_START -> {
                    // If the system stopped the service while the task was
                    // still around, coming back restores the foreground
                    // protection before any socket is touched.
                    if (socket.keepProcessAlive) TerminalLiveService.start(context)
                    socket.setAppVisible(true)
                }
                Lifecycle.Event.ON_STOP -> socket.setAppVisible(false)
                else -> Unit
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }

    LaunchedEffect(Unit) {
        socket.events.collect { tabEvent ->
            // Inactive tabs keep running, but their exit banners belong to
            // those tabs. Only the visible one drives this screen.
            if (tabEvent.sessionId != socket.activeSessionId.value) return@collect
            when (val ev = tabEvent.event) {
                is TermEvent.Ready -> {
                    ready = ev
                    ended = null
                    // A new stream starts on a fresh page. Repaint the whole
                    // grid as soon as it is up instead of waiting for the first
                    // byte that happens to change a cell; a reconnect's replay
                    // can otherwise leave the old frame visible below it.
                    terminalView.value?.post { terminalView.value?.redrawAll() }
                }

                else -> ended = ev
            }
        }
    }

    // Shells can be killed (or opened from another phone) while this window is
    // up. Re-read the engine's live list periodically so a dead tab disappears
    // and a freed/replaced id is never offered for reattach.
    LaunchedEffect(Unit) {
        while (true) {
            delay(5_000)
            socket.refreshSessions()
        }
    }

    // Every open tab is drained by TerminalUiState.pump, owned by the screen so
    // a hidden terminal keeps its grids current. Switching to a tab therefore
    // shows the live screen at once instead of reattaching and replaying.

    // One-shot blank check, run only when the terminal is entered or the
    // app returns from Recents — never as a standing poll. A replay that
    // only clears and re-enters the alternate screen leaves it blank
    // until the program redraws itself, and its same-size kick is not
    // always enough to make it; if it is still blank shortly after the
    // alternate screen lands, bounce the width so the resize is real.
    val blankCheckScope = rememberCoroutineScope()

    fun checkBlankAltOnce() {
        blankCheckScope.launch {
            val deadlineNs = System.nanoTime() + ALT_ENTRY_TIMEOUT_MS * 1_000_000L
            while (System.nanoTime() < deadlineNs) {
                val em = terminalView.value?.emulator()
                if (em != null && em.alternateScreen) {
                    delay(ALT_BLANK_CHECK_MS)
                    if (em.alternateScreen && em.buffer.lines.all { it.isBlank() }) {
                        val (cols, rows) = ui.grid ?: (80 to 24)
                        if (cols > 1) {
                            socket.resize(cols - 1, rows)
                            delay(90)
                            socket.resize(cols, rows)
                        }
                    }
                    return@launch
                }
                delay(50)
            }
        }
    }

    LaunchedEffect(lifecycleOwner) {
        lifecycleOwner.lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            checkBlankAltOnce()
        }
    }

    // Bind the visible tab. Switching is only an emulator swap: every tab's
    // socket and grid stayed alive while it was in the background.
    LaunchedEffect(activeSessionId) {
        val id = activeSessionId
        ready = if (id.isBlank()) null else socket.tabReady(id)
        ended = if (id.isBlank()) {
            null
        } else {
            socket.lastEvent(id)?.takeIf { it !is TermEvent.Ready }
        }
        val em = if (id.isBlank()) placeholder else emulatorFor(id)
        ui.active = em
        terminalView.value?.setEmulator(em)
        terminalView.value?.scrollToBottom()
        checkBlankAltOnce()
    }

    val currentOnLeave by rememberUpdatedState(onLeave)
    val drawerState = rememberDrawerState(DrawerValue.Closed)
    val drawerScope = rememberCoroutineScope()

    // Leaving the window leaves the terminal running: every shell stays on the
    // engine with its WebSocket attached, so coming back lands on the same tabs.
    // There is no action here that ends them — a shell is ended from the drawer
    // one tab at a time, by holding the row that names it. BackHandler callbacks
    // run newest-first, so this one is layered above the chat screen's own
    // handler; that one only fires if this one is not composed.
    BackHandler {
        if (drawerState.isOpen || drawerState.targetValue != DrawerValue.Closed) {
            drawerScope.launch { drawerState.close() }
        } else {
            currentOnLeave()
        }
    }

    val restart = {
        ended = null
        ready = null
        terminalView.value?.scrollToBottom()
        terminalView.value?.keepSoftKeyboardIfShown()
        socket.newSession()
    }
    val closeSession: (String) -> Unit = { id ->
        ended = null
        ready = null
        terminalView.value?.scrollToBottom()
        terminalView.value?.keepSoftKeyboardIfShown()
        // The grid belongs to a shell that is gone, so it goes with it.
        ui.emulators.remove(id)
        socket.closeSession(id)
    }
    val status = statusLine(state, errorRes, ready, ended) +
        (if (detail.isNotBlank() && state != TermState.OPEN) "  ·  $detail" else "")

    // The terminal itself is still one platform ViewGroup, but the chrome no
    // longer sits above it: the session controls live in a drawer so the shell
    // gets the whole page. A left-to-right swipe anywhere over the page opens
    // it; one begun on the keys or the command field does not.
    ModalNavigationDrawer(
        drawerState = drawerState,
        // The drawer's own drag is the one Material wrote — it follows the
        // finger and needs real travel to settle open. Once the terminal has
        // locked a gesture to the vertical axis the drawer steps aside
        // completely, since a sideways drift halfway through a scroll must not
        // become a menu swipe, and it does the same while text is selected.
        // Which of those drags it is allowed to see at all is decided by the
        // guard on the surface below: none begun on the footer.
        gesturesEnabled = drawerState.isOpen ||
            (!selecting.value && !verticalDrag.value),
        drawerContent = {
            ModalDrawerSheet(
                drawerContainerColor = MaterialTheme.colorScheme.surfaceContainerLow,
                drawerContentColor = MaterialTheme.colorScheme.onSurface,
                drawerTonalElevation = 0.dp,
                modifier = Modifier.width(300.dp),
            ) {
                TerminalSidebar(
                    sessions = sessions.value,
                    pids = pids.value,
                    activeSessionId = activeSessionId,
                    status = status,
                    state = state,
                    title = activeTitle,
                    onRestart = {
                        drawerScope.launch { drawerState.close() }
                        restart()
                    },
                    onCloseSession = { id ->
                        drawerScope.launch { drawerState.close() }
                        closeSession(id)
                    },
                    onPickSession = {
                        socket.switchSession(it)
                        drawerScope.launch { drawerState.close() }
                    },
                    onLeave = {
                        drawerScope.launch { drawerState.close() }
                        currentOnLeave()
                    },
                    onDismiss = { drawerScope.launch { drawerState.close() } },
                    debugMode = debugMode,
                    stateText = {
                        val bound = terminalView.value
                        buildString {
                            append(bound?.debugState() ?: "no view bound")
                            append("\nbound emulator is placeholder: ")
                            append((bound?.emulator() === ui.placeholder).toString())
                            append("\nactive grid is placeholder: ")
                            append((ui.active === ui.placeholder).toString())
                        }
                    },
                )
            }
        },
    ) {
        Box(
            Modifier
                .fillMaxSize()
                .background(Ink)
                // The guard moves nothing: it only refuses a sideways drag begun
                // on the footer, so the grid keeps its scroll, its selection and
                // its long press, a swipe from anywhere else on the page still
                // drives the drawer with the finger, and the keys and the command
                // field keep the thumb over them.
                .drawerFloorGuard(
                    drawerState,
                    bottomReservedPx = footerBandPx,
                    enabled = !selecting.value && !verticalDrag.value,
                ),
        ) {
            AndroidView(
                modifier = Modifier
                    .fillMaxSize()
                    // The system bars set the floor and the ceiling. The nav bar
                    // keeps its strip or it covers the composer.
                    .windowInsetsPadding(WindowInsets.safeDrawing)
                    .semantics { contentDescription = spokenRows.value },
                factory = { ctx ->
                    val root = LinearLayout(ctx).apply {
                        orientation = LinearLayout.VERTICAL
                        setBackgroundColor(Ink.toArgb())
                    }

                    // The terminal takes every pixel above the keys, so the grid
                    // always matches the visible area. Session controls live in
                    // the drawer instead of eating a header row.
                    val header = ComposeView(ctx).apply {
                        setContent {
                            MaterialTheme {
                                var searchOpen by remember { mutableStateOf(false) }
                                var query by remember { mutableStateOf("") }
                                var found by remember { mutableStateOf(0) }
                                var current by remember { mutableStateOf(0) }
                                Column(Modifier.fillMaxWidth().background(InkRaised)) {
                                    Row(
                                        modifier = Modifier.fillMaxWidth().height(46.dp).padding(horizontal = 4.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        IconButton(onClick = { drawerScope.launch { drawerState.open() } }) {
                                            Icon(Icons.Default.Menu, contentDescription = "Sessions", tint = InkText)
                                        }
                                        Box(Modifier.size(8.dp).clip(CircleShape).background(statusColor(state)))
                                        Spacer(Modifier.width(8.dp))
                                        val idx = sessions.value.indexOf(activeSessionId)
                                        val title = activeTitle.ifBlank {
                                            if (idx >= 0) "Shell ${idx + 1}" else "Terminal"
                                        }
                                        Text(title, color = InkText, fontSize = 14.sp, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                                        IconButton(onClick = { searchOpen = !searchOpen; if (!searchOpen) { terminalView.value?.clearSearch(); found = 0; current = 0 } }) {
                                            Icon(Icons.Default.Search, contentDescription = "Search", tint = InkText)
                                        }
                                        IconButton(onClick = { socket.newSession() }) {
                                            Icon(Icons.Default.Add, contentDescription = "New shell", tint = InkText)
                                        }
                                        IconButton(onClick = { currentOnLeave() }) {
                                            Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Leave terminal", tint = InkText)
                                        }
                                    }
                                    if (searchOpen) {
                                        Row(
                                            modifier = Modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 4.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                        ) {
                                            OutlinedTextField(
                                                value = query,
                                                onValueChange = {
                                                    query = it
                                                    found = terminalView.value?.search(it) ?: 0
                                                    current = if (found > 0) 1 else 0
                                                },
                                                modifier = Modifier.weight(1f),
                                                singleLine = true,
                                                placeholder = { Text("Search output", fontSize = 13.sp) },
                                            )
                                            Text("$current/$found", color = InkText, fontSize = 12.sp, modifier = Modifier.padding(horizontal = 6.dp))
                                            TextButton(onClick = { current = terminalView.value?.stepSearch(false) ?: 0 }) { Text("Prev") }
                                            TextButton(onClick = { current = terminalView.value?.stepSearch(true) ?: 0 }) { Text("Next") }
                                            TextButton(onClick = { terminalView.value?.jumpPrompt(false) }) { Text("Prompt ↑") }
                                            TextButton(onClick = { terminalView.value?.jumpPrompt(true) }) { Text("Prompt ↓") }
                                        }
                                    }
                                    HorizontalDivider(color = InkLine, thickness = 0.5.dp)
                                    if (state != TermState.OPEN) {
                                        Row(
                                            modifier = Modifier.fillMaxWidth().background(Warn.copy(alpha = 0.14f)).padding(start = 12.dp, end = 4.dp, top = 2.dp, bottom = 2.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                        ) {
                                            Text(status, color = InkText, fontSize = 12.sp, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                                            TextButton(onClick = { socket.newSession() }) { Text("Retry") }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    root.addView(header, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))

                    val middle = FrameLayout(ctx)
                    val view = TerminalView(ctx).apply {
                        setBackgroundColor(Ink.toArgb())
                        hapticStrength = haptics
                        fontSizeSp = terminalFontSize.coerceIn(10f, 24f)
                        forcedCursorStyle = terminalCursorStyle
                        cachedKeyboardHeightPx = keyboardHeightPx
                        this.onKeyboardHeightSettled = { px -> keyboardSettledNow(px) }
                        setEmulator(ui.active ?: placeholder)
                        inputSink = { socket.send(it) }
                        onResize = { cols, rows ->
                            ui.grid = cols to rows
                            socket.resize(cols, rows)
                            emulators.values.toList().forEach { em ->
                                if (em.columns != cols || em.rows != rows) em.resize(cols, rows)
                            }
                        }
                        onScrollChanged = { atBottom.value = it }
                        onSelectionChanged = { selecting.value = it }
                        onVerticalDrag = { verticalDrag.value = it }
                        onModsConsumed = {
                            // The view has spent its latch; keep the chips in step.
                            ctrlOn.value = false
                            altOn.value = false
                            shiftOn.value = false
                        }
                        // In direct mode a tap on the grid raises the terminal's
                        // own keyboard, so keys typed now land in the shell. In
                        // command mode a tap stays inert, as it has always been:
                        // the grid deliberately must not take the field's IME.
                        onUserInteraction = { if (directInput.value) showSoftKeyboard() }
                        requestFocus()
                        terminalView.value = this
                        ui.view = this
                    }
                    middle.addView(
                        view,
                        FrameLayout.LayoutParams(
                            ViewGroup.LayoutParams.MATCH_PARENT,
                            ViewGroup.LayoutParams.MATCH_PARENT,
                        ),
                    )

                    // Only while there is history above: a terminal at the prompt
                    // needs no button. It is a sibling of the terminal inside the
                    // same FrameLayout, so it rides above it without Compose layers.
                    val scrollDown = ComposeView(ctx).apply {
                        setContent {
                            AIxodiaTheme {
                                if (!atBottom.value) {
                                    Box(Modifier.padding(end = 12.dp, bottom = 12.dp)) {
                                        Surface(
                                            color = InkRaised,
                                            shape = CircleShape,
                                            border = BorderStroke(0.5.dp, InkLine),
                                            shadowElevation = 4.dp,
                                            modifier = Modifier
                                                .clip(CircleShape)
                                                .clickable {
                                                    view.scrollToBottom()
                                                    view.keepSoftKeyboardIfShown()
                                                },
                                        ) {
                                            Box(Modifier.size(44.dp), contentAlignment = Alignment.Center) {
                                                Icon(
                                                    Icons.Default.KeyboardArrowDown,
                                                    contentDescription = "Scroll to bottom",
                                                    tint = InkText,
                                                )
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    middle.addView(
                        scrollDown,
                        FrameLayout.LayoutParams(
                            ViewGroup.LayoutParams.WRAP_CONTENT,
                            ViewGroup.LayoutParams.WRAP_CONTENT,
                            Gravity.BOTTOM or Gravity.END,
                        ),
                    )

                    root.addView(
                        middle,
                        LinearLayout.LayoutParams(
                            ViewGroup.LayoutParams.MATCH_PARENT,
                            0,
                            1f,
                        ),
                    )

                    // The keys and the composer are the floor. They stay under the
                    // thumb and out of the terminal's way, and the terminal scrolls
                    // the whole grid instead of pushing the composer around.
                    val footer = ComposeView(ctx).apply {
                        setContent {
                            AIxodiaTheme {
                                val composerField = remember { mutableStateOf(TextFieldValue("")) }
                                Column {
                                    CompositionLocalProvider(LocalHapticStrength provides hapticsNow) {
                                    TerminalKeys(
                                        ctrlOn = ctrlOn.value,
                                        altOn = altOn.value,
                                        shiftOn = shiftOn.value,
                                        onCtrl = {
                                            val v = !ctrlOn.value
                                            ctrlOn.value = v
                                            view.setLatchedMods(v, altOn.value, shiftOn.value)
                                            view.keepSoftKeyboardIfShown()
                                        },
                                        onAlt = {
                                            val v = !altOn.value
                                            altOn.value = v
                                            view.setLatchedMods(ctrlOn.value, v, shiftOn.value)
                                            view.keepSoftKeyboardIfShown()
                                        },
                                        onShift = {
                                            val v = !shiftOn.value
                                            shiftOn.value = v
                                            view.setLatchedMods(ctrlOn.value, altOn.value, v)
                                            view.keepSoftKeyboardIfShown()
                                        },
                                        onKey = { bytes ->
                                            val pending = composerField.value.text
                                            if (pending.isNotEmpty() && bytes.size == 1 && bytes[0] == '\r'.code.toByte()) {
                                                socket.send((pending.replace('\n', '\r') + "\r").toByteArray())
                                                composerField.value = TextFieldValue("")
                                                ctrlOn.value = false
                                                altOn.value = false
                                                shiftOn.value = false
                                                view.setLatchedMods(false, false, false)
                                            } else {
                                                // Through the view, so the latch is spent and
                                                // the chips un-light with it.
                                                view.sendChord(bytes)
                                            }
                                            // Tapping a key must not take the keyboard with it.
                                            view.keepSoftKeyboardIfShown()
                                        },
                                        onCursor = { final ->
                                            view.sendBarCursor(final)
                                            view.keepSoftKeyboardIfShown()
                                        },
                                    )
                                    }
                                    TerminalComposer(
                                        socket = socket,
                                        field = composerField.value,
                                        onFieldChange = { composerField.value = it },
                                        directInput = directInput.value,
                                        onToggleDirect = {
                                            // The switch changes which surface owns
                                            // the keyboard; it is not a request to
                                            // put the keyboard away. Raising the
                                            // grid's IME is left to the effect below,
                                            // because a request made here is answered
                                            // by a field that is about to be removed
                                            // from the layout.
                                            directInput.value = !directInput.value
                                        },
                                        mods = KeyMods(ctrlOn.value, altOn.value, shiftOn.value),
                                        onModsConsumed = {
                                            ctrlOn.value = false
                                            altOn.value = false
                                            shiftOn.value = false
                                            view.setLatchedMods(false, false, false)
                                        },
                                        onSend = {
                                            if (ctrlOn.value || altOn.value || shiftOn.value) {
                                                ctrlOn.value = false
                                                altOn.value = false
                                                shiftOn.value = false
                                                view.setLatchedMods(false, false, false)
                                            }
                                        },
                                    )
                                    // Whichever surface the switch hands the keyboard
                                    // to keeps it: going direct raises the grid's, and
                                    // the composer raises its own when it comes back.
                                    // This runs after the recomposition that swapped
                                    // them — asking earlier is answered by the field
                                    // that the swap is about to remove. The first
                                    // layout is skipped: a terminal does not open with
                                    // a keyboard over it.
                                    var switched by remember { mutableStateOf(false) }
                                    LaunchedEffect(directInput.value) {
                                        if (!switched) {
                                            switched = true
                                            return@LaunchedEffect
                                        }
                                        // keepSoftKeyboard, not showSoftKeyboard: the
                                        // field that just left the layout still holds
                                        // the IME, and the system answers its removal
                                        // by hiding the keyboard a moment after this
                                        // effect runs. The delayed re-show is what
                                        // outlasts that.
                                        if (directInput.value) view.keepSoftKeyboard()
                                    }
                                }
                            }
                        }
                    }
                    // Every re-layout of the floor is reported upward, so the
                    // band ends at the keys and the field rather than running
                    // down through them: the composer grows with a multi-line
                    // command and the whole footer rides up when the keyboard
                    // arrives, and neither is a reach for the menu.
                    footer.addOnLayoutChangeListener { v, _, _, _, _, _, _, _, _ ->
                        val inWindow = IntArray(2)
                        v.getLocationInWindow(inWindow)
                        footerBandPx = (v.rootView.height - inWindow[1]).coerceAtLeast(0)
                    }
                    root.addView(
                        footer,
                        LinearLayout.LayoutParams(
                            ViewGroup.LayoutParams.MATCH_PARENT,
                            ViewGroup.LayoutParams.WRAP_CONTENT,
                        ),
                    )

                    root
                },
            )

            LaunchedEffect(terminalView.value) {
                terminalView.value?.requestFocus()
            }
        }
    }
}

/**
 * Feeds one tab's bytes into its emulator without making the shell wait for a
 * frame. Every tab has its own pump, so a busy background tab cannot add
 * latency to the one on screen.
 */
private suspend fun pumpTabOutput(
    output: Flow<ByteArray>,
    emulator: TerminalEmulator,
) = coroutineScope {
    val pending = ByteArrayOutputStream(8 * 1024)
    val lock = Any()
    val arrived = Channel<Unit>(Channel.CONFLATED)
    val pump = launch {
        output.collect { bytes ->
            synchronized(lock) { pending.write(bytes) }
            arrived.trySend(Unit)
        }
    }
    try {
        while (true) {
            arrived.receive()
            delay(4)
            val batch = synchronized(lock) {
                val b = pending.toByteArray()
                pending.reset()
                b
            }
            if (batch.isEmpty()) continue
            // Parsing stays on the main thread — the emulator hands each change
            // straight to the view — but a large `cat` no longer blocks a whole
            // frame: the batch is fed in slices and the thread yields between
            // them, so frames land while a build log scrolls.
            //
            // The batch is written to the end even if this pump is cancelled
            // mid-way (a session list change replaces it): the bytes are
            // already drained out of the channel, so abandoning the rest of
            // the batch would leave the grid showing the replay's reset with
            // none of its content — a blank screen until the shell happens
            // to print again.
            withContext(NonCancellable + Dispatchers.Main) {
                var at = 0
                while (at < batch.size) {
                    val end = minOf(at + WRITE_CHUNK, batch.size)
                    emulator.write(batch.copyOfRange(at, end))
                    at = end
                    if (at < batch.size) yield()
                }
            }
        }
    } finally {
        pump.cancel()
        // Whatever the collector had already taken off the channel into the
        // pending buffer still belongs on the grid, in order, before the
        // replacement pump (if any) starts feeding the next batch.
        val rest = synchronized(lock) {
            val b = pending.toByteArray()
            pending.reset()
            b
        }
        if (rest.isNotEmpty()) {
            withContext(NonCancellable + Dispatchers.Main) {
                var at = 0
                while (at < rest.size) {
                    val end = minOf(at + WRITE_CHUNK, rest.size)
                    emulator.write(rest.copyOfRange(at, end))
                    at = end
                    if (at < rest.size) yield()
                }
            }
        }
    }
}

/**
 * The drawer's one screen: which shells there are and how to get another, then
 * why the link looks the way it does, then the way out.
 *
 * It reads as a navigation drawer, not a card laid on the page: a header that
 * names the place and carries the dismiss control, one scrollable body of
 * labelled sections, and a pinned footer. The session list is the first
 * section because it is what the thumb comes for, and a tab is closed by
 * holding it rather than by a button of its own: the row already names the
 * shell, so a second control that means "close the one you were just looking
 * at" only asks to be mis-tapped. Leaving is not closing — the footer says
 * where it goes and that the shells keep running.
 */
@Composable
internal fun TerminalSidebar(
    sessions: List<String>,
    pids: Map<String, Int>,
    activeSessionId: String,
    status: String,
    state: TermState,
    title: String,
    onRestart: () -> Unit,
    onCloseSession: (String) -> Unit,
    onPickSession: (String) -> Unit,
    onLeave: () -> Unit,
    onDismiss: () -> Unit,
    debugMode: Boolean = false,
    stateText: () -> String = { "" },
) {
    // The tab a hold picked out, kept with the words that name it so the
    // confirmation can say which shell is about to stop.
    var pendingClose by remember { mutableStateOf<Pair<String, String>?>(null) }
    var showState by remember { mutableStateOf(false) }

    Column(
        Modifier
            .fillMaxHeight()
            .fillMaxWidth()
            .windowInsetsPadding(WindowInsets.safeDrawing)
            .padding(start = 16.dp, end = 10.dp, top = 10.dp, bottom = 10.dp),
    ) {
        // The header names the place and gives the sheet its own way out. A
        // modal drawer must be dismissable without knowing the swipe.
        Row(verticalAlignment = Alignment.CenterVertically) {
            Surface(
                color = MaterialTheme.colorScheme.surfaceContainerHigh,
                shape = MaterialTheme.shapes.medium,
                modifier = Modifier.size(44.dp),
            ) {
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    Icon(
                        Icons.Default.Terminal,
                        contentDescription = null,
                        tint = Signal,
                        modifier = Modifier.size(22.dp),
                    )
                }
            }
            Spacer(Modifier.width(12.dp))
            Column(Modifier.weight(1f)) {
                Text(
                    stringResource(R.string.terminal),
                    style = MaterialTheme.typography.titleLarge,
                    fontWeight = FontWeight.SemiBold,
                    color = MaterialTheme.colorScheme.onSurface,
                )
                Spacer(Modifier.height(2.dp))
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Box(
                        Modifier
                            .size(7.dp)
                            .clip(CircleShape)
                            .background(statusColor(state)),
                    )
                    Spacer(Modifier.width(6.dp))
                    Text(
                        statusLabel(state),
                        style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
            IconButton(
                onClick = onDismiss,
                modifier = Modifier.size(44.dp),
            ) {
                Icon(
                    Icons.Default.Close,
                    contentDescription = stringResource(R.string.terminal_dismiss),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }

        Spacer(Modifier.height(10.dp))
        // The sheet is the page here too: one hairline under the header, the
        // same line the console draws between two darks.
        HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f))
        Spacer(Modifier.height(10.dp))

        // What the running program calls itself (OSC 0/2). tmux answers the
        // program itself and keeps the title, so it lives here beside the shell
        // rather than on a bar of its own over the grid.
        if (title.isNotBlank()) {
            Surface(
                color = MaterialTheme.colorScheme.surfaceContainerHigh,
                shape = MaterialTheme.shapes.medium,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(Modifier.padding(horizontal = 14.dp, vertical = 10.dp)) {
                    Text(
                        stringResource(R.string.terminal_window),
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Spacer(Modifier.height(4.dp))
                    Text(
                        title,
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurface,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            Spacer(Modifier.height(12.dp))
        }

        Column(
            Modifier
                .weight(1f)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState()),
        ) {
            SectionLabel(
                label = stringResource(R.string.terminal_sessions),
                count = sessions.size,
            )
            Spacer(Modifier.height(8.dp))
            NewSessionButton(onClick = onRestart, modifier = Modifier.fillMaxWidth())
            Spacer(Modifier.height(10.dp))
            TerminalSessionList(
                sessions = sessions,
                pids = pids,
                active = activeSessionId,
                onPicked = onPickSession,
                onLongPressed = { id, label -> pendingClose = id to label },
            )

            Spacer(Modifier.height(18.dp))
            SectionLabel(label = stringResource(R.string.terminal_connection))
            Spacer(Modifier.height(8.dp))
            Surface(
                color = MaterialTheme.colorScheme.surfaceContainerHigh,
                shape = MaterialTheme.shapes.medium,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Text(
                    status.ifBlank { "—" },
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurface,
                    maxLines = 3,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                )
            }
        }

        Spacer(Modifier.height(8.dp))
        HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f))
        if (debugMode) {
            SidebarAction(
                label = "Terminal state",
                icon = Icons.Default.Info,
                onClick = { showState = true },
            )
        }
        SidebarAction(
            label = stringResource(R.string.terminal_leave),
            icon = Icons.AutoMirrored.Filled.ArrowBack,
            onClick = onLeave,
        )
        Text(
            stringResource(R.string.terminal_leave_hint),
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
        )
    }

    val held = pendingClose
    if (held != null) {
        AlertDialog(
            onDismissRequest = { pendingClose = null },
            containerColor = MaterialTheme.colorScheme.surfaceContainerHigh,
            titleContentColor = MaterialTheme.colorScheme.onSurface,
            textContentColor = MaterialTheme.colorScheme.onSurfaceVariant,
            title = { Text(stringResource(R.string.terminal_close_session_title)) },
            text = {
                Column {
                    Text(held.second, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurface)
                    Spacer(Modifier.height(6.dp))
                    Text(stringResource(R.string.terminal_close_session_body))
                }
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        pendingClose = null
                        onCloseSession(held.first)
                    },
                ) {
                    Text(stringResource(R.string.terminal_close_session), color = Danger)
                }
            },
            dismissButton = {
                TextButton(onClick = { pendingClose = null }) {
                    Text(stringResource(R.string.terminal_cancel), color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            },
        )
    }

    if (showState) {
        val text = stateText()
        val clipboard = LocalClipboardManager.current
        AlertDialog(
            onDismissRequest = { showState = false },
            containerColor = MaterialTheme.colorScheme.surfaceContainerHigh,
            titleContentColor = MaterialTheme.colorScheme.onSurface,
            textContentColor = MaterialTheme.colorScheme.onSurfaceVariant,
            title = { Text("Terminal state") },
            text = {
                SelectionContainer {
                    Text(
                        text,
                        style = MaterialTheme.typography.bodySmall,
                        fontFamily = FontFamily.Monospace,
                        color = MaterialTheme.colorScheme.onSurface,
                    )
                }
            },
            confirmButton = {
                Row {
                    TextButton(
                        onClick = { clipboard.setText(AnnotatedString(text)) },
                    ) { Text("Copy") }
                    TextButton(onClick = { showState = false }) { Text("Close") }
                }
            },
        )
    }
}

@Composable
private fun SectionLabel(label: String, count: Int? = null) {
    Row(
        Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            label,
            style = MaterialTheme.typography.labelMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        if (count != null && count > 0) {
            Text(
                "$count",
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun NewSessionButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val shape = MaterialTheme.shapes.medium
    Surface(
        color = MaterialTheme.colorScheme.secondaryContainer,
        shape = shape,
        modifier = modifier
            .clip(shape)
            .clickable(onClick = onClick),
    ) {
        Row(
            Modifier
                .fillMaxWidth()
                .defaultMinSize(minHeight = 42.dp)
                .padding(horizontal = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                Icons.Default.Add,
                contentDescription = null,
                tint = Signal,
                modifier = Modifier.size(16.dp),
            )
            Spacer(Modifier.width(8.dp))
            Text(
                stringResource(R.string.terminal_new),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurface,
            )
        }
    }
}

/** The footer's way out: a full-width row, not a floating link under a list. */
@Composable
private fun SidebarAction(
    label: String,
    icon: ImageVector,
    onClick: () -> Unit,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .clip(MaterialTheme.shapes.small)
            .clickable(role = Role.Button, onClick = onClick)
            .defaultMinSize(minHeight = 48.dp)
            .padding(horizontal = 10.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(
            icon,
            contentDescription = null,
            tint = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.size(20.dp),
        )
        Spacer(Modifier.width(12.dp))
        Text(
            label,
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurface,
        )
    }
}

private fun statusColor(state: TermState): Color = when (state) {
    TermState.OPEN -> Signal
    TermState.CONNECTING -> Warn
    TermState.ENDED, TermState.CLOSED -> Danger
}

@Composable
private fun statusLabel(state: TermState): String = when (state) {
    TermState.OPEN -> stringResource(R.string.online)
    TermState.CONNECTING -> stringResource(R.string.connecting)
    TermState.ENDED, TermState.CLOSED -> stringResource(R.string.offline)
}

/**
 * The keys a phone keyboard does not have. A shell without Ctrl-C cannot stop
 * anything, so these are not extras: they are what makes the terminal usable.
 *
 * Ctrl and Alt latch for one keystroke: tap Ctrl, then type C, and the view
 * turns it into 0x03 (the same as the ^C key, but for any letter or symbol).
 * Shift latches the same way; typing a letter capitalises it and Shift then
 * Tab sends the backtab (ESC[Z) that reverses an edit's completion or a TUI's
 * strip. The latch applies to any key on the bar too, so Ctrl then Left is
 * the xterm word-left. Every arrow is holdable: a thumb kept on it repeats.
 */
@Composable
internal fun TerminalKeys(
    ctrlOn: Boolean,
    altOn: Boolean,
    shiftOn: Boolean,
    onCtrl: () -> Unit,
    onAlt: () -> Unit,
    onShift: () -> Unit,
    onKey: (ByteArray) -> Unit,
    onCursor: (final: Char) -> Unit,
) {
    // Exactly two rows, seven keys each. The navigation cluster owns the
    // middle: page-up, up and page-down sit above left, down and right, so the
    // up arrow stays directly above the down arrow and the thumb finds all six
    // without reaching for an edge. The modifiers hold the left of the lower
    // row in the order Ctrl, Shift, Alt. The two job keys share the right edge:
    // the whole-line erase (Ctrl-U then Ctrl-K, so it works from the middle
    // too) sits above Enter, the byte a shell needs to accept a line and the
    // one key a phone keyboard puts elsewhere on its own. Every arrow and page
    // key holds and repeats: nobody walks a file one tap at a time. The chips
    // latch for one key, so every key on the bar is built with them: Ctrl then
    // Esc is Ctrl+Esc's bytes, Shift then Tab is the backtab, and a latched
    // modifier plus an arrow becomes the xterm modified cursor key.
    val mods = KeyMods(ctrlOn, altOn, shiftOn)
    Column(Modifier.fillMaxWidth()) {
        // The bar keeps the terminal's own background, so only this line
        // separates the keys from the grid; at a pixel it read as one surface.
        Box(Modifier.fillMaxWidth().height(1.dp).background(InkSeam))
        Spacer(Modifier.height(6.dp))
        Row(
            Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(0.dp),
        ) {
            Box(Modifier.weight(1f)) {
                KeyChip("Esc", onClick = { onKey(TerminalKeys.escape(mods).toByteArray(Charsets.US_ASCII)) })
            }
            Box(Modifier.weight(1f)) {
                KeyChip("Tab", onClick = { onKey(TerminalKeys.tab(mods).toByteArray(Charsets.US_ASCII)) })
            }
            Box(Modifier.weight(1f)) {
                KeyChip("CMD", onClick = { onKey(byteArrayOf(16)) })
            }
            Box(Modifier.weight(1f)) {
                HoldableKeyChip("PgUp", onClick = { onKey(TerminalKeys.tilde(5, mods).toByteArray(Charsets.US_ASCII)) })
            }
            Box(Modifier.weight(1f)) {
                HoldableKeyChip("\u2191", labelStyle = MaterialTheme.typography.headlineSmall.copy(fontWeight = FontWeight.Medium), onClick = { onCursor('A') })
            }
            Box(Modifier.weight(1f)) {
                HoldableKeyChip("PgDn", onClick = { onKey(TerminalKeys.tilde(6, mods).toByteArray(Charsets.US_ASCII)) })
            }
            Box(Modifier.weight(1f)) {
                IconKey(
                    icon = Icons.Default.DeleteSweep,
                    contentDescription = "Delete line",
                    onClick = { onKey(byteArrayOf(21, 11)) },
                )
            }
        }
        Row(
            Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(0.dp),
        ) {
            Box(Modifier.weight(1f)) {
                KeyChip("Ctrl", active = ctrlOn, onClick = onCtrl)
            }
            Box(Modifier.weight(1f)) {
                KeyChip("Shift", active = shiftOn, onClick = onShift)
            }
            Box(Modifier.weight(1f)) {
                KeyChip("Alt", active = altOn, onClick = onAlt)
            }
            Box(Modifier.weight(1f)) {
                HoldableKeyChip("\u2190", labelStyle = MaterialTheme.typography.headlineSmall.copy(fontWeight = FontWeight.Medium), onClick = { onCursor('D') })
            }
            Box(Modifier.weight(1f)) {
                HoldableKeyChip("\u2193", labelStyle = MaterialTheme.typography.headlineSmall.copy(fontWeight = FontWeight.Medium), onClick = { onCursor('B') })
            }
            Box(Modifier.weight(1f)) {
                HoldableKeyChip("\u2192", labelStyle = MaterialTheme.typography.headlineSmall.copy(fontWeight = FontWeight.Medium), onClick = { onCursor('C') })
            }
            Box(Modifier.weight(1f)) {
                KeyChip("\u23CE", onClick = { onKey(TerminalKeys.enter(mods).toByteArray(Charsets.US_ASCII)) })
            }
        }
        Spacer(Modifier.height(6.dp))
    }
}

/**
 * One key's container, shared by every chip on the bar. A key at rest is only
 * its label: the bar keeps the terminal's own background, the way Termux's
 * extra-keys row does, so sixteen filled boxes do not sit on top of the grid
 * the thumb is reading. A press fills the cell and dips it a few percent, both
 * settling on a no-bounce spring (m3.material.io/components/buttons/specs — a
 * pressed state layer is 10% of the foreground, which is [KeyPressedFill]). A
 * latched modifier keeps its fill and brightens its label instead, so a thumb
 * resting on Ctrl sees the latch without the key moving under it.
 */
@Composable
private fun KeySurface(
    pressed: Boolean,
    active: Boolean = false,
    modifier: Modifier = Modifier,
    content: @Composable BoxScope.() -> Unit,
) {
    val scale by animateFloatAsState(
        targetValue = if (pressed) 0.96f else 1f,
        animationSpec = spring(
            dampingRatio = Spring.DampingRatioNoBouncy,
            stiffness = Spring.StiffnessMedium,
        ),
        label = "keyScale",
    )
    val fill by animateColorAsState(
        targetValue = when {
            active -> KeyActiveFill
            pressed -> KeyPressedFill
            else -> Color.Transparent
        },
        animationSpec = tween(durationMillis = 120),
        label = "keyFill",
    )
    val shape = MaterialTheme.shapes.small
    // The caller's modifier carries the touch target and owns the whole cell;
    // the fill is inset inside it, so two latched modifiers side by side stay
    // two keys instead of merging into one wide pill.
    Box(
        Modifier
            .clip(shape)
            .defaultMinSize(minWidth = 48.dp, minHeight = 48.dp)
            .then(modifier),
    ) {
        Surface(
            color = fill,
            shape = shape,
            // The fill dips under the thumb; the touch target does not, so a
            // press never walks the key out from under the tap that started it.
            modifier = Modifier
                .matchParentSize()
                .padding(horizontal = 2.dp, vertical = 1.dp)
                .graphicsLayer {
                    scaleX = scale
                    scaleY = scale
                },
        ) {
            Box(
                Modifier
                    .fillMaxSize()
                    .padding(horizontal = 4.dp),
                contentAlignment = Alignment.Center,
                content = content,
            )
        }
    }
}

/**
 * An icon-only key: the fresh-shell and whole-line erase keys are symbols rather
 * than words, and a word would not fit beside the arrows.
 */
@Composable
internal fun IconKey(
    icon: ImageVector,
    contentDescription: String,
    onClick: () -> Unit,
) {
    val source = remember { MutableInteractionSource() }
    val pressed by source.collectIsPressedAsState()
    val context = LocalContext.current
    val haptics = LocalHapticStrength.current
    KeySurface(
        pressed = pressed,
        modifier = Modifier
            .fillMaxWidth()
            .clickable(
                interactionSource = source,
                indication = LocalIndication.current,
                role = Role.Button,
                onClick = {
                    context.vibrateHaptic(haptics)
                    onClick()
                },
            ),
    ) {
        Icon(
            icon,
            contentDescription = contentDescription,
            tint = InkText,
            modifier = Modifier.size(16.dp),
        )
    }
}

/** One tappable key; [active] fills it in while a modifier is latched. */
@Composable
internal fun KeyChip(
    label: String,
    active: Boolean = false,
    onClick: () -> Unit,
) {
    val source = remember { MutableInteractionSource() }
    val pressed by source.collectIsPressedAsState()
    val context = LocalContext.current
    val haptics = LocalHapticStrength.current
    val labelColor by animateColorAsState(
        targetValue = if (active) KeyActiveText else InkText,
        animationSpec = tween(durationMillis = 200),
        label = "keyLabel",
    )
    KeySurface(
        pressed = pressed,
        active = active,
        modifier = Modifier
            .fillMaxWidth()
            .clickable(
                interactionSource = source,
                indication = LocalIndication.current,
                role = Role.Button,
                onClick = {
                    context.vibrateHaptic(haptics)
                    onClick()
                },
            ),
    ) {
        Text(
            label,
            style = MaterialTheme.typography.labelLarge,
            color = labelColor,
            maxLines = 1,
            softWrap = false,
        )
    }
}

/**
 * A navigation key: a tap sends it once, and a held thumb repeats it until the
 * finger lifts — nobody walks through a long file one tap at a time. The events
 * wrap the repeat, so a lifted finger (or a canceled gesture, a drag away) ends
 * it between windows without a last stray key; jitter only fills a window
 * sooner. The raw gesture owns no click action, so TalkBack, switch access and
 * a keyboard get their own action above; touch keeps the hold-to-repeat.
 */
@Composable
internal fun HoldableKeyChip(
    label: String,
    labelStyle: TextStyle = MaterialTheme.typography.labelLarge,
    onClick: () -> Unit,
) {
    val currentClick by rememberUpdatedState(onClick)
    val source = remember { MutableInteractionSource() }
    val pressed by source.collectIsPressedAsState()
    val context = LocalContext.current
    val haptics = LocalHapticStrength.current
    KeySurface(
        pressed = pressed,
        modifier = Modifier
            .fillMaxWidth()
            .semantics {
                role = Role.Button
                contentDescription = label
                semanticsOnClick(label = label) {
                    context.vibrateHaptic(haptics)
                    currentClick()
                    true
                }
            }
            .pointerInput(Unit) {
                awaitEachGesture {
                    val down = awaitFirstDown(requireUnconsumed = false)
                    val press = PressInteraction.Press(down.position)
                    source.tryEmit(press)
                    try {
                        // Once, at the touch: the repeats below are the same
                        // press held, and kicking on each would buzz without
                        // ever saying anything new.
                        context.vibrateHaptic(haptics)
                        currentClick()
                        // The first grace is what tells a tap from a hold: after
                        // it the chip fires once per repeat window, and the
                        // windows are wall-clock marks rather than silences, so
                        // pointer noise (drift, a start of a drag) cannot starve
                        // the repeat out. A lift is the only way to end it.
                        var nextMark = System.currentTimeMillis() + KEY_REPEAT_FIRST_MS
                        while (true) {
                            val wait = (nextMark - System.currentTimeMillis()).coerceAtLeast(0L)
                            val event = withTimeoutOrNull(wait) { awaitPointerEvent() }
                            if (event == null) {
                                currentClick()
                                nextMark = System.currentTimeMillis() + KEY_REPEAT_MS
                                continue
                            }
                            if (event.changes.none { it.pressed }) break
                        }
                    } finally {
                        source.tryEmit(PressInteraction.Release(press))
                    }
                }
            },
    ) {
        Text(
            label,
            style = labelStyle,
            color = InkText,
            maxLines = 1,
            softWrap = false,
        )
    }
}

/**
 * A line the phone keyboard can type into. Enter is the ordinary return key, not
 * an IME "send" key: at the end of the text it hands the line to the shell, and
 * anywhere else it is a line break, so a multi-line command can be written first.
 */
@Composable
private fun TerminalComposer(
    socket: TerminalBackend,
    field: TextFieldValue,
    onFieldChange: (TextFieldValue) -> Unit,
    directInput: Boolean = false,
    onToggleDirect: () -> Unit = {},
    mods: KeyMods = KeyMods.NONE,
    onModsConsumed: () -> Unit = {},
    onSend: () -> Unit = {},
) {
    val currentMods by rememberUpdatedState(mods)
    // The field's own IME target. The switch back from the grid asks for this
    // focus, which is what raises the keyboard: the surface is the one that owns
    // the keyboard either way, so the switch must not be the thing that puts it
    // away.
    val fieldFocus = remember { FocusRequester() }
    // Whether this box has been on screen before. The first time the terminal
    // opens the keyboard stays down; only a switch back into the box raises it.
    var boxWasHere by remember { mutableStateOf(false) }
    val delScope = rememberCoroutineScope()
    var holdJob by remember { mutableStateOf<Job?>(null) }
    var pendingMultiLine by remember { mutableStateOf<String?>(null) }

    fun deliver(text: String) {
        socket.send((text.replace('\n', '\r') + "\r").toByteArray())
        onSend()
        onFieldChange(TextFieldValue(""))
    }
    fun requestSend(text: String) {
        if (text.contains('\n')) pendingMultiLine = text else deliver(text)
    }

    // The keyboard's Backspace, when there is nothing in this box to delete.
    // Focus is here, so the raw key would otherwise only ever edit the field;
    // an empty field hands it to the shell instead, spending a latched Ctrl or
    // Alt as the same chord the chips and the hardware path use.
    fun sendDel() {
        socket.send(TerminalKeys.backspace(currentMods).toByteArray())
        if (currentMods.any) onModsConsumed()
    }
    fun stopHold() {
        holdJob?.cancel()
        holdJob = null
    }
    // Leaving the composer mid-hold must not strand the repeat on the shell.
    DisposableEffect(Unit) {
        onDispose { stopHold() }
    }
    Row(
        Modifier
            .fillMaxWidth()
            .padding(horizontal = 10.dp, vertical = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // The switch between the two input surfaces. It shows the mode a tap
        // would take you to: from the box it offers the terminal, and back.
        TextButton(onClick = onToggleDirect) {
            if (directInput) {
                Icon(
                    Icons.Default.Keyboard,
                    contentDescription = "Type in the command box",
                    tint = InkText,
                    modifier = Modifier.size(18.dp),
                )
            } else {
                Icon(
                    Icons.Default.Terminal,
                    contentDescription = "Type directly into the terminal",
                    tint = InkDim,
                    modifier = Modifier.size(18.dp),
                )
            }
        }
        if (directInput) {
            // No field here on purpose: the grid is the IME target, and leaving
            // the box composed would let it take focus and the keyboard back.
            Text(
                "Tap the terminal to type — keys go straight to the shell",
                color = InkDim,
                style = MaterialTheme.typography.bodyMedium,
                modifier = Modifier
                    .weight(1f)
                    .padding(horizontal = 6.dp),
            )
        } else {
        LaunchedEffect(Unit) {
            if (boxWasHere) fieldFocus.requestFocus() else boxWasHere = true
        }
        OutlinedTextField(
            value = field,
            onValueChange = { next ->
                // The keyboard reports the text only after the key is already
                // in it, so the caret that pressed Enter is read from the old
                // value. At the end of the text Enter runs the command; in the
                // middle it is a line break, letting a loop or here-doc be
                // built over several lines before it goes to the shell.
                val old = field
                // A latched modifier belongs to the very next keystroke, so a
                // character typed into the field while one is lit is sent as
                // that chord (Ctrl then C is 0x03) and never lands in the text.
                val chord = if (mods.any) TerminalKeys.insertedChar(old.text, next.text) else null
                if (chord != null) {
                    val bytes = if (chord == '\n') {
                        TerminalKeys.enter(mods)
                    } else {
                        TerminalKeys.typed(chord.toString(), mods)
                    }
                    socket.send(bytes.toByteArray())
                    onModsConsumed()
                    onFieldChange(old)
                    return@OutlinedTextField
                }
                val enterAtEnd = old.selection.collapsed &&
                    old.selection.end == old.text.length &&
                    next.text.length == old.text.length + 1 &&
                    next.text.startsWith(old.text) &&
                    next.text.endsWith('\n')
                if (enterAtEnd) {
                    // CR, not LF: this is the same byte the terminal's Enter
                    // sends, so an empty line submits exactly like a real one.
                    // A multi-line command is confirmed first so pasting a block
                    // never runs a list of commands by accident.
                    requestSend(old.text)
                } else {
                    onFieldChange(next)
                }
            },
            modifier = Modifier
                .weight(1f)
                .focusRequester(fieldFocus)
                .onPreviewKeyEvent { event ->
                    // A field with content keeps ordinary editing; only an
                    // empty one gives its Backspace to the shell.
                    if (event.key != Key.Backspace || field.text.isNotEmpty()) {
                        return@onPreviewKeyEvent false
                    }
                    when (event.type) {
                        KeyEventType.KeyDown -> {
                            // Re-arm on every press and delete once for it. A
                            // hardware key that auto-repeats keeps landing
                            // presses faster than the grace below, so the timer
                            // never fires and the OS drives; a soft keyboard
                            // that sends only one press lets the timer carry
                            // the hold. Either way a single press never counts
                            // twice.
                            holdJob?.cancel()
                            holdJob = delScope.launch {
                                // The first grace separates a tap from a hold,
                                // matching the key chips.
                                delay(KEY_REPEAT_FIRST_MS)
                                while (isActive) {
                                    sendDel()
                                    delay(KEY_REPEAT_MS)
                                }
                            }
                            sendDel()
                            true
                        }
                        KeyEventType.KeyUp -> {
                            stopHold()
                            true
                        }
                        else -> false
                    }
                },
            placeholder = { Text("Type a command…", color = InkDim) },
            textStyle = MaterialTheme.typography.bodyMedium.copy(color = InkText),
            maxLines = 3,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Text, imeAction = ImeAction.Default),
            keyboardActions = KeyboardActions(
                onSend = { requestSend(field.text) },
                onDone = { requestSend(field.text) },
            ),
        )
        }
    }
    pendingMultiLine?.let { text ->
        AlertDialog(
            onDismissRequest = { pendingMultiLine = null },
            title = { Text("Run multi-line command?") },
            text = { Text("${text.lines().size} lines will be sent to the shell.") },
            confirmButton = {
                TextButton(onClick = {
                    pendingMultiLine = null
                    deliver(text)
                }) { Text("Send") }
            },
            dismissButton = {
                TextButton(onClick = { pendingMultiLine = null }) { Text("Cancel") }
            },
        )
    }
}

@Composable
internal fun TerminalSessionList(
    sessions: List<String>,
    pids: Map<String, Int>,
    active: String,
    onPicked: (String) -> Unit,
    onLongPressed: (id: String, label: String) -> Unit,
) {
    if (sessions.isEmpty()) {
        Surface(
            color = MaterialTheme.colorScheme.surfaceContainerHigh,
            shape = MaterialTheme.shapes.medium,
            border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f)),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Text(
                stringResource(R.string.terminal_no_sessions),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(14.dp),
            )
        }
        return
    }

    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        sessions.forEachIndexed { i, id ->
            // The pid is what makes a tab a shell and not a position: closing
            // Shell 2 used to renumber Shell 3, so "Shell 1" no longer told
            // you which process a reconnect would land on. The number is for
            // quick tapping; the pid and the server's own name for the shell
            // identify the process behind it.
            val pid = pids[id]
            val pidText = if (pid != null && pid > 0) {
                stringResource(R.string.terminal_session_pid, pid)
            } else {
                stringResource(R.string.terminal_session_starting)
            }
            val subtitle = "$pidText  ·  ${shellHandle(id)}"
            // Only the session that is actually attached is selected. Falling
            // back to "the last tab" when nothing is attached marked a closed
            // tab as the live one.
            val selected = active.isNotBlank() && id == active
            val shape = MaterialTheme.shapes.medium
            Surface(
                color = if (selected) MaterialTheme.colorScheme.secondaryContainer else MaterialTheme.colorScheme.surfaceContainerHigh,
                shape = shape,
                border = BorderStroke(
                    1.dp,
                    if (selected) MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f) else MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f),
                ),
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(shape)
                    .semantics { this.selected = selected }
                    .combinedClickable(
                        onClick = { onPicked(id) },
                        onLongClick = { onLongPressed(id, "Shell ${i + 1}  ·  $subtitle") },
                    )
                    .defaultMinSize(minHeight = 48.dp),
            ) {
                Row(
                    Modifier.padding(horizontal = 12.dp, vertical = 11.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Box(
                        Modifier
                            .size(8.dp)
                            .clip(CircleShape)
                            .background(if (selected) Signal else MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.35f)),
                    )
                    Spacer(Modifier.width(11.dp))
                    Column(Modifier.weight(1f)) {
                        Text(
                            "Shell ${i + 1}",
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurface,
                        )
                        Spacer(Modifier.height(2.dp))
                        Text(
                            subtitle,
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    if (selected) {
                        Icon(
                            Icons.Default.Check,
                            contentDescription = stringResource(R.string.terminal_active),
                            tint = Signal,
                            modifier = Modifier.size(18.dp),
                        )
                    }
            IconButton(
                onClick = { onLongPressed(id, "Shell ${i + 1} · $subtitle") },
                modifier = Modifier.size(36.dp),
            ) {
                Icon(
                    Icons.Default.Close,
                    contentDescription = "Close session",
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.size(16.dp),
                )
            }
                }
            }
        }
        Text(
            stringResource(R.string.terminal_sessions_hold),
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/**
 * What the shell server calls this tab. tmux spent a row of the grid on a
 * status bar carrying exactly this name, so the drawer names each shell the way
 * `tmux ls` does instead of leaving that row to the bar.
 */
internal fun shellHandle(id: String, maxLength: Int = 16): String {
    val name = buildString(id.length + 4) {
        append("aix-")
        for (c in id) {
            append(if (c.isLetterOrDigit() && c.code < 128 || c == '-' || c == '_') c else '_')
        }
    }
    return if (name.length <= maxLength) name else name.take(maxLength - 1) + "…"
}

/** One line under the title: what the shell is, or how it ended. */
@Composable
private fun statusLine(
    state: TermState,
    errorRes: Int,
    ready: TermEvent.Ready?,
    ended: TermEvent?,
): String = when {
    ended is TermEvent.Exit -> stringResource(R.string.terminal_ended, ended.code)
    ended is TermEvent.Failed -> stringResource(R.string.terminal_failed, ended.message)
    state == TermState.OPEN -> listOfNotNull(
        ready?.shell,
        ready?.cwd,
        ready?.pid?.takeIf { it > 0 }?.let { "pid $it" },
    )
        .filter { it.isNotBlank() }
        .joinToString("  ")
    state == TermState.CONNECTING -> stringResource(R.string.terminal_connecting)
    errorRes != 0 -> stringResource(errorRes)
    state == TermState.ENDED -> stringResource(R.string.terminal_closed)
    else -> ""
}

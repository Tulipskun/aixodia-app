package com.tulipskun.aixodia.ui.screen

import android.util.Size
import android.view.TextureView
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material.icons.Icons
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.filled.Apps
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.FitScreen
import androidx.compose.material.icons.filled.TouchApp
import androidx.compose.material.icons.filled.Tune
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.VerticalDivider
import androidx.compose.ui.draw.clip
import androidx.compose.ui.input.pointer.pointerInput
import kotlin.math.roundToInt
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.ui.geometry.Offset
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.foundation.Canvas
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.tulipskun.aixodia.HapticStrength
import com.tulipskun.aixodia.data.remote.ScreenSocket
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.TextButton
import com.tulipskun.aixodia.data.remote.HistoryApi
import com.tulipskun.aixodia.data.remote.ScreenApp
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * The engine's screen, on the phone, under a finger.
 *
 * The engine streams JPEG tiles or H.264, and the view turns touches into pointer events the
 * same way a remote-desktop viewer does — tap is a click, a hold followed by
 * movement drags with the left button, and two fingers scroll or pinch.
 *
 * The picture is painted outside Compose: a frame
 * arrives tens of times a second, and rebuilding a composable that often would
 * spend more time in the framework than in drawing. Compose is only told about
 * the things a person reads — the connection state and the error.
 */

@Composable
fun ScreenPanel(
    socket: ScreenSocket,
    history: HistoryApi? = null,
    baseUrl: String,
    onLeave: () -> Unit,
    modifier: Modifier = Modifier,
    haptics: HapticStrength = HapticStrength.LIGHT,
) {
    var connected by remember { mutableStateOf(false) }
    var failure by remember { mutableStateOf<String?>(null) }
    var quality by remember { mutableIntStateOf(62) }
    // The engine answers with the rate it is actually using, so this is a
    // starting point until the greeting arrives; a rate the reader chose is
    // asked for again below.
    var fps by remember { mutableIntStateOf(15) }
    var mode by remember { mutableStateOf(InputMode.TRACKPAD) }
    var preferredCodec by remember { mutableStateOf<String?>(null) }
    var keyboardShown by remember { mutableStateOf(false) }
    // How many times the keyboard has been asked for. The bar is composed once
    // and stays composed while it is shown, so "show it again" cannot be an
    // assignment: a reader who put the keyboard away with Back leaves the bar up
    // and `keyboardShown` already true, and every later click that wanted text
    // set the value it already had and brought nothing back. An ask that counts
    // is a new ask every time.
    var keyboardAsk by remember { mutableIntStateOf(0) }
    // A tap asks the machine what it landed in, which takes a moment; a second
    // tap before the answer arrives must not be overruled by the first one.
    var keyboardJob by remember { mutableStateOf<Job?>(null) }
    val scope = rememberCoroutineScope()
    // The viewer's rail: closed until the three dots are pressed, and each pane
    // it opens is remembered separately, the way a viewer does — the mouse pane
    // can stay up while the settings pane is opened and closed again.
    var settingsOpen by rememberSaveable { mutableStateOf(false) }
    var actualSize by remember { mutableStateOf(false) }
    val surface = remember { ScreenSurface() }
    val currentSocket by rememberUpdatedState(socket)
    var view by remember { mutableStateOf<ScreenView?>(null) }
    var videoTexture by remember { mutableStateOf<TextureView?>(null) }
    var videoMode by remember { mutableStateOf(false) }
    var hasPicture by remember { mutableStateOf(false) }
    // Whether this link has parked the arrow in the middle yet. Per link, not
    // per pane: a redial is a new session on a desktop whose pointer the last
    // one left somewhere.
    var centredArrow by remember { mutableStateOf(false) }
    // The size of the picture being shown. A redial keeps the reader's zoom; only
    // a picture that comes back a different shape resets it, because a zoom
    // chosen for one desktop means nothing on a bigger one.
    var pictureSize by remember { mutableStateOf<Size?>(null) }
    fun centreOnce() {
        if (!centredArrow && view?.centreArrow() == true) centredArrow = true
    }

    fun fitPictureIfResized() {
        val size = surface.size ?: return
        if (pictureSize == size) return
        pictureSize = size
        view?.fitScreen(centrePointer = centredArrow)
    }

    val video = remember {
        VideoSurface(
            onPictureChanged = { shown ->
                if (videoMode) {
                    hasPicture = shown
                    view?.invalidateFrame()
                }
            },
            onNeedKeyframe = { currentSocket.requestKeyframe() },
        )
    }

    fun clearPicture() {
        connected = false
        videoMode = false
        hasPicture = false
        centredArrow = false
        video.stop()
        view?.cleared()
        surface.clear()
    }

    // The reader's choices for this pane: the way a finger becomes a pointer, a
    // chosen mouse button, and how the picture travels. They are remembered on
    // the phone so a revisit opens the way the last visit ended, including after
    // an engine restart that reset the engine's own settings.
    LaunchedEffect(Unit) {
        mode = InputMode.parse(socket.savedInputMode())
    }

    // The view owns the fingers; the panel owns the choices. Handed over rather
    // than read live, so a choice stays put through a redial.
    LaunchedEffect(mode) {
        view?.inputMode = mode
    }

    // While the keyboard is up, the field being typed into belongs in sight: the
    // view slides the picture so the arrow sits just above the keyboard, and
    // back to the middle when the keyboard goes away.
    LaunchedEffect(keyboardShown) {
        view?.typing = keyboardShown
    }

    // Back over the machine's screen puts the keyboard away before it leaves the
    // screen. The keyboard is the thing on top, and a viewer whose first press of
    // back throws away the whole desktop is a viewer that loses its place; this
    // handler is composed here, so it is asked before the history pops.
    BackHandler(enabled = settingsOpen) { settingsOpen = false }

    // The phone's keyboard can go away without this pane being told: the IME
    // consumes the back gesture itself, and the system can dismiss it for its own
    // reasons. A bar left standing with no keyboard under it takes a strip off the
    // desktop and does nothing, so the bar follows the keyboard down — but only a
    // keyboard that has been up, because one that never appears (a hardware
    // keyboard, a phone that refuses the IME) must not take the bar with it.
    val density = LocalDensity.current
    // Read in composition and kept here: the insets property is only readable
    // while composing, and the decision below is taken in a coroutine.
    val imeNow = remember { mutableIntStateOf(0) }
    imeNow.intValue = WindowInsets.ime.getBottom(density)
    val imeBottom = imeNow.intValue
    var imeWasUp by remember { mutableStateOf(false) }
    LaunchedEffect(imeBottom) {
        if (imeBottom > 0) {
            imeWasUp = true
        } else if (imeWasUp) {
            imeWasUp = false
            // A raise that has not landed yet reads as "no keyboard" for a frame
            // or two; the settle is what tells a dismissal from an animation.
            delay(IME_SETTLE_MS)
            if (imeNow.intValue == 0) keyboardShown = false
        }
    }
    // The picture is only worth its bandwidth while someone is looking at it, so
    // the link follows the app rather than the pane: leaving the app closes it
    // and the engine stops encoding, and coming back dials again for a whole
    // frame. That also fixes what a kept-warm socket cannot: a process frozen
    // for a minute still believes its socket is open, because nothing in it ran
    // to notice the tunnel was gone.
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    DisposableEffect(lifecycle, baseUrl, socket) {
        // Dial before the observer is added: addObserver hands an already STARTED
        // lifecycle its ON_START at once, and a socket that has not dialled yet
        // would answer with reconnect() to an empty target first. The link is
        // the thing that gives this pane a picture; the observer only maintains
        // it while the app is in the foreground.
        socket.connect(baseUrl)
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_START -> {
                    if (socket.state.value == ScreenSocket.State.CLOSED) socket.reconnect()
                }
                Lifecycle.Event.ON_STOP -> {
                    clearPicture()
                    socket.close()
                }
                else -> Unit
            }
        }
        lifecycle.addObserver(observer)
        onDispose {
            lifecycle.removeObserver(observer)
            clearPicture()
            socket.close()
        }
    }

    LaunchedEffect(socket) {
        socket.stream.collect { event ->
            when (event) {
                is ScreenSocket.Event.Ready -> {
                    // The last picture stays up across a redial: the keyframe
                    // requested below repaints it whole, and clearing here
                    // only bought a black flash on every reconnect. A codec
                    // or size change is handled by the frame events.
                    centredArrow = false
                    val greeting = event.hello
                    connected = true
                    failure = null
                    socket.requestKeyframe()
                    // The engine reports the quality it is encoding at, which is
                    // its own default until this phone says otherwise. A reader
                    // who chose a sharpness expects it back on the next visit, so
                    // it is asked for again when it differs.
                    val saved = socket.savedQuality()
                    quality = greeting.quality
                    if (saved != null && saved != greeting.quality) {
                        quality = saved
                        socket.settings(quality = saved)
                    }
                    // The setting is the reader's preference. Incoming frames
                    // decide which renderer to use while the engine switches.
                    val savedCodec = socket.savedCodec()
                    val wantedCodec = preferredCodec ?: savedCodec
                    preferredCodec = wantedCodec
                    if (wantedCodec != null && wantedCodec != greeting.codec) {
                        socket.settings(codec = wantedCodec)
                    }
                    // The rate the engine reports is its own default until this
                    // phone says otherwise. Asking for the saved one again is
                    // what carries a choice across an engine restart.
                    fps = greeting.fps
                    val savedFps = socket.savedFps()
                    if (savedFps != null && savedFps != greeting.fps) {
                        fps = savedFps
                        socket.settings(fps = savedFps)
                    }
                }
                is ScreenSocket.Event.Video -> {
                    if (!connected || event.width <= 0 || event.height <= 0) return@collect
                    if (!videoMode) {
                        videoMode = true
                        hasPicture = false
                        surface.clear()
                    }
                    // A settings change can switch codec or resize the stream
                    // without another greeting. The frame carries its own size.
                    surface.sizeTo(event.width, event.height)
                    fitPictureIfResized()
                    video.sizeTo(event.width, event.height)
                    video.submit(event.accessUnit, event.keyframe, event.seq)
                    surface.cursorTo(event.cursor)
                    view?.invalidateFrame()
                }
                is ScreenSocket.Event.Patch -> {
                    if (!connected || event.width <= 0 || event.height <= 0) return@collect
                    if (videoMode) {
                        videoMode = false
                        video.stop()
                        // The first JPEG frame may have been dropped while the
                        // stream was switching. Refresh the whole tile bitmap.
                        socket.requestKeyframe()
                    }
                    surface.cursorTo(event.cursor)
                    surface.paint(event)
                    fitPictureIfResized()
                    hasPicture = surface.bitmap() != null
                    view?.invalidateFrame()
                }
                is ScreenSocket.Event.Cursor -> {
                    // The machine's pointer changed role — a hand, an I-beam, a
                    // watch. The view draws its own arrow or I-beam, chosen by
                    // this role: the machine says what is under the pointer, the
                    // view says where the pointer is.
                    view?.invalidateFrame()
                }
                is ScreenSocket.Event.Failed -> {
                    // A drop is not the end: the socket redials on its own
                    // with backoff. Keep the last frame on screen and say
                    // reconnecting over it, instead of clearing to a black
                    // pane with a dead-end error — a slow network must look
                    // like a pause, not a cancellation.
                    failure = event.reason
                    connected = false
                }
                ScreenSocket.Event.Closed -> {
                    failure = failure ?: "the screen link closed"
                    connected = false
                }
            }
        }
    }

    var showAppsMenu by remember { mutableStateOf(false) }
    var appsLoading by remember { mutableStateOf(false) }
    var appsList by remember { mutableStateOf<List<ScreenApp>>(emptyList()) }
    var appsError by remember { mutableStateOf<String?>(null) }
    var launchingAppId by remember { mutableStateOf<String?>(null) }
    val appsScope = rememberCoroutineScope()
    val openAppsMenu: () -> Unit = {
        showAppsMenu = true
        appsError = null
        appsLoading = true
        appsScope.launch {
            runCatching { history?.screenApps(baseUrl).orEmpty() }
                .onSuccess { appsList = it }
                .onFailure { appsError = it.message ?: "Failed to load apps" }
            appsLoading = false
        }
    }

    // The system bars are drawn over the app (edge-to-edge), so the picture is
    // laid out inside them: without this the rail sits under the navigation bar
    // and cannot be reached.
    Column(
        modifier
            .fillMaxSize()
            .background(MaterialTheme.colorScheme.background)
            .windowInsetsPadding(WindowInsets.safeDrawing),
    ) {
        ScreenTopBar(
            mode = mode,
            actualSize = actualSize,
            settingsOpen = settingsOpen,
            onLeave = onLeave,
            onToggleMode = {
                val wanted = if (mode == InputMode.TRACKPAD) InputMode.DIRECT else InputMode.TRACKPAD
                mode = wanted
                socket.keepInputMode(wanted.stored)
            },
            onToggleFit = {
                if (view?.isActualSize() == true) {
                    view?.fitScreen()
                    actualSize = false
                } else {
                    view?.actualSize()
                    actualSize = true
                }
            },
            onOpenApps = { openAppsMenu() },
        onToggleSettings = { settingsOpen = !settingsOpen },
        )
        if (settingsOpen) {
            ScreenSettingsBar(
                preferredCodec = preferredCodec ?: "h264",
                fps = fps,
                quality = quality,
                onCodec = { wanted ->
                    preferredCodec = wanted
                    socket.settings(codec = wanted)
                    socket.keepCodec(wanted)
                },
                onFps = { value ->
                    fps = value
                    socket.settings(fps = value)
                    socket.keepFps(value)
                },
                onQuality = { value ->
                    quality = value
                    socket.settings(quality = value)
                },
                onQualitySettled = { socket.keepQuality(quality) },
            )
        }
        Box(Modifier.weight(1f).fillMaxWidth().clipToBounds().background(MaterialTheme.colorScheme.background)) {
            // The decoded video sits under the touch view, which is transparent
            // and owns the gestures: one view reads the fingers whether the
            // picture beneath it is a bitmap or a video surface.
            if (videoMode) {
                AndroidView(
                    factory = { context ->
                        TextureView(context).also { textured ->
                            textured.isOpaque = false
                            textured.surfaceTextureListener = video.textureListener()
                            videoTexture = textured
                        }
                    },
                    onRelease = { if (videoTexture === it) videoTexture = null },
                    modifier = Modifier.fillMaxSize(),
                )
            }
            AndroidView(
                factory = { context ->
                    ScreenView(context).also {
                        // A tap decides whether the keyboard belongs on screen:
                        // on the picture it is the machine that says so, by
                        // putting an I-beam under the pointer.
                        it.onClick = {
                            keyboardJob?.cancel()
                            keyboardJob = scope.launch {
                                // The click has to reach the machine and the
                                // machine has to move its pointer before its
                                // cursor means anything about what was clicked.
                                delay(KEYBOARD_SETTLE_MS)
                                val wantsTyping = currentSocket.cursorRole == ScreenSocket.ROLE_TEXT
                                keyboardShown = wantsTyping
                                if (wantsTyping) keyboardAsk++
                            }
                        }
                        view = it
                    }
                },
                update = {
                    it.attach(socket, surface)
                    it.hapticStrength = haptics
                    it.videoTexture = if (videoMode) videoTexture else null
                    if (hasPicture) centreOnce()
                },
                modifier = Modifier.fillMaxSize(),
            )
            val problem = failure
            when {
                problem != null && hasPicture -> Box(
                    Modifier.fillMaxWidth().padding(top = 10.dp),
                    contentAlignment = Alignment.TopCenter,
                ) {
                    Row(
                        Modifier.clip(MaterialTheme.shapes.small)
                            .background(MaterialTheme.colorScheme.surfaceContainer.copy(alpha = 0.88f))
                            .padding(horizontal = 10.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        CircularProgressIndicator(modifier = Modifier.size(14.dp), strokeWidth = 2.dp)
                        Text(
                            "Reconnecting…",
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            style = MaterialTheme.typography.labelMedium,
                        )
                    }
                }
                problem != null -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        CircularProgressIndicator()
                        Text(problem, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium)
                        Text(
                            "Reconnecting automatically…",
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                }
                !hasPicture -> Box(
                    Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background),
                    contentAlignment = Alignment.Center,
                ) { CircularProgressIndicator() }
            }
        }
        ScreenBottomControls(
            onLeftDown = { view?.holdButton("left") },
            onLeftUp = { view?.releaseButton() },
            onRightDown = { view?.holdButton("right") },
            onRightUp = { view?.releaseButton() },
            onScroll = { notches -> view?.scroll(notches) },
                onMiddleClick = { view?.holdButton("middle"); view?.releaseButton() },
            socket = socket,
        )
    }
    if (showAppsMenu) {
        AlertDialog(
            onDismissRequest = { if (launchingAppId == null) showAppsMenu = false },
            title = { Text("Apps") },
            text = {
                when {
                    appsLoading -> {
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                            CircularProgressIndicator(modifier = Modifier.size(20.dp), strokeWidth = 2.dp)
                            Text("Loading apps...")
                        }
                    }
                    appsList.isEmpty() && appsError == null -> {
                        Text("No apps available")
                    }
                    else -> {
                        Column(modifier = Modifier.fillMaxWidth().heightIn(max = 320.dp).verticalScroll(rememberScrollState())) {
                            if (appsError != null) {
                                Text(
                                    text = appsError!!,
                                    color = MaterialTheme.colorScheme.error,
                                    style = MaterialTheme.typography.bodySmall,
                                    modifier = Modifier.padding(bottom = 8.dp),
                                )
                            }
                            appsList.forEachIndexed { index, app ->
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .clickable(enabled = launchingAppId == null) {
                                            launchingAppId = app.id
                                            appsError = null
                                            appsScope.launch {
                                                val res = history?.launchScreenApp(app.id, baseUrl)
                                                    ?: Result.failure(IllegalStateException("History API unavailable"))
                                                launchingAppId = null
                                                res.onSuccess { showAppsMenu = false }
                                                    .onFailure { appsError = it.message ?: "Failed to launch ${app.name}" }
                                            }
                                        }
                                        .padding(vertical = 10.dp, horizontal = 4.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Column(modifier = Modifier.weight(1f)) {
                                        Text(app.name, style = MaterialTheme.typography.bodyMedium)
                                        if (app.category.isNotBlank()) {
                                            Text(
                                                text = app.category,
                                                style = MaterialTheme.typography.bodySmall,
                                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                            )
                                        }
                                    }
                                    if (launchingAppId == app.id) {
                                        CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                                    }
                                }
                                if (index < appsList.lastIndex) HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f))
                            }
                        }
                    }
                }
            },
            confirmButton = {
                TextButton(onClick = { showAppsMenu = false }, enabled = launchingAppId == null) {
                    Text("Close")
                }
            },
        )
    }
}

/**
 * How long a click gets to move the machine's pointer.
 *
 * A tap is sent to the machine, and what the machine puts under its pointer is
 * what says whether the keyboard belongs on screen. Asking straight away would
 * answer about the place it was clicked from rather than the place it was
 * clicked on: a quarter of a second is longer than the round trip and shorter
 * than a person's next tap.
 */
private const val KEYBOARD_SETTLE_MS = 250L

/**
 * How long a keyboard that has gone is given to prove that it has gone.
 *
 * The phone's keyboard animates in and out, so a zero inset for a frame or two is
 * an animation rather than a dismissal. Anything shorter than the animation reads
 * a raise as a hide and takes the typing bar away while it is arriving.
 */
private const val IME_SETTLE_MS = 240L

@Composable
private fun ScreenTopBar(
    mode: InputMode,
    actualSize: Boolean,
    settingsOpen: Boolean,
    onLeave: () -> Unit,
    onToggleMode: () -> Unit,
    onToggleFit: () -> Unit,
    onOpenApps: () -> Unit,
    onToggleSettings: () -> Unit,
) {
    Column(Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surfaceContainerLow)) {
        Row(
            Modifier.fillMaxWidth().height(44.dp).padding(horizontal = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            BarActionChip(onClick = onLeave, active = false, contentDescription = "Back") {
                Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back", modifier = Modifier.size(18.dp), tint = MaterialTheme.colorScheme.onSurface)
            }
            Spacer(Modifier.weight(1f))
            BarActionChip(onClick = onToggleMode, active = mode == InputMode.DIRECT, contentDescription = if (mode == InputMode.TRACKPAD) "Trackpad mode" else "Touch mode") {
                Icon(Icons.Default.TouchApp, contentDescription = null, modifier = Modifier.size(15.dp), tint = if (mode == InputMode.DIRECT) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant)
                Spacer(Modifier.width(4.dp))
                Text(if (mode == InputMode.TRACKPAD) "Trackpad" else "Touch", style = MaterialTheme.typography.labelMedium, color = if (mode == InputMode.DIRECT) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurface)
            }
            BarActionChip(onClick = onToggleFit, active = actualSize, contentDescription = if (actualSize) "Actual size" else "Fit screen") {
                Icon(Icons.Default.FitScreen, contentDescription = null, modifier = Modifier.size(15.dp), tint = if (actualSize) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant)
                Spacer(Modifier.width(4.dp))
                Text(if (actualSize) "1:1" else "Fit", style = MaterialTheme.typography.labelMedium, color = if (actualSize) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurface)
            }
            BarActionChip(onClick = onOpenApps, active = false, contentDescription = "Apps") {
                Icon(Icons.Default.Apps, contentDescription = "Apps", modifier = Modifier.size(17.dp), tint = MaterialTheme.colorScheme.onSurface)
            }
            BarActionChip(onClick = onToggleSettings, active = settingsOpen, contentDescription = "Settings") {
                Icon(Icons.Default.Tune, contentDescription = "Settings", modifier = Modifier.size(17.dp), tint = if (settingsOpen) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurface)
            }
        }
        HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f))
    }
}

@Composable
private fun BarActionChip(onClick: () -> Unit, active: Boolean, contentDescription: String, content: @Composable () -> Unit) {
    val bg = if (active) MaterialTheme.colorScheme.primary.copy(alpha = 0.12f) else Color.Transparent
    val borderColor = if (active) MaterialTheme.colorScheme.primary.copy(alpha = 0.5f) else Color.Transparent
    Row(
        Modifier.height(34.dp).clip(MaterialTheme.shapes.small).background(bg).border(0.5.dp, borderColor, MaterialTheme.shapes.small).clickable(onClickLabel = contentDescription, onClick = onClick).padding(horizontal = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.Center,
    ) { content() }
}

@Composable
private fun ScreenSettingsBar(preferredCodec: String, fps: Int, quality: Int, onCodec: (String) -> Unit, onFps: (Int) -> Unit, onQuality: (Int) -> Unit, onQualitySettled: () -> Unit) {
    Column(Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surfaceContainer)) {
        Column(Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 10.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Text("Codec", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.width(52.dp))
                listOf("h264", "jpeg").forEach { option -> SettingChoice(label = option, selected = preferredCodec == option, onClick = { onCodec(option) }) }
            }
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Text("FPS", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.width(52.dp))
                listOf(8, 15, 24, 30).forEach { value -> SettingChoice(label = value.toString(), selected = fps == value, onClick = { onFps(value) }) }
            }
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Quality", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.width(52.dp))
                Slider(value = quality.toFloat().coerceIn(10f, 95f), onValueChange = { onQuality(it.roundToInt()) }, onValueChangeFinished = onQualitySettled, valueRange = 10f..95f, modifier = Modifier.weight(1f), colors = SliderDefaults.colors(thumbColor = MaterialTheme.colorScheme.primary, activeTrackColor = MaterialTheme.colorScheme.primary, inactiveTrackColor = MaterialTheme.colorScheme.outlineVariant))
                Text(quality.toString(), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurface, modifier = Modifier.width(26.dp))
            }
        }
        HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f))
    }
}

@Composable
private fun SettingChoice(label: String, selected: Boolean, onClick: () -> Unit) {
    val bg = if (selected) MaterialTheme.colorScheme.primary.copy(alpha = 0.14f) else MaterialTheme.colorScheme.surfaceContainerLow
    val border = if (selected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.7f)
    val fg = if (selected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurface
    Box(Modifier.height(30.dp).clip(MaterialTheme.shapes.small).background(bg).border(0.5.dp, border, MaterialTheme.shapes.small).clickable(onClick = onClick).padding(horizontal = 10.dp), contentAlignment = Alignment.Center) {
        Text(label, style = MaterialTheme.typography.labelMedium, color = fg)
    }
}

@Composable
private fun ScreenBottomControls(
    onLeftDown: () -> Unit,
    onLeftUp: () -> Unit,
    onRightDown: () -> Unit,
    onRightUp: () -> Unit,
    onScroll: (Int) -> Unit,
    onMiddleClick: () -> Unit = {},
    socket: ScreenSocket,
) {
    val dividerColor = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f)
    Column(Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surfaceContainerLow)) {
        HorizontalDivider(thickness = 0.5.dp, color = dividerColor)
        Row(Modifier.fillMaxWidth().height(96.dp), verticalAlignment = Alignment.CenterVertically) {
            MouseClickCell(label = "Left click", modifier = Modifier.weight(1.6f), onDown = onLeftDown, onUp = onLeftUp)
            VerticalDivider(thickness = 0.5.dp, color = dividerColor)
            ScrollStripCell(modifier = Modifier.weight(0.55f), onScroll = onScroll, onMiddleClick = onMiddleClick)
            VerticalDivider(thickness = 0.5.dp, color = dividerColor)
            MouseClickCell(label = "Right click", modifier = Modifier.weight(1.6f), onDown = onRightDown, onUp = onRightUp)
        }
        HorizontalDivider(thickness = 0.5.dp, color = dividerColor)
        KeyboardBar(socket = socket, autoFocus = false, showShortcutRow = false)
    }
}

@Composable
private fun MouseClickCell(label: String, modifier: Modifier = Modifier, onDown: () -> Unit, onUp: () -> Unit) {
    var pressed by remember { mutableStateOf(false) }
    Box(
        modifier.semantics { contentDescription = label }.fillMaxHeight().background(if (pressed) MaterialTheme.colorScheme.primary.copy(alpha = 0.14f) else Color.Transparent).pointerInput(Unit) {
            detectTapGestures(onPress = { pressed = true; onDown(); try { tryAwaitRelease() } finally { pressed = false; onUp() } })
        },
        contentAlignment = Alignment.Center,
    ) {
    }
}

@Composable
private fun ScrollStripCell(modifier: Modifier = Modifier, onScroll: (Int) -> Unit, onMiddleClick: () -> Unit = {}) {
    var dragging by remember { mutableStateOf(false) }
    var wheelOffsetPx by remember { mutableFloatStateOf(0f) }
    val density = LocalDensity.current
    val stepPx = with(density) { 10.dp.toPx() }
    val ribWidthPx = with(density) { 16.dp.toPx() }
    val ribStrokePx = with(density) { 1.5.dp.toPx() }
    val ribColor = if (dragging) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.65f)
    Row(
        modifier.semantics { contentDescription = "Scroll" }.fillMaxHeight().background(if (dragging) MaterialTheme.colorScheme.primary.copy(alpha = 0.14f) else Color.Transparent).pointerInput(Unit) {
            var acc = 0f
            detectVerticalDragGestures(
                onDragStart = { dragging = true; acc = 0f },
                onDragEnd = { dragging = false; acc = 0f },
                onDragCancel = { dragging = false; acc = 0f },
            ) { _, dragAmount ->
                wheelOffsetPx = ((wheelOffsetPx + dragAmount) % stepPx + stepPx) % stepPx
                acc += dragAmount
                val step = 42f
                val notches = (acc / step).toInt()
                if (notches != 0) {
                    acc -= notches * step
                    onScroll(notches)
                }
            }
        }.pointerInput(Unit) {
            detectTapGestures(onTap = { onMiddleClick() })
        },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.Center,
    ) {
        Canvas(
            modifier = Modifier
                .width(24.dp)
                .fillMaxHeight()
                .padding(vertical = 8.dp)
                .clipToBounds(),
        ) {
            val cx = size.width / 2f
            val hw = ribWidthPx / 2f
            var y = wheelOffsetPx - stepPx
            while (y <= size.height + stepPx) {
                drawLine(
                    color = ribColor,
                    start = Offset(cx - hw, y),
                    end = Offset(cx + hw, y),
                    strokeWidth = ribStrokePx,
                )
                y += stepPx
            }
        }
    }
}

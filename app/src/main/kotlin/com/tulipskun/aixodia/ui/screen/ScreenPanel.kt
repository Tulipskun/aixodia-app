package com.tulipskun.aixodia.ui.screen

import android.util.Size
import android.view.TextureView
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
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
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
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
    var railOpen by rememberSaveable { mutableStateOf(false) }
    var mouseOpen by rememberSaveable { mutableStateOf(false) }
    var settingsOpen by rememberSaveable { mutableStateOf(false) }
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
    BackHandler(enabled = keyboardShown) { keyboardShown = false }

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
                    clearPicture()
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
                    failure = event.reason
                    clearPicture()
                }
                ScreenSocket.Event.Closed -> {
                    failure = failure ?: "the screen link closed"
                    clearPicture()
                }
            }
        }
    }

    // The system bars are drawn over the app (edge-to-edge), so the picture is
    // laid out inside them: without this the rail sits under the navigation bar
    // and cannot be reached.
    Column(modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing)) {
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
                problem != null -> Centered(problem)
                !hasPicture -> Box(
                    Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background),
                    contentAlignment = Alignment.Center,
                ) { CircularProgressIndicator() }
            }
            // The viewer's own chrome: a draggable three-dot rail that opens into
            // a black pill, exactly where RealVNC puts it, so the picture is the
            // screen rather than the top of a form.
            SessionChrome(
                // The chrome is laid over the whole picture: without a size of its
                // own it is anchored to its own content, which puts a rail that
                // should float in the corner of the screen at the corner of a
                // 54dp box — seen on the phone as a pill hanging off the edge.
                modifier = Modifier.fillMaxSize(),
                open = railOpen,
                mouse = mouseOpen,
                settings = settingsOpen,
                keyboard = keyboardShown,
                quality = quality,
                fps = fps,
                mode = mode,
                codec = preferredCodec ?: if (videoMode) "h264" else "jpeg",
                onOpen = { railOpen = it },
                onMouse = { mouseOpen = it },
                onSettings = { settingsOpen = it },
                onKeyboard = {
                    keyboardShown = !keyboardShown
                    if (keyboardShown) keyboardAsk++
                },
                onLeave = onLeave,
                onScroll = { notches ->
                    val (x, y) = surface.cursor
                        ?: surface.size?.let { it.width / 2 to it.height / 2 }
                        ?: (0 to 0)
                    socket.wheel(x, y, notches)
                },
                onMode = { wanted ->
                    mode = wanted
                    socket.keepInputMode(wanted.stored)
                },
                onCodec = { wanted ->
                    preferredCodec = wanted
                    socket.settings(codec = wanted)
                    socket.keepCodec(wanted)
                },
                onQuality = { value ->
                    quality = value
                    socket.settings(quality = value)
                },
                onQualitySettled = { socket.keepQuality(quality) },
                onFps = { value ->
                    fps = value
                    socket.settings(fps = value)
                    socket.keepFps(value)
                },
                onFit = {
                    if (view?.isActualSize() == true) view?.fitScreen() else view?.actualSize()
                },
                onHold = { button -> view?.holdButton(button) },
                onRelease = { view?.releaseButton() },
            )
        }
        if (keyboardShown) {
            KeyboardBar(socket, ask = keyboardAsk)
        }
    }
}

@Composable
private fun Centered(text: String) {
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
        Text(
            text,
            color = MaterialTheme.colorScheme.error,
            modifier = Modifier.padding(24.dp),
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

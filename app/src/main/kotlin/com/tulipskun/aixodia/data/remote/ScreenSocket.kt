package com.tulipskun.aixodia.data.remote

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import com.tulipskun.aixodia.SettingsStore
import java.io.IOException
import java.net.URLEncoder
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.locks.ReentrantLock
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.isActive
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import org.json.JSONObject
import kotlin.concurrent.withLock
import kotlin.random.Random

/**
 * Which way a two-finger drag turns the wheel.
 *
 * X has four wheel buttons: 4 and 5 are up and down, 6 and 7 left and right.
 * The engine only knows which to press if the client says which axis the
 * fingers moved along.
 */
enum class ScrollAxis(val wire: String) {
    VERTICAL("vertical"),
    HORIZONTAL("horizontal"),
}

/**
 * A terminal-shaped link to the engine's screen, instead of a shell.
 *
 * The engine sends the picture in tiles: a header, a tile count, then each
 * changed square as its own JPEG with the column and row it belongs on. Nothing
 * is sent when nothing moved, so a still screen costs no bytes at all — what
 * arrives is only what changed since the last frame the engine sent, which is
 * why a clock ticking in a corner is one tile and not the whole display.
 *
 * Fingers travel the other way as small JSON messages: a move, a press, a drag,
 * a wheel notch, a key. The engine translates those into X events, so the phone
 * drives the machine the way a mouse would.
 */
class ScreenSocket(
    private val settings: SettingsStore,
    private val room: RoomClient,
    private val clientToken: ClientToken = ClientToken.passThrough,
) {
    /** What the engine reports once the socket is up. */
    data class Hello(
        val width: Int,
        val height: Int,
        val fps: Int,
        val tile: Int,
        val quality: Int,
        val sharedMemory: Boolean,
        /** "jpeg" or "h264": which decoder the frames need. */
        val codec: String = "jpeg",
    )

    /**
     * One frame's worth of changed tiles, already decoded.
     *
     * A tile is drawn at `(col * tile, row * tile)`. Its bitmap is exactly the
     * tile's size, so a clipped edge tile needs no padding.
     */
    data class TilePatch(
        val col: Int,
        val row: Int,
        /**
         * The grid cell this tile belongs to, in picture pixels.
         *
         * A tile against the right or bottom edge is clipped to what is left of
         * the picture, so [bitmap] is smaller than the cell. Placing it by the
         * bitmap's size would pull it toward the origin and leave the real edge
         * unpainted, so the cell size travels with the tile.
         */
        val cell: Int,
        val bitmap: Bitmap,
    )

    sealed interface Event {
        data class Ready(val hello: Hello) : Event

    /**
     * One video frame, already parsed but not decoded.
     *
     * The access unit is Annex B — start codes, not length prefixes — because
     * that is what MediaCodec reads. Decoding is left to the view, which owns
     * the decoder's lifetime.
     */
    data class Video(
        val width: Int,
        val height: Int,
        val seq: Long,
        val cursor: Pair<Int, Int>?,
        /** True when this frame stands on its own, so decoding may start here. */
        val keyframe: Boolean,
        val accessUnit: ByteArray,
    ) : Event {
        // A data class with a ByteArray gets identity equality, which is right
        // here: two frames carrying the same bytes are still two frames.
        override fun equals(other: Any?): Boolean = this === other
        override fun hashCode(): Int = System.identityHashCode(this)
    }

        /**
         * A frame, and where the machine's pointer is while it is showing.
         *
         * The pointer is not in the pixels: X removes it from the framebuffer
         * before the capture ever sees it. So a client that wants to show a
         * cursor, the way a real remote desktop does, draws its own at [cursor]
         * and has to be told where that is. Null when the position is unknown.
         */
        data class Patch(
            val width: Int,
            val height: Int,
            val patches: List<TilePatch>,
            val cursor: Pair<Int, Int>? = null,
            /** The grid the tiles sit on, so [TilePatch.cell] can be trusted. */
            val tile: Int = 0,
            /** The frame's counter, so a missing frame can be noticed. */
            val seq: Long = 0,
        ) : Event
        /**
         * What the machine's pointer looks like right now.
         *
         * The phone has no pointer of its own, and the pointer it draws has to
         * change the way the machine's does: a hand over a link, an I-beam over
         * text, a watch over something loading. X keeps that as the cursor of
         * the window under the pointer, so the engine reads the pixels back with
         * XFixes and sends them here — a name cannot be used, because measured
         * on the engine's own display every cursor came back with an empty one.
         *
         * [rgba] is straight RGBA, row by row, `width * height * 4` bytes.
         */
        data class Cursor(
            /**
             * What the pointer is over: `text` when text can be typed there,
             * `pointer` for anything else.
             *
             * The machine answers this with the cursor the widget set, and the
             * engine reads it off the shape, so a tap knows whether the phone's
             * keyboard belongs on screen, and the pane knows which of its two
             * drawn shapes to show.
             */
            val role: String,
        ) : Event
        data class Failed(val reason: String) : Event
        data object Closed : Event
    }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    @Volatile private var socket: RoomSocket? = null
    private var job: Job? = null

    /**
     * Guards [socket], [job] and [target].
     *
     * A lock rather than `synchronized`: `synchronized` compiles to a monitor,
     * and ART's verifier rejects a monitor-held instruction that sits in a
     * suspend function's try range without a catch-all. A lock emits no monitor
     * opcodes, so neither the source shape nor R8 inlining a helper into the
     * dial loop can bring the monitor back.
     */
    private val lock = ReentrantLock()

    private val _state = MutableStateFlow(State.CLOSED)
    val state: StateFlow<State> = _state.asStateFlow()

    /**
     * What the pointer is over at its last report, as the engine read it.
     *
     * Read when a tap lands: a tap into something text can be typed into brings
     * the phone's keyboard up, and a tap anywhere else puts it away. Volatile
     * because the reader thread writes it and the touch thread reads it.
     */
    @Volatile
    var cursorRole: String = ROLE_POINTER
        private set

    private val events = Channel<Event>(Channel.BUFFERED)
    val stream: Flow<Event> = events.receiveAsFlow()

    /**
     * Where the link dials, and what it asks for, kept so a dropped one can be
     * redialled without the caller repeating itself.
     *
     * A screen is a live view of a machine that restarts, and a phone that
     * changes network underneath it. Redialling from the last request rather
     * than from nothing is what makes the window come back on its own.
     */
    private var target: String = ""
    @Volatile private var profile: Profile = Profile()

    enum class State { CLOSED, CONNECTING, OPEN }

    /** Opens the screen stream and restores it after a room disconnect. */
    fun connect(baseUrl: String, profile: Profile = Profile()) {
        lock.withLock {
            close()
            target = baseUrl.trim()
            this.profile = profile
            if (RoomClient.roomUrl(target) == null) {
                events.trySend(Event.Failed("no engine address"))
                return
            }
            _state.value = State.CONNECTING
            job = scope.launch { dialLoop() }
        }
    }

    /**
     * Redials the engine this phone is on now, not the one last dialled: a
     * return to the foreground after a switch must land on the selected
     * engine even when the pane's own reconnect-on-open has not run yet. The
     * captured target is only the fallback for a blank settings read.
     */
    fun reconnect() {
        scope.launch {
            val fromSettings = runCatching { settings.current().daemonUrl }
                .getOrDefault("")
                .trim().trimEnd('/')
            val url = fromSettings.ifBlank { lock.withLock { target }.trim().trimEnd('/') }
            if (url.isBlank()) return@launch
            connect(url, profile)
        }
    }

    /**
     * Dials the screen and pumps frames until the room drops or the window ends.
     *
     * The guarded updates live in plain helpers rather than in this method, and
     * the guard is [lock] rather than `synchronized`: a monitor held inside a
     * suspend function's try/catch/finally is emitted without a catch-all over
     * the monitor-held range, and ART's verifier then rejects the whole class
     * (VerifyError) the first time the screen is opened.
     */
    private suspend fun dialLoop() {
        val coroutine = currentCoroutineContext()
        var backoff = FIRST_RETRY_MS
        while (coroutine.isActive) {
            var opened = false
            var cancelled: CancellationException? = null
            var link: RoomSocket? = null
            try {
                // The address is read at every attempt, not remembered from
                // connect(): the engine this phone is on can move under a
                // redialling loop, and dialling the captured address would
                // keep the screen on the machine the user just left. Refusing
                // to dial a moved address (the mismatch guard this replaces)
                // was no better: the loop simply ended, and the screen stayed
                // black until the caller happened to reconnect it.
                val config = settings.current()
                if (RoomClient.roomUrl(config.daemonUrl) == null) {
                    throw IOException("no engine address")
                }
                lock.withLock { target = config.daemonUrl.trim().trimEnd('/') }
                val metadata = JSONObject().put("query", queryFor(profile))
                val dialled = room.socket(config.daemonUrl, clientToken.get(settings), RoomChannel.SCREEN, metadata)
                link = dialled
                coroutine.ensureActive()
                attach(dialled)
                val opening = withTimeoutOrNull(READY_TIMEOUT_MS) { dialled.receive() }
                    ?: throw IOException("no answer from the engine screen")
                val greeting = if (opening.kind == RoomKind.TEXT) JSONObject(opening.bytes.utf8()) else null
                if (greeting?.optString("type") != "hello") {
                    throw IOException(greeting?.optString("reason", "invalid screen greeting") ?: "invalid screen greeting")
                }
                val hello = Hello(
                    width = greeting.optInt("width"),
                    height = greeting.optInt("height"),
                    fps = greeting.optInt("fps"),
                    tile = greeting.optInt("tile"),
                    quality = greeting.optInt("quality"),
                    sharedMemory = greeting.optBoolean("shm"),
                    codec = greeting.optString("codec", "jpeg"),
                )
                coroutine.ensureActive()
                markOpen(hello)
                opened = true
                readFrames(dialled, hello)
                coroutine.ensureActive()
                markClosed()
            } catch (e: CancellationException) {
                cancelled = e
            } catch (e: Exception) {
                // A close this client asked for (leaving, backgrounding, a
                // redial replacing the link) is not a failure to show: it
                // used to land in the pane as "Room stream cancelled" over
                // a black screen. Only a drop nobody asked for is reported,
                // and the loop below redials it either way.
                if (coroutine.isActive && e !is RoomClientClosedException) markFailed(e)
            }
            link?.let(::closeLink)
            cancelled?.let { throw it }
            markConnecting()
            delay(if (opened) REDIAL_MS else jitteredBackoff(backoff, Random.nextDouble()))
            backoff = if (opened) FIRST_RETRY_MS else minOf(backoff * 2, MAX_RETRY_MS)
        }
    }

    private fun attach(link: RoomSocket) {
        lock.withLock { socket = link }
    }

    private fun markOpen(hello: Hello) {
        lock.withLock {
            drainEvents()
            cursorRole = ROLE_POINTER
            _state.value = State.OPEN
            events.trySend(Event.Ready(hello))
        }
    }

    private fun markClosed() {
        lock.withLock { events.trySend(Event.Closed) }
    }

    private fun closeLink(link: RoomSocket) {
        link.close()
        lock.withLock { if (socket === link) socket = null }
    }

    private fun markFailed(e: Exception) {
        lock.withLock { events.trySend(Event.Failed(e.message ?: "the screen link failed")) }
    }

    private fun markConnecting() {
        lock.withLock { _state.value = State.CONNECTING }
    }

    /** Credits bound the incoming queue while this reader decodes a frame. */
    private suspend fun readFrames(link: RoomSocket, hello: Hello) {
        val coroutine = currentCoroutineContext()
        var expected = -1L
        while (true) {
            val message = link.receive() ?: return
            if (message.kind == RoomKind.TEXT) {
                val parsed = JSONObject(message.bytes.utf8())
                when (parsed.optString("type")) {
                    "cursor" -> lock.withLock {
                        coroutine.ensureActive()
                        cursorRole = parsed.optString("role", ROLE_POINTER)
                        events.trySend(Event.Cursor(cursorRole))
                    }
                    "error" -> throw IOException(parsed.optString("reason", "no screen"))
                }
                continue
            }
            val frame = decodeFrame(message.bytes.toByteArray(), hello)
            lock.withLock {
                coroutine.ensureActive()
                if (frame != null) {
                    val seq = frameSeq(frame)
                    if (expected >= 0 && seq != expected) requestKeyframe()
                    expected = seq + 1
                }
                if (frame == null || !events.trySend(frame).isSuccess) requestKeyframe()
            }
        }
    }

    /** The sequence number a frame carries, whichever kind it is. */
    private fun frameSeq(frame: Event): Long = when (frame) {
        is Event.Patch -> frame.seq
        is Event.Video -> frame.seq
        else -> -1L
    }

    fun close() {
        lock.withLock {
            job?.cancel()
            job = null
            socket?.close()
            socket = null
            drainEvents()
            _state.value = State.CLOSED
        }
    }

    private fun drainEvents() {
        while (events.tryReceive().isSuccess) { /* The previous view has ended. */ }
    }

    /**
     * Pointer moved. Coordinates are in the captured screen's pixels.
     *
     * Coalesced in the outgoing queue: on a slow link a trackpad drag produces
     * moves far faster than credits return, and only the latest position is
     * worth sending. Queueing every one is what used to fill the queue and
     * get the whole stream cancelled.
     */
    fun move(x: Int, y: Int) {
        socket?.send("""{"type":"move","x":$x,"y":$y}""", coalesceKey = "move")
    }

    /**
     * Asks for every tile again.
     *
     * Only changed tiles are sent, so a patch that is dropped or cannot be
     * decoded is a hole that stays until that part of the screen changes — and
     * a still window may never change. Asking for a whole frame is the only way
     * to fill it. The engine answers this in JPEG mode as well as H.264.
     */
    fun requestKeyframe() = send("""{"type":"request_keyframe"}""")

    fun down(x: Int, y: Int, button: String = "left") =
        send("""{"type":"down","x":$x,"y":$y,"button":"$button"}""")

    fun up(x: Int, y: Int, button: String = "left") =
        send("""{"type":"up","x":$x,"y":$y,"button":"$button"}""")

    /**
     * A press, a walk to the destination, and a release — one message, so the
     * engine can pace the movement the machine needs to see.
     */
    fun drag(fromX: Int, fromY: Int, toX: Int, toY: Int, durationMs: Int, button: String = "left") =
        send(
            """{"type":"drag","from_x":$fromX,"from_y":$fromY,"to_x":$toX,"to_y":$toY,""" +
                """"button":"$button","duration_ms":$durationMs}""",
        )

    fun wheel(x: Int, y: Int, delta: Int, axis: ScrollAxis = ScrollAxis.VERTICAL) =
        send("""{"type":"wheel","x":$x,"y":$y,"delta":$delta,"axis":"${axis.wire}"}""")

    fun key(keysym: String, mods: List<String> = emptyList()) {
        val held = mods.joinToString(",") { "\"$it\"" }
        send("""{"type":"key","keysym":"$keysym","mods":[$held]}""")
    }

    /**
     * Types a string on the machine, in whatever language it is written in.
     *
     * Sent as text rather than as keys because a phone can type characters the
     * machine's own keyboard has no key for — Thai, emoji — and pressing keys by
     * name would drop them silently.
     */
    fun text(value: String) {
        if (value.isEmpty()) return
        // Built with the JSON encoder rather than interpolated: a quote or a
        // backslash in the text would otherwise break the message.
        val message = org.json.JSONObject().apply {
            put("type", "text")
            put("text", value)
        }.toString()
        send(message)
    }

    /**
     * Changes the picture without redialling.
     *
     * What is asked for here becomes the request a redial repeats, so a link
     * that comes back comes back at the sharpness the reader chose rather than at
     * whatever the engine's default happens to be.
     */
    fun settings(
        width: Int? = null,
        height: Int? = null,
        fps: Int? = null,
        tile: Int? = null,
        quality: Int? = null,
        codec: String? = null,
    ) {
        val parts = buildList {
            width?.let { add("\"width\":$it") }
            height?.let { add("\"height\":$it") }
            fps?.let { add("\"fps\":$it") }
            tile?.let { add("\"tile\":$it") }
            quality?.let { add("\"quality\":$it") }
            codec?.let { add("\"codec\":\"$it\"") }
        }
        if (parts.isEmpty()) return
        profile = profile.mergedWith(Profile(width = width, height = height, fps = fps, quality = quality, codec = codec))
        send("""{"type":"settings",${parts.joinToString(",")}}""")
    }

    /**
     * How sharp this phone last asked for the picture, or null if it never chose.
     *
     * Kept beside the rest of the app's settings rather than in the screen: a
     * quality that has to be set again on every visit is a control the reader has
     * to keep reaching for.
     */
    suspend fun savedQuality(): Int? = settings.screenQuality()

    /** Records the quality, so the next visit opens at it. */
    fun keepQuality(value: Int) {
        profile = profile.mergedWith(Profile(quality = value))
        scope.launch { settings.saveScreenQuality(value) }
    }

    /**
     * The frame rate this phone last asked for, or null if it never chose.
     *
     * A rate belongs to the link the phone is on, so it is remembered here
     * rather than left to the engine's default: a visit after an engine restart
     * should still open at the rate the reader picked.
     */
    suspend fun savedFps(): Int? = settings.screenFps()

    /** Records the frame rate, so the next visit opens at it. */
    fun keepFps(value: Int) {
        profile = profile.mergedWith(Profile(fps = value))
        scope.launch { settings.saveScreenFps(value) }
    }

    /**
     * Whether the picture travels as tiles or as video, for the next visit.
     *
     * A redial repeats the chosen codec through the profile, so switching stays
     * switched while the engine lasts; the store is what carries it across one.
     */
    suspend fun savedCodec(): String? = settings.screenCodec()

    fun keepCodec(name: String) {
        profile = profile.mergedWith(Profile(codec = name))
        scope.launch { settings.saveScreenCodec(name) }
    }

    /** Whether this phone pushes the pointer around or touches the screen. */
    suspend fun savedInputMode(): String? = settings.screenInputMode()

    fun keepInputMode(value: String) {
        scope.launch { settings.saveScreenInputMode(value) }
    }

    private fun send(text: String) {
        socket?.send(text)
    }

    /**
     * Where a client is asked to set the picture; all optional.
     *
     * A nested type of the socket rather than a companion's, so it can be named
     * from outside as `ScreenSocket.Profile` — a class declared inside a
     * companion is not reachable through the outer name.
     */
    data class Profile(
        val width: Int? = null,
        val height: Int? = null,
        val fps: Int? = null,
        val quality: Int? = null,
        val codec: String? = null,
    ) {
        /**
         * Fills in what [later] asks for.
         *
         * Nothing asked for erases what was already chosen: a settings message
         * carrying only a quality must not forget the size a redial needs.
         */
        fun mergedWith(later: Profile): Profile = Profile(
            width = later.width ?: width,
            height = later.height ?: height,
            fps = later.fps ?: fps,
            quality = later.quality ?: quality,
            codec = later.codec ?: codec,
        )
    }

    companion object {
        /**
         * Reads a frame without needing a socket, so the layout can be tested.
         *
         * The recovery callback is optional here: a test wants to see that a
         * frame is refused, and the caller decides what to do about it.
         */
        internal fun decodeFrame(bytes: ByteArray, fallbackGrid: Hello?): Event? {
        if (bytes.size < 8) return null
        val buffer = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        val headerLength = buffer.int
        if (headerLength < 0 || headerLength > bytes.size - 8) return null
        val header = ByteArray(headerLength)
        buffer.get(header)
        val headerJson = runCatching {
            JSONObject(String(header, Charsets.UTF_8))
        }.getOrNull() ?: return null

        // A video frame stops after the header: one access unit follows.
        if (headerJson.optString("type") == "video") {
            val unit = bytes.copyOfRange(4 + headerLength, bytes.size)
            if (unit.isEmpty()) return null
            val cursor = headerJson.optJSONArray("cursor")?.let { array ->
                if (array.length() == 2) array.optInt(0) to array.optInt(1) else null
            }
            return Event.Video(
                width = headerJson.optInt("width"),
                height = headerJson.optInt("height"),
                seq = headerJson.optLong("seq"),
                cursor = cursor,
                keyframe = headerJson.optBoolean("keyframe"),
                accessUnit = unit,
            )
        }

        val grid = headerJson.optInt("tile", fallbackGrid?.tile ?: 0).let { if (it > 0) it else DEFAULT_TILE }
        val count = buffer.int
        if (count < 0 || count > MAX_TILES) return null

        val patches = ArrayList<TilePatch>(count)
        repeat(count) {
            if (buffer.remaining() < 12) return null
            val col = buffer.short.toInt()
            val row = buffer.short.toInt()
            // Read rather than skipped: an edge tile is smaller than its cell and
            // the caller needs to know which cell it was cut from.
            buffer.short.toInt()
            buffer.short.toInt()
            val length = buffer.int
            if (length < 0 || length > buffer.remaining()) return null
            val jpeg = ByteArray(length)
            buffer.get(jpeg)
            val bitmap = BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size)
            // A tile that will not decode is a hole that stays until that tile
            // next changes, which may be never for a still window. The frame is
            // refused rather than passed on short: the caller asks for a whole
            // frame, which is the only way to fill the hole.
            if (bitmap == null) return null
            patches.add(TilePatch(col, row, grid, bitmap))
        }

        // The pointer comes as a two-element array, and only when the machine
        // could say where it was.
        val cursor = headerJson.optJSONArray("cursor")?.let { array ->
            if (array.length() == 2) array.optInt(0) to array.optInt(1) else null
        }

        return Event.Patch(
            width = headerJson.optInt("width"),
            height = headerJson.optInt("height"),
            patches = patches,
            cursor = cursor,
            tile = grid,
            seq = headerJson.optLong("seq"),
        )
        }

        /** A frame that claims more tiles than the grid could hold is refused. */
        private const val MAX_TILES = 4096

        /** The role of every shape that is not a text cursor. */
        const val ROLE_POINTER = "pointer"

        /** The role of the I-beam a widget shows when text can be typed. */
        const val ROLE_TEXT = "text"

        /** How long the engine has to answer a dial with hello. */
        private const val READY_TIMEOUT_MS = 10_000L

        /** How long a dropped picture waits for its redial; the engine is usually already back. */
        private const val REDIAL_MS = 1_000L

        /** The first wait after a refusal, doubled each time it is repeated. */
        private const val FIRST_RETRY_MS = 2_000L

        private const val MAX_RETRY_MS = 15_000L

        /** The picture parameters carried by the screen stream's open packet. */
        internal fun queryFor(profile: Profile): String = buildList {
            profile.width?.let { add("width=$it") }
            profile.height?.let { add("height=$it") }
            profile.fps?.let { add("fps=$it") }
            profile.quality?.let { add("quality=$it") }
            profile.codec?.let { add("codec=${URLEncoder.encode(it, "UTF-8")}") }
        }.joinToString("&")

        /**
         * The engine's own default, used only if a frame arrives before `hello`
         * or without a `tile` field — the value must never be guessed at, but a
         * placement needs some grid.
         */
        private const val DEFAULT_TILE = 64

        /**
         * Lays out a frame the way the socket does, for tests.
         *
         * Shared with the real path on purpose: a test that reimplements the
         * format can agree with itself while disagreeing with the engine.
         */
        internal fun decodeForTest(bytes: ByteArray): Event? = decodeFrame(bytes, null)

    }
}

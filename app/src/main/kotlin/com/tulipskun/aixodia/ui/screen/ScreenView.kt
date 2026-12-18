package com.tulipskun.aixodia.ui.screen

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.RectF
import android.os.SystemClock
import android.util.Size
import android.view.MotionEvent
import android.view.TextureView
import android.view.View
import android.view.ViewConfiguration
import com.tulipskun.aixodia.HapticStrength
import com.tulipskun.aixodia.data.remote.ScreenSocket
import com.tulipskun.aixodia.vibrateHaptic
import com.tulipskun.aixodia.data.remote.ScrollAxis
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.roundToInt
import kotlin.math.withSign

/**
 * The picture's geometry and the bitmap used for JPEG tiles.
 *
 * Tiles are painted straight onto one bitmap the size of the captured screen, so
 * a repaint is one draw call and a tile costs one `drawBitmap` at its offset. The
 * mosaic is never rebuilt from scratch: the engine only sends what changed, and
 * what did not change is still here.
 *
 * H.264 uses the same geometry for the pointer and gestures, with its pixels
 * drawn by a separate video texture.
 */
class ScreenSurface {
    private var frame: Bitmap? = null
    private val paint = Paint().apply { isFilterBitmap = true }

    var size: Size? = null
        private set

    fun sizeTo(width: Int, height: Int) {
        if (width <= 0 || height <= 0) return
        val current = size
        if (current != null && current.width == width && current.height == height) return
        size = Size(width, height)
        frame = null
    }

    /** Paints one frame's changed tiles into the picture. */
    fun paint(patch: ScreenSocket.Event.Patch) {
        sizeTo(patch.width, patch.height)
        val size = size ?: return
        if (patch.patches.isEmpty()) return
        val target = frame ?: Bitmap.createBitmap(size.width, size.height, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(target)
        for (tile in patch.patches) {
            val destination = tileRect(tile.col, tile.row, tile.cell, tile.bitmap.width, tile.bitmap.height)
            canvas.drawBitmap(tile.bitmap, null, destination, paint)
        }
        frame = target
    }

    companion object Place {
        /**
         * Where a tile's pixels land in the picture.
         *
         * The place comes from the grid, not from the tile's own size: a tile
         * against the right or bottom edge is clipped to what is left of the
         * picture, so it is smaller than its cell. Measuring by the bitmap would
         * pull such a tile toward the origin — a 720-high picture with 64-pixel
         * tiles leaves a last row 16 high, which would be drawn at 176 instead
         * of 704 — and the real edge would never be painted at all.
         */
        fun tileRect(col: Int, row: Int, cell: Int, width: Int, height: Int): RectF {
            val left = (col * cell).toFloat()
            val top = (row * cell).toFloat()
            return RectF(left, top, left + width, top + height)
        }
    }

    /**
     * Where the machine's pointer is drawn, in captured pixels, and the last
     * place the local finger left it.
     *
     * A remote desktop without a visible pointer is a guess: you move your
     * finger and hope the machine agrees. This is the arrow, drawn here.
     */
    @Volatile
    var cursor: Pair<Int, Int>? = null
        private set

    fun cursorTo(at: Pair<Int, Int>?) {
        cursor = at
    }

    /** Forgets the picture, for a link that has gone away. */
    fun clear() {
        size = null
        frame = null
        cursor = null
    }

    fun bitmap(): Bitmap? = frame
}

/**
 * The view that draws the picture and turns a finger into a mouse.
 *
 * In trackpad mode, movement steers the arrow and a stationary hold followed
 * by movement drags from the arrow. In touch mode, the press lands under the
 * finger immediately. Two fingers pinch to zoom, pan a zoomed picture, or
 * scroll on a fitted picture.
 */
@SuppressLint("ViewConstructor")
class ScreenView(context: Context) : View(context) {
    private var socket: ScreenSocket? = null
    private var surface: ScreenSurface? = null

    private val draw = Paint().apply {
        isAntiAlias = true
        // The screen is not a photo: nearest-neighbour keeps text legible when
        // the phone shows a smaller picture than the engine captured.
        isFilterBitmap = false
    }
    private val videoTransform = Matrix()
    private val appliedTransform = Matrix()
    private val cursorEdge = Paint().apply {
        isAntiAlias = true
        style = Paint.Style.STROKE
        strokeWidth = PointerArt.RIM
        color = Color.BLACK
    }
    private val cursorFill = Paint().apply {
        isAntiAlias = true
        style = Paint.Style.FILL
        color = Color.WHITE
    }

    /** Where the picture sits in this view: fitted, zoomed, panned. */
    private val viewport = Viewport()

    private val viewConfiguration = ViewConfiguration.get(context)
    private val touchSlop = viewConfiguration.scaledTouchSlop.toFloat()
    private val moveSlop = resources.displayMetrics.density // 1 dp while moving or lifting
    private var downAt = 0L
    private var lastX = 0f
    private var lastY = 0f
    private var movedEnough = false
    /** The widest finger count until the whole touch ends; zero between touches. */
    private var maxFingers = 0
    private data class Tap(val x: Float, val y: Float, val time: Long)
    private var lastTap: Tap? = null
    private var secondTap = false

    /**
     * Where the arrow is while a finger is moving it, in picture pixels.
     *
     * The machine sends its pointer back with every frame, but that echo is a
     * frame old. Adding a movement to it — as this view used to — makes the
     * arrow's travel depend on how fast the picture is arriving: a slow drag
     * moved it 0.3 of the finger's travel and a fast one 2.8 times as far, which
     * is neither predictable nor the same as RealVNC. The arrow therefore has a
     * position of its own for the length of a touch, seeded from the machine
     * when the touch begins, and the machine's echoes are left to draw it.
     */
    private var pointerX = -1
    private var pointerY = -1
    /** Movement owed to the arrow but not yet worth a whole pixel. */
    private var owedMoveX = 0f
    private var owedMoveY = 0f
    /** The hand's speed over the last stretch of the drag. */
    private val speedWindow = PointerSpeed.SpeedWindow()

    /** The texture beneath this view, when the picture is video. */
    var videoTexture: TextureView? = null
        set(value) {
            if (field === value) return
            field = value
            postInvalidateOnAnimation()
        }

    /**
     * Told when a tap lands on the picture as a click.
     *
     * A tap is the only moment the viewer learns what the machine put under it:
     * whether text can be typed there, so the keyboard belongs on screen. Told
     * after the click is sent, because it is the click that moves the machine's
     * pointer into the thing that was tapped.
     */
    var onClick: (() -> Unit)? = null

    /**
     * Whether a finger pushes the pointer or is the pointer.
     *
     * The pad is the default because it is the mode that works on a desktop too
     * big for the phone; touch mode is for one that already fits.
     */
    var inputMode: InputMode = InputMode.TRACKPAD
        set(value) {
            if (value == field) return
            cancelTouch()
            field = value
        }

    /** How hard a held finger kicks back; the panel wires this to the setting. */
    var hapticStrength: HapticStrength = HapticStrength.LIGHT

    /** The left press belongs to this touch until lift or interruption. */
    private var fingerPressed = false

    /** The button the panel is holding down, if any. */
    private var heldButton: String? = null
    private var panelPressDuringTouch = false

    private var lastMoveSent = -MOVE_INTERVAL_MS
    private var pendingMove: Pair<Int, Int>? = null
    private val settleRun = Runnable { flushMove() }

    // The held-still acknowledgement: fires once if the finger is still
    // down and unmoved when the long-press timeout passes, and is taken
    // away by lifting, canceling or starting to move.
    private val longPressRun = Runnable {
        if (maxFingers == 1 && !movedEnough) vibrateHaptic(hapticStrength, strong = true)
    }

    // Keep the tracked pair stable if another finger joins or leaves.
    private var firstPinchId = -1
    private var secondPinchId = -1
    private var pinchStartDistance = 0f
    private var pinchFocusX = 0f
    private var pinchFocusY = 0f
    private var scaling = false
    private var pictureMoved = false
    private var scrollFromX = 0f
    private var scrollFromY = 0f

    fun attach(socket: ScreenSocket, surface: ScreenSurface) {
        if (this.socket === socket && this.surface === surface) return
        cleared()
        this.socket = socket
        this.surface = surface
    }

    /** Holds the panel's chosen mouse button while a finger steers the pointer. */
    fun holdButton(button: String) {
        val socket = socket ?: return
        val at = arrow() ?: return
        if (heldButton == button) return
        releaseButton()
        flushMove()
        heldButton = button
        if (maxFingers != 0) panelPressDuringTouch = true
        if (!fingerPressed || button != "left") socket.down(at.first, at.second, button)
    }

    /** Lets go of a button the panel is holding, wherever the pointer ended up. */
    fun releaseButton() {
        val button = heldButton ?: return
        heldButton = null
        flushMove()
        if (!fingerPressed || button != "left") {
            arrow()?.let { (x, y) -> socket?.up(x, y, button) }
        }
    }

    /** Sends vertical wheel notches at the current pointer position. */
    fun scroll(notches: Int) {
        val socket = socket ?: return
        if (notches == 0) return
        val (px, py) = arrow() ?: return
        socket.wheel(px, py, notches, axis = ScrollAxis.VERTICAL)
    }

    /** Whether the panel is holding a button down right now. */
    fun isHoldingButton(): Boolean = heldButton != null

    /** Whether the picture is shown one pixel per pixel already. */
    fun isActualSize(): Boolean {
        val picture = surface?.size ?: return false
        return viewport.isActualSize(width, height, picture.width, picture.height)
    }

    /**
     * Pulls the arrow to the middle of the pane after the zoom changes.
     *
     * The arrow is moved, not the picture. Sliding the picture until the arrow
     * happened to be in the middle was reported from the phone as the view
     * flicking off to find the mouse: a jump of hundreds of pixels of desktop
     * for a pinch that had not asked the machine to move at all. So the pan is
     * left as the pinch made it and the arrow is put where the reader wants it,
     * which is the middle — the same relative position every other movement
     * keeps it in, and one the machine is told about, because on the machine the
     * pointer really has moved.
     */
    private fun pullArrowToCentre() {
        val picture = surface?.size ?: return
        if (width == 0 || height == 0) return
        val (midX, midY) = viewport.pictureAt(
            width / 2f,
            height / 2f,
            width,
            height,
            picture.width,
            picture.height,
        ) ?: return
        val wantX = midX.toInt()
        val wantY = midY.toInt()

        markCursor(wantX, wantY)
        sendMove(wantX, wantY)
        // And the picture is kept where the arrow now is, so the next drag slides
        // it rather than losing the middle first.
        viewport.followPointer(
            wantX.toFloat(),
            wantY.toFloat(),
            width,
            height,
            picture.width,
            picture.height,
        )
    }

    /** Scale the picture to fit the view: the whole desktop, small. */
    fun fitScreen(centrePointer: Boolean = true) {
        viewport.fit()
        if (centrePointer) pullArrowToCentre()
        postInvalidateOnAnimation()
    }

    /**
     * One picture pixel per screen pixel.
     *
     * A fitted 1920-wide desktop on a 1080-wide phone is at 56%, where small text
     * is unreadable; this is the reader saying "show it real" and panning around.
     */
    fun actualSize() {
        val picture = surface?.size ?: return
        viewport.actualSize(width, height, picture.width, picture.height)
        pullArrowToCentre()
        postInvalidateOnAnimation()
    }

    /** Puts a fresh frame on screen. Called from the socket's collector. */
    fun invalidateFrame() {
        postInvalidateOnAnimation()
    }

    /**
     * Whether the phone's keyboard is up, so the arrow belongs above it.
     *
     * Two places want the arrow: the middle of the pane when the picture is
     * being looked at, and just above the keyboard when something is being typed
     * into it — the field the reader pressed has to stay in sight while they
     * type. Setting this moves the picture there, eased, rather than jumping.
     */
    var typing: Boolean = false
        set(value) {
            if (field == value) return
            field = value
            settlePointer()
        }

    /**
     * Slides the picture so the arrow is where this view wants it — the middle,
     * or, while typing, just above the keyboard.
     *
     * A picture with no slack (fitted, or at an edge) cannot move, and then this
     * does nothing: the arrow is as central as the desktop allows, which is the
     * rule the viewer this copies follows.
     */
    fun settlePointer() {
        val picture = surface?.size ?: return
        if (width == 0 || height == 0) return
        val at = arrow() ?: return
        val centreX = width / 2f
        val centreY = if (typing) height - TYPING_MARGIN_DP * resources.displayMetrics.density else height / 2f
        val (toX, toY) = viewport.panFor(
            at.first.toFloat(),
            at.second.toFloat(),
            centreX,
            centreY,
            width,
            height,
            picture.width,
            picture.height,
        ) ?: return
        glideTo(toX, toY)
    }

    // The move in flight: where it began, where it is going, and when it began.
    private var glideFromX = 0f
    private var glideFromY = 0f
    private var glideToX = 0f
    private var glideToY = 0f
    private var glideStart = 0L
    private var gliding = false
    private val glideStep = object : Runnable {
        override fun run() {
            val picture = surface?.size ?: return
            val elapsed = (System.currentTimeMillis() - glideStart).toFloat()
            val t = if (Glide.MS <= 0L) 1f else elapsed / Glide.MS
            viewport.slideTo(
                Glide.at(glideFromX, glideToX, t),
                Glide.at(glideFromY, glideToY, t),
                width,
                height,
                picture.width,
                picture.height,
            )
            postInvalidateOnAnimation()
            if (t < 1f) {
                postOnAnimation(this)
            } else {
                gliding = false
            }
        }
    }

    /** Starts, or redirects, an eased slide of the picture to a pan. */
    private fun glideTo(panX: Float, panY: Float) {
        glideFromX = viewport.panX
        glideFromY = viewport.panY
        glideToX = panX
        glideToY = panY
        glideStart = System.currentTimeMillis()
        if (!gliding) {
            gliding = true
            post(glideStep)
        }
    }

    /**
     * The pane changed size: the keyboard came or went, or the phone turned.
     *
     * The picture is redrawn for the new shape, so the arrow lands somewhere
     * else on the glass without the machine's pointer having moved at all. A
     * viewer keeps it where the reader expects it — the middle, or above the
     * keyboard — and slides there rather than snapping.
     */
    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        if (oldw > 0 && oldh > 0) settlePointer()
    }

    /**
     * Drops the picture, keeping the reader's place in it.
     *
     * A redial — the engine restarting, the tunnel blinking — is not the reader
     * asking to start over: throwing the zoom away here is what made a magnified
     * desktop jump back to fitted a second after the reader pinched into it.
     * The zoom survives, and [fitScreen] is what forgets it, on purpose, when
     * the picture comes back a different size.
     */
    fun cleared() {
        removeCallbacks(settleRun)
        pendingMove = null
        cancelTouch()
        releaseButton()
        pointerX = -1
        pointerY = -1
        lastMoveSent = -MOVE_INTERVAL_MS
        gliding = false
        removeCallbacks(glideStep)
        postInvalidateOnAnimation()
    }

    override fun onDetachedFromWindow() {
        cleared()
        super.onDetachedFromWindow()
    }

    override fun onDraw(canvas: Canvas) {
        val picture = surface?.size ?: return
        val box = pictureRect(picture.width, picture.height)
        val texture = videoTexture
        if (texture != null) {
            // The overlay stays transparent. The video, cursor and touch mapping
            // all use this rectangle, including when the user zooms or pans.
            positionVideo(texture, box)
        } else {
            val bitmap = surface?.bitmap() ?: return
            canvas.drawBitmap(bitmap, null, box, draw)
        }
        drawCursor(canvas, picture.width, picture.height, box)
    }

    private fun positionVideo(texture: TextureView, box: RectF) {
        if (texture.width == 0 || texture.height == 0) return
        videoTransform.setScale(box.width() / texture.width, box.height() / texture.height)
        videoTransform.postTranslate(box.left, box.top)
        if (texture.getTransform(appliedTransform) != videoTransform) {
            texture.setTransform(videoTransform)
        }
    }

    /**
     * The arrow, at the pointer's place in the picture, scaled with it.
     *
     * Drawn after the tiles so it is never buried, and with a dark outline under
     * a light fill so it stays visible over both a white document and a black
     * terminal.
     */
    private fun drawCursor(canvas: Canvas, pictureWidth: Int, pictureHeight: Int, box: RectF) {
        // The arrow this view owns, not the machine's echo of it. The echo only
        // arrives with a picture, and a picture only arrives when pixels change —
        // so it lags a whole drag behind, and drawing it made the arrow the reader
        // was steering drift away from the pointer the taps actually clicked at.
        val at = arrow() ?: return
        if (pictureWidth <= 0 || pictureHeight <= 0 || box.width() <= 0f) return
        val scaleX = box.width() / pictureWidth
        val scaleY = box.height() / pictureHeight
        val x = box.left + at.first * scaleX
        val y = box.top + at.second * scaleY
        // A pointer that shrinks to nothing on a fitted picture is unreadable;
        // it keeps a floor size of its own, as the desktop viewers do. Shape,
        // size and rim live in [PointerArt], where they can be held to their
        // promises by a test instead of by eye.
        //
        // Two shapes, one of them drawn at a time: the arrow, and the text
        // cursor. The machine decides *which*, and only which — its own cursor
        // bitmap is never drawn here. That bitmap arrives with the place the
        // machine's pointer was at when it was read, and the machine only speaks
        // when a shape *changes*, so that place is frozen at the last change
        // (a phone was found drawing an I-beam over a tab strip 300 picture
        // pixels from where its pointer really was). Taking only the role means
        // the place is always the finger's and the shape is always the
        // machine's, and neither can contradict the other.
        val size = PointerArt.size(scaleX, scaleY)
        val text = socket?.cursorRole == ScreenSocket.ROLE_TEXT
        val path = if (text) PointerArt.pathText(x, y, size) else PointerArt.path(x, y, size)
        cursorEdge.strokeWidth = PointerArt.rim(size)
        canvas.drawPath(path, cursorEdge)
        canvas.drawPath(path, cursorFill)
    }

    /** Where the picture is drawn, after fit, zoom and pan. */
    private fun pictureRect(pictureWidth: Int, pictureHeight: Int): RectF {
        val box = viewport.box(width, height, pictureWidth, pictureHeight)
        return RectF(box.left, box.top, box.left + box.width, box.top + box.height)
    }

    /**
     * A point on the view, as a point on the captured screen.
     *
     * Outside the picture is clamped rather than dropped: a finger that leaves
     * the letterbox during a drag should keep dragging along the nearest edge,
     * the way a mouse at the edge of a screen does.
     */
    private fun toScreen(x: Float, y: Float): Pair<Int, Int>? {
        // The picture's size comes from the frame, not from the view: turning a
        // touch into a pointer position means undoing exactly what drawing did
        // — the fit, the zoom and the pan — so the two must share one rectangle.
        val picture = surface?.size ?: return null
        val box = pictureRect(picture.width, picture.height)
        if (box.width() <= 0f || box.height() <= 0f) return null
        val scaleX = picture.width / box.width()
        val scaleY = picture.height / box.height()
        val px = ((x - box.left) * scaleX).roundToInt().coerceIn(0, picture.width - 1)
        val py = ((y - box.top) * scaleY).roundToInt().coerceIn(0, picture.height - 1)
        return px to py
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (socket == null) return false
        if (event.actionMasked == MotionEvent.ACTION_DOWN) {
            beginTouch(event)
            return true
        }
        if (maxFingers == 0) return true

        when (event.actionMasked) {
            MotionEvent.ACTION_POINTER_DOWN -> {
                maxFingers = maxOf(maxFingers, event.pointerCount)
                if (event.pointerCount == 2) {
                    removeCallbacks(longPressRun)
                    flushMove()
                    releaseFinger()
                    beginTwoFingers(event, 0, 1)
                }
            }

            MotionEvent.ACTION_MOVE -> when {
                PointerPlan.carriesTwo(event.pointerCount) -> moveTwoFingers(event)
                maxFingers == 1 -> moveOneFinger(event)
                // After a pinch or scroll, the remaining finger can finish the
                // gesture but must not steer the arrow with the old coordinates.
                hypot(event.x - lastX, event.y - lastY) > touchSlop -> movedEnough = true
            }

            MotionEvent.ACTION_POINTER_UP -> liftPointer(event)
            MotionEvent.ACTION_UP -> finishTouch(event)
            MotionEvent.ACTION_CANCEL -> cancelTouch()
        }
        return true
    }

    private fun beginTouch(event: MotionEvent) {
        if (maxFingers != 0) cancelTouch()
        val picture = surface?.size ?: return
        if (width == 0 || height == 0) return
        // Take over from any viewport slide still in flight.
        gliding = false
        removeCallbacks(glideStep)
        downAt = event.eventTime
        lastX = event.x
        lastY = event.y
        movedEnough = false
        maxFingers = 1
        removeCallbacks(longPressRun)
        postDelayed(longPressRun, ViewConfiguration.getLongPressTimeout().toLong())
        pictureMoved = false
        panelPressDuringTouch = heldButton != null
        owedMoveX = 0f
        owedMoveY = 0f
        speedWindow.reset()
        secondTap = lastTap?.let {
            downAt - it.time <= ViewConfiguration.getDoubleTapTimeout() &&
                hypot(lastX - it.x, lastY - it.y) <= viewConfiguration.scaledDoubleTapSlop
        } == true
        lastTap = null

        if (inputMode == InputMode.DIRECT) {
            val at = toScreen(lastX, lastY) ?: return
            markCursor(at.first, at.second)
            if (panelPressDuringTouch) sendMove(at.first, at.second) else pressFinger(at)
        } else if (pointerX < 0 || pointerY < 0) {
            // A frame's cursor can be behind the local arrow. Seed once.
            val (x, y) = surface?.cursor ?: (picture.width / 2 to picture.height / 2)
            markCursor(x, y)
        }
    }

    private fun finishTouch(event: MotionEvent) {
        removeCallbacks(longPressRun)
        val count = maxFingers
        if (count == 1) moveOneFinger(event, lifting = true)
        flushMove()
        val clicked = !movedEnough && !panelPressDuringTouch
        val wasPressed = fingerPressed
        releaseFinger()
        maxFingers = 0
        if (!clicked) return

        if (inputMode == InputMode.DIRECT) {
            if (wasPressed) onClick?.invoke()
        } else {
            val (x, y) = arrow() ?: return
            val button = PointerPlan.tapButton(count)
            socket?.down(x, y, button)
            socket?.up(x, y, button)
            if (count == 1 && event.eventTime - downAt < ViewConfiguration.getLongPressTimeout()) {
                lastTap = Tap(lastX, lastY, event.eventTime)
            }
            onClick?.invoke()
        }
    }

    private fun cancelTouch() {
        removeCallbacks(longPressRun)
        flushMove()
        releaseFinger()
        maxFingers = 0
        lastTap = null
    }

    private fun pressFinger(at: Pair<Int, Int>) {
        flushMove()
        fingerPressed = true
        socket?.down(at.first, at.second)
    }

    private fun releaseFinger() {
        if (!fingerPressed) return
        fingerPressed = false
        if (heldButton != "left") arrow()?.let { (x, y) -> socket?.up(x, y) }
    }

    private fun flushMove() {
        val (x, y) = pendingMove ?: return
        pendingMove = null
        removeCallbacks(settleRun)
        socket?.move(x, y)
        lastMoveSent = SystemClock.uptimeMillis()
    }

    /** Send the newest move at the next available frame interval. */
    private fun sendMove(x: Int, y: Int) {
        if (socket == null) return
        val alreadyQueued = pendingMove != null
        pendingMove = x to y
        val wait = lastMoveSent + MOVE_INTERVAL_MS - SystemClock.uptimeMillis()
        when {
            wait <= 0L -> flushMove()
            !alreadyQueued -> postDelayed(settleRun, wait)
        }
    }

    /** Use sample times, including batched moves that began before the hold expired. */
    private fun moveOneFinger(event: MotionEvent, lifting: Boolean = false) {
        for (i in 0 until event.historySize) {
            oneFingerSample(
                event.getHistoricalX(i),
                event.getHistoricalY(i),
                event.getHistoricalEventTime(i),
            )
        }
        oneFingerSample(event.x, event.y, event.eventTime, lifting)
    }

    private fun oneFingerSample(x: Float, y: Float, time: Long, lifting: Boolean = false) {
        val dx = x - lastX
        val dy = y - lastY
        val distance = hypot(dx, dy)
        val wasMoving = movedEnough
        val slop = if (wasMoving) moveSlop else touchSlop
        if (distance <= slop) {
            if (wasMoving) speedWindow.measure(time, lastX, lastY)
            return
        }
        movedEnough = true
        if (!wasMoving) {
            removeCallbacks(longPressRun)
            // Lifting can finish a drag but cannot start a new one.
            if (lifting) return
            val heldStill = time - downAt >= ViewConfiguration.getLongPressTimeout()
            if (inputMode == InputMode.TRACKPAD && !panelPressDuringTouch && (heldStill || secondTap)) {
                arrow()?.let(::pressFinger)
            }
        }

        // Spend only the distance outside the dead zone. Once moving, keep the
        // filtered position so many small movements still add up.
        val share = 1f - slop / distance
        val moveX = dx * share
        val moveY = dy * share
        lastX = if (wasMoving) lastX + moveX else x
        lastY = if (wasMoving) lastY + moveY else y
        if (inputMode == InputMode.DIRECT) {
            val (px, py) = toScreen(lastX, lastY) ?: return
            if (px == pointerX && py == pointerY) return
            markCursor(px, py)
            sendMove(px, py)
        } else {
            val speed = speedWindow.measure(time, lastX, lastY)
            moveRelative(moveX, moveY, PointerSpeed.gain(speed))
        }
    }

    private fun moveRelative(dx: Float, dy: Float, gain: Float) {
        val picture = surface?.size ?: return
        val box = viewport.box(width, height, picture.width, picture.height)
        if (box.width <= 0f || box.height <= 0f) return
        owedMoveX += dx * (picture.width / box.width) * gain
        owedMoveY += dy * (picture.height / box.height) * gain
        val (stepX, leftX) = PointerSpeed.spend(owedMoveX)
        val (stepY, leftY) = PointerSpeed.spend(owedMoveY)
        owedMoveX = leftX
        owedMoveY = leftY
        val wantX = (pointerX + stepX).coerceIn(0, picture.width - 1)
        val wantY = (pointerY + stepY).coerceIn(0, picture.height - 1)
        if (wantX == pointerX && wantY == pointerY) return
        markCursor(wantX, wantY)
        viewport.followPointer(
            wantX.toFloat(),
            wantY.toFloat(),
            width,
            height,
            picture.width,
            picture.height,
        )
        sendMove(wantX, wantY)
    }

    private fun beginTwoFingers(event: MotionEvent, first: Int, second: Int) {
        firstPinchId = event.getPointerId(first)
        secondPinchId = event.getPointerId(second)
        val x0 = event.getX(first)
        val y0 = event.getY(first)
        val x1 = event.getX(second)
        val y1 = event.getY(second)
        pinchStartDistance = hypot(x0 - x1, y0 - y1)
        pinchFocusX = (x0 + x1) / 2f
        pinchFocusY = (y0 + y1) / 2f
        viewport.beginPinch(pinchFocusX, pinchFocusY)
        scrollFromX = pinchFocusX
        scrollFromY = pinchFocusY
        scaling = false
    }

    private fun liftPointer(event: MotionEvent) {
        val leaving = event.actionIndex
        val firstRemaining = if (leaving == 0) 1 else 0
        if (event.pointerCount == 2) {
            lastX = event.getX(firstRemaining)
            lastY = event.getY(firstRemaining)
            if (pictureMoved) pullArrowToCentre()
            pictureMoved = false
        } else {
            val leavingId = event.getPointerId(leaving)
            if (leavingId == firstPinchId || leavingId == secondPinchId) {
                val secondRemaining = if (leaving <= 1) 2 else 1
                beginTwoFingers(event, firstRemaining, secondRemaining)
            }
        }
    }

    private fun moveTwoFingers(event: MotionEvent) {
        val first = event.findPointerIndex(firstPinchId)
        val second = event.findPointerIndex(secondPinchId)
        if (first < 0 || second < 0) return
        for (i in 0 until event.historySize) {
            twoFingerSample(
                event.getHistoricalX(first, i), event.getHistoricalY(first, i),
                event.getHistoricalX(second, i), event.getHistoricalY(second, i),
            )
        }
        twoFingerSample(event.getX(first), event.getY(first), event.getX(second), event.getY(second))
    }

    private fun twoFingerSample(x0: Float, y0: Float, x1: Float, y1: Float) {
        val socket = socket ?: return
        val focusNowX = (x0 + x1) / 2f
        val focusNowY = (y0 + y1) / 2f
        val dx = focusNowX - pinchFocusX
        val dy = focusNowY - pinchFocusY
        val shift = hypot(dx, dy)
        val spread = hypot(x0 - x1, y0 - y1) - pinchStartDistance
        val zoomTravel = (abs(spread) - touchSlop).coerceAtLeast(0f).withSign(spread)
        // Small changes in finger spacing used to zoom the picture a fraction
        // and switch off scrolling. A real pinch owns the pair until it ends.
        if (pinchStartDistance > 0f && zoomTravel != 0f) scaling = true
        if (shift > touchSlop || scaling) movedEnough = true
        if (scaling || viewport.isZoomed) {
            if (scaling || pictureMoved || shift > touchSlop) {
                val ratio = if (scaling) 1f + zoomTravel / pinchStartDistance else 1f
                val slide = if (shift > touchSlop) 1f - touchSlop / shift else 0f
                applyZoom(viewport.pinchBase * ratio, dx * slide, dy * slide)
            }
            return
        }

        val across = PointerPlan.spend(focusNowX - scrollFromX, SCROLL_STEP_PX)
        val down = PointerPlan.spend(focusNowY - scrollFromY, SCROLL_STEP_PX)
        if (across == 0 && down == 0) return
        movedEnough = true
        val (px, py) = arrow() ?: return
        scrollFromX += across * SCROLL_STEP_PX
        scrollFromY += down * SCROLL_STEP_PX
        if (across != 0) socket.wheel(px, py, across, axis = ScrollAxis.HORIZONTAL)
        if (down != 0) socket.wheel(px, py, down, axis = ScrollAxis.VERTICAL)
    }

    /**
     * Puts the arrow in the middle of the desktop, and says so to the machine.
     *
     * A viewer connects to a desktop whose pointer is wherever the last session
     * left it — often in a corner — and on a phone with a trackpad there is no
     * way to tell where it is before the first movement, which makes that first
     * movement feel lost. RealVNC parks it in the middle on connecting, and so
     * does this: one known place to start aiming from.
     */
    fun centreArrow(): Boolean {
        if (socket == null) return false
        val picture = surface?.size ?: return false
        val x = picture.width / 2
        val y = picture.height / 2
        markCursor(x, y)
        sendMove(x, y)
        return true
    }

    private fun markCursor(x: Int, y: Int) {
        pointerX = x
        pointerY = y
        surface?.cursorTo(x to y)
        postInvalidateOnAnimation()
    }

    /** The local arrow takes precedence over a cursor echoed in an older frame. */
    private fun arrow(): Pair<Int, Int>? {
        if (pointerX >= 0 && pointerY >= 0) return pointerX to pointerY
        return surface?.cursor
    }

    /**
     * Sets the zoom, keeping the point under the fingers where it is.
     *
     * The picture is drawn centred plus `pan`; growing it by a factor while the
     * focus stays put means moving the centre by the same proportion, which is
     * what makes a pinch feel anchored rather than skating.
     */
    private fun applyZoom(wanted: Float, slideX: Float, slideY: Float) {
        val picture = surface?.size ?: return
        val oldZoom = viewport.zoom
        val oldX = viewport.panX
        val oldY = viewport.panY
        viewport.pinch(wanted, slideX, slideY, width, height, picture.width, picture.height)
        if (viewport.zoom == oldZoom && viewport.panX == oldX && viewport.panY == oldY) return
        pictureMoved = true
        // On the next frame, not now: touch events arrive faster than the screen
        // refreshes, and drawing per event is the other half of the stutter.
        postInvalidateOnAnimation()
    }

    companion object {
        /** Movement before a two-finger drag becomes a scroll notch. */
        private const val SCROLL_STEP_PX = 24f

        /**
         * The shortest gap between two pointer moves, in milliseconds.
         *
         * Sixteen is one frame at sixty a second: sending faster than the
         * machine can redraw costs a queue and gains nothing visible.
         */
        private const val MOVE_INTERVAL_MS = 16L

        /** How far above the keyboard the arrow is kept while typing. */
        private const val TYPING_MARGIN_DP = 56f
    }
}

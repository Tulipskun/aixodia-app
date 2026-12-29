package com.tulipskun.aixodia.term

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.RectF
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Rect
import android.graphics.Typeface
import android.os.Build
import android.text.InputType
import android.util.AttributeSet
import android.util.TypedValue
import android.view.ActionMode
import android.view.KeyEvent
import android.view.Menu
import android.view.MenuItem
import android.view.MotionEvent
import android.view.VelocityTracker
import android.view.View
import com.tulipskun.aixodia.HapticStrength
import com.tulipskun.aixodia.R
import com.tulipskun.aixodia.vibrateHaptic
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.OverScroller
import android.widget.Toast
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

/**
 * How long the layout has to hold still before the grid and the shell are
 * resized. The keyboard animates over several frames; resizing on each one
 * makes a full-screen program repaint repeatedly and moves lines in and out of
 * scrollback, which reads as a stuttering, half-drawn screen. Waiting for the
 * last frame sends one resize, at the size the user will actually type into.
 */
private const val RESIZE_SETTLE_MS = 60L

/**
 * Where the grid's top sits while the keyboard animates and the layout has
 * changed size but the grid deliberately has not (see the settle above).
 *
 * The anchor is the cursor row, not the page bottom. Bottom-anchoring a
 * partial page — prompt near the top, blank rows under it — shoves the
 * whole page up by the keyboard's height, so the prompt leaves the top of
 * the view for the length of the animation and only reappears once the
 * settled resize lands: the prompt visibly vanishes and comes back.
 *
 * Shrinking: shift up only once the keyboard would actually cover the
 * cursor, and then only enough to keep it riding the keyboard's top edge.
 * Growing: a cursor on the last row rides the falling keyboard down;
 * a partial page stays exactly where it was.
 */
internal fun terminalPanPx(
    scrollTopPx: Float,
    viewHeight: Int,
    gridRows: Int,
    cellHeight: Float,
    cursorRow: Int,
): Float {
    if (scrollTopPx > 0f || viewHeight <= 0 || gridRows <= 0 || cellHeight <= 0f) {
        return scrollTopPx
    }
    val gridHeight = gridRows * cellHeight
    return if (gridHeight > viewHeight) {
        minOf(0f, viewHeight - (cursorRow + 1) * cellHeight)
    } else if (cursorRow >= gridRows - 1) {
        viewHeight - gridHeight
    } else {
        0f
    }
}

/**
 * How long after a tap on the chrome to ask for the keyboard again. Moving
 * focus off a text editor makes the system hide the IME on its own; asking
 * once immediately can race that hide, so the request is repeated a moment
 * later, once the focus change has settled.
 */
private const val KEYBOARD_RESTORE_MS = 120L

/**
 * How long to keep looking for the line a rebuilt page temporarily lost. The
 * engine's replay of a pane's history lands in a few tens of milliseconds; after
 * that a memory of a page that never came back is only a trap, because the next
 * ordinary output would drag the reader up into history for no reason.
 */
private const val ANCHOR_RETRY_MS = 1_500L

private const val MENU_COPY = 1
private const val MENU_SELECT_ALL = 2
private const val MENU_SELECT_LINE = 3
private const val MENU_PASTE = 4

private const val HANDLE_NONE = 0
private const val HANDLE_START = 1
private const val HANDLE_END = 2

/**
 * Rows of finger travel that buy one wheel notch on a TUI that never asked for
 * the mouse. One notch a row floods a session that repaints its whole screen for
 * each of them; much coarser and the page stops following the finger.
 */
private const val TUI_ROWS_PER_NOTCH = 2f

/** A wheel's worth of notches in a single frame, so a fling cannot flood a pty. */
private const val MAX_NOTCHES_PER_FRAME = 6

/**
 * Floor on the gap between wheel messages to a program on the far side of a
 * tunnel, in milliseconds. Under it the replies arrive faster than they can be
 * painted and the page lags behind the finger by a queue.
 */
private const val WHEEL_MIN_INTERVAL_MS = 110L

/**
 * Draws a [TerminalEmulator] and turns fingers and keys into bytes. Everything
 * here is the app's own: the grid is painted with a [Paint], the keyboard is a
 * plain [InputConnection], and a tap becomes a mouse click only when the
 * program on the far end has asked for the mouse.
 */
class TerminalView @JvmOverloads constructor(
    context: Context,
    attrs: AttributeSet? = null,
) : View(context, attrs) {

    /** Where the bytes we produce go; the panel wires this to the socket. */
    var inputSink: ((ByteArray) -> Unit)? = null

    /** How hard a long-press kicks back; the panel wires this to the setting. */
    var hapticStrength: HapticStrength = HapticStrength.LIGHT

    /** Called when the grid size changed, so the panel can tell the engine. */
    var onResize: ((cols: Int, rows: Int) -> Unit)? = null

    /** Called on a mouse click, so the panel can nudge the soft keyboard. */
    var onUserInteraction: (() -> Unit)? = null

    /** Called when the view is at (or leaves) the live bottom. */
    var onScrollChanged: ((atBottom: Boolean) -> Unit)? = null

    /**
     * Called when text selection starts or ends. While a selection is live the
     * drawer must stop watching horizontal drags, or dragging a selection
     * handle would slide the menu open instead.
     */
    var onSelectionChanged: ((selecting: Boolean) -> Unit)? = null

    /**
     * Called when the current drag is locked to the vertical axis. The drawer
     * must stop watching horizontal movement for the rest of that gesture:
     * otherwise a little sideways drift halfway through a scroll hands the
     * touch stream to the menu and the terminal stops moving under the finger.
     */
    var onVerticalDrag: ((vertical: Boolean) -> Unit)? = null

    /** Called after a latched modifier is spent, so the key row can un-light. */
    var onModsConsumed: (() -> Unit)? = null

    // Latched by the Ctrl/Alt/Shift chips: they apply to the next thing
    // typed, then clear themselves, exactly as a one-shot modifier should.
    // Shift matters to one key only — Tab — because the soft keyboard
    // supplies letter case itself; a latched Shift plus Tab is the backtab.
    private var latchedCtrl = false
    private var latchedAlt = false
    private var latchedShift = false

    private var emulator: TerminalEmulator? = null

    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        typeface = Typeface.MONOSPACE
        isSubpixelText = true
    }
    private val boldPaint = Paint(paint).apply { typeface = Typeface.create(Typeface.MONOSPACE, Typeface.BOLD) }
    private val italicPaint = Paint(paint).apply { typeface = Typeface.create(Typeface.MONOSPACE, Typeface.ITALIC) }
    private val boldItalicPaint = Paint(paint).apply {
        typeface = Typeface.create(Typeface.MONOSPACE, Typeface.BOLD_ITALIC)
    }
    private val bgPaint = Paint().apply { style = Paint.Style.FILL }
    private val cursorPaint = Paint().apply { style = Paint.Style.FILL }

    // One BMP glyph can be drawn without allocating a String per cell per
    // frame — which matters while a finger is flinging a screenful.
    private val glyph = CharArray(2)

    // A whole run of plain cells is one drawText call instead of one per cell.
    // Reused so repainting does not allocate a String for every row.
    private var glyphRun = CharArray(256)

    var fontSizeSp = 13f
    /** -1 follows the guest's DECSCUSR; 0 block, 1 underline, 2 bar. */
    var forcedCursorStyle = -1
        set(value) {
            if (field == value) return
            field = value
            updateMetrics()
            requestLayout()
            invalidate()
        }

    private var cellWidth = 1f
    // What the font asks for one line, and what a row is actually painted at.
    // The row is stretched to divide the view exactly; see resizeToView.
    private var lineHeight = 1f
    private var cellHeight = 1f
    private var baseline = 0f

    // How far the page is pulled down over the live screen, in px: 0 shows the
    // prompt, more shows the scrollback the normal buffer keeps above it.
    private var scrollTopPx = 0f
        /**
         * Every pull of the page goes through here, so a rebuild that lands later
         * has something to rebuild *to*: the offset is a number of pixels over rows
         * a reset can throw away, and the line the reader chose is the part that
         * survives.
         */
        set(value) {
            field = value
            rememberAnchor()
        }
    private var pinnedToBottom = true
    private var lastHistoryRows = 0
    private var lastPageRows = 0
    // The line the top of the view was showing, remembered by what it says. The
    // engine answers an attach with the pane's whole history, that frame starts
    // with a reset, and a reset empties the scrollback the page offset is
    // measured against — so the reader is thrown back to the live screen even
    // though every line they were reading is in the new frame. tmux re-wraps that
    // history at whatever width the pane has now, so a row *number* is not the
    // thing that survives a rebuild; the row's text is.
    private var anchorText: String? = null
    private var anchorRow = -1
    private var anchorDeadline = 0L
    // Set while a rebuild is refilling: the page is briefly shorter than the line
    // being held, and giving up on the first chunk would give up on the replay.
    private var anchorPending = false
    private val scroller = OverScroller(context)
    private val velocityTracker = VelocityTracker.obtain()
    private var lastTouchY = 0f
    private var downY = 0f
    private var downX = 0f
    private var downTime = 0L
    private var dragging = false
    private var wheelAccum = 0f
    // When the last wheel message left, in uptime. A trip to the engine and back
    // costs a couple of hundred milliseconds on a tunnelled session, so a message
    // per frame only queues up: the page kept moving long after the finger had
    // stopped. One message this often keeps the page as close behind the thumb as
    // the tunnel allows and drops the rest.
    private var lastWheelAt = 0L
    // Set while a flick is still handing the program wheel notches; the drag that
    // began it has ended, so the notches come from the scroller's own physics.
    private var wheelFlinging = false
    private var wheelFlingLast = 0
    // The grid is expensive to paint cell by cell, and a resize asks for it
    // again on every frame of the keyboard's own animation. The painted grid is
    // kept as a bitmap and reused until the content, the size or the scroll
    // changes; the cursor and the selection draw on top of it.
    private var contentVersion = 0L

    private var gridCache: Bitmap? = null
    private var cacheVersion = -1L
    private var cacheWidth = 0
    private var cacheHeight = 0
    private var cachePan = Float.NaN
    // What the IME has composed and not committed, exactly as the shell's line
    // holds it. An update rewrites the end of it, and the only way to rewrite a
    // line that is not ours is to take back the characters it no longer has.
    private var composing = ""

    // Cursor/SGR blink phase, flipped by a timer while the view is attached.
    private var blinkOn = true
    private val blinkTick = object : Runnable {
        override fun run() {
            blinkOn = !blinkOn
            contentVersion++
            invalidate()
            postDelayed(this, 530L)
        }
    }

    // Decoded inline images, keyed by image id and the version they were
    // decoded from; a retransmit bumps the version and the bitmap follows.
    private val imageBitmaps = HashMap<Int, Pair<Int, Bitmap>>()
    private val imagePaint = Paint(Paint.FILTER_BITMAP_FLAG)
    // A drag chooses one axis at the first touch slop and keeps it until the
    // finger lifts. A vertical scroll must never become a drawer swipe midway.
    private var dragAxisLocked = false
    private var verticalDrag = false
    // A press that landed on a live selection is dismissing it, not asking for
    // the keyboard: reading and copying text must not summon the IME.
    private var pressDismissedSelection = false

    // A drag the program asked to hear about as mouse motion (1002/1003):
    // press went out when the drag locked, motion follows cell changes,
    // release ends it. Without this a drag was always a wheel, so vim
    // visual-drag and tmux border-drag could never happen.
    private var mouseDragActive = false
    private var mouseDragCol = -1
    private var mouseDragRow = -1

    private val touchSlop = android.view.ViewConfiguration.get(context).scaledTouchSlop
    private val minFlingVelocity = android.view.ViewConfiguration.get(context).scaledMinimumFlingVelocity
    private val maxFlingVelocity = android.view.ViewConfiguration.get(context).scaledMaximumFlingVelocity

    // Text selection: a long press selects a word and raises a floating action
    // bar with Copy. Both ends stay where the word starts and ends; the two
    // round handles below move one end each, the way text selection works in a
    // browser. The endpoints are always ordered, so copying is one walk from
    // the earlier cell to the later one.
    private val selectionPaint = Paint().apply {
        style = Paint.Style.FILL
        color = 0x664A90D9
    }
    private val density = resources.displayMetrics.density
    private val handleRadius = 8f * density
    private val handleGap = 2f * density
    private val handleTouchRadius = 24f * density
    private val handleFillPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.FILL
        color = 0xFFFFFFFF.toInt()
    }
    private val handleStrokePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        strokeWidth = 2f * density
        color = 0xFF4A90D9.toInt()
    }
    private var selecting = false
    private var selectingDrag = false
    private var selectingHandle = HANDLE_NONE
    private var selStartRow = 0
    private var selStartCol = 0
    private var selEndRow = 0
    private var selEndCol = 0
    private var selectionMode: ActionMode? = null

    private val longPress = Runnable { beginSelection(downX, downY) }

    private val restoreKeyboard = Runnable {
        if (!isAttachedToWindow) return@Runnable
        if (!isFocused) requestFocus()
        showSoftKeyboard()
    }

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        cursorPaint.color = TerminalColors.DEFAULT_CURSOR
        updateMetrics()
    }

    private fun updateMetrics() {
        paint.textSize = TypedValue.applyDimension(
            TypedValue.COMPLEX_UNIT_SP, fontSizeSp, resources.displayMetrics,
        )
        boldPaint.textSize = paint.textSize
        italicPaint.textSize = paint.textSize
        boldItalicPaint.textSize = paint.textSize
        // A monospace font is monospaced for every glyph, so one advance is the
        // cell width; the line box comes from the font metrics. Bold and italic
        // faces can have a taller ascent than the regular face. Measuring only
        // the regular one made the top of a bold first row (the TUI title, for
        // example) rise above y=0, where the view clipped it.
        cellWidth = paint.measureText("M").coerceAtLeast(1f)
        val metrics = listOf(paint, boldPaint, italicPaint, boldItalicPaint)
            .map { it.fontMetrics }
        val ascent = metrics.minOf { it.ascent }
        val descent = metrics.maxOf { it.descent }
        val leading = metrics.maxOf { it.leading }
        lineHeight = (descent - ascent + leading).coerceAtLeast(1f)
        cellHeight = lineHeight
        baseline = -ascent
    }

    fun setEmulator(emulator: TerminalEmulator) {
        if (this.emulator !== emulator) clearSelection()
        contentVersion++
        this.emulator = emulator
        emulator.setCellPixels(cellWidth.toInt(), cellHeight.toInt())
        resetScroll()
        resizeToView()
        invalidate()
    }

    override fun onFocusChanged(gainFocus: Boolean, direction: Int, previouslyFocusedRect: Rect?) {
        super.onFocusChanged(gainFocus, direction, previouslyFocusedRect)
        val em = emulator ?: return
        // DECSET 1004: vim/tmux dim or save on focus-out when told.
        if (em.focusTracking) {
            inputSink?.invoke(
                (if (gainFocus) "\u001b[I" else "\u001b[O").toByteArray(Charsets.US_ASCII),
            )
        }
        invalidate()
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        removeCallbacks(blinkTick)
        postDelayed(blinkTick, 530L)
    }

    fun emulator(): TerminalEmulator? = emulator

    // =======================================================================
    // geometry
    // =======================================================================

    /**
     * The keyboard slides in over several frames and the view is re-measured on
     * each one. Telling the shell to resize on every frame makes a full-screen
     * program repaint its whole screen each time, and moving the grid on every
     * frame is worse than either: it hands rows back and forth between the live
     * screen and the history while the shell is still writing to the size it was
     * last told, so output lands against a bottom edge that is moving. The floor
     * is therefore one settled size — grid and report together, once the layout
     * has been still for [RESIZE_SETTLE_MS] — unless the new height is the
     * settled one the panel already learned for this keyboard (see
     * [cachedKeyboardHeightPx]): a keyboard's height barely changes unless
     * the reader changes keyboards, so snap to the remembered final size
     * the moment the animation lands on it instead of making them wait
     * out the settle as well. A different keyboard simply misses the
     * prediction, takes the settle path, and refreshes the memory.
     */
    private val pendingResize = Runnable {
        resizeToView()
        val keyboardHeight = maxHeightPx - height
        if (keyboardHeight > 0 && keyboardHeight != cachedKeyboardHeightPx) {
            cachedKeyboardHeightPx = keyboardHeight
            onKeyboardHeightSettled?.invoke(keyboardHeight)
        }
    }
    private var sizedAtLeastOnce = false

    /** The settled keyboard height in px, as last learned; 0 = not learned yet. */
    var cachedKeyboardHeightPx: Int = 0

    /** Told when a settled resize teaches a new keyboard height. */
    var onKeyboardHeightSettled: ((Int) -> Unit)? = null

    /** Tallest height this view has been laid out at (keyboard down). */
    private var maxHeightPx = 0

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        if (h > maxHeightPx) maxHeightPx = h
        removeCallbacks(pendingResize)
        val predicted = cachedKeyboardHeightPx > 0 && maxHeightPx > 0 &&
            (h == maxHeightPx - cachedKeyboardHeightPx || h == maxHeightPx)
        if (sizedAtLeastOnce && !predicted) {
            // The keyboard is still moving. Let the layout settle first; the old
            // grid keeps drawing (clipped, if it is taller) until then.
            postDelayed(pendingResize, RESIZE_SETTLE_MS)
        } else {
            // The first measurement is not an animation: a terminal that waits
            // to tell the shell its real size starts at 80x24 and grows.
            sizedAtLeastOnce = true
            resizeToView()
        }
        // The canvas fills the new area immediately; the grid catches up.
        invalidate()
    }

    /**
     * Fit the grid to the view, holding the reader's place in the page, and tell
     * the shell the size it has never been given.
     *
     * Which row of the page sits at the top of the view is the anchor: rows of the
     * whole document, the history above the live screen and then its rows. A
     * resize moves rows across that boundary in both directions — down into the
     * history when the screen shortens, back up onto it when it lengthens — and
     * the screen-change callback `em.resize` fires only compensates for the first
     * of those, so the page is re-derived from the anchor rather than left to a
     * one-way delta.
     */
    private fun resizeToView() {
        val em = emulator ?: return
        if (cellWidth <= 0f || lineHeight <= 0f || width == 0 || height == 0) return
        val cols = (width / cellWidth).toInt().coerceAtLeast(1)
        // The row count is whole cells that fit; the strip left over below the
        // last row used to stay empty, which read as a blank line above the
        // keys. Share it out over the rows instead, so the page ends exactly
        // where the view does.
        val rows = (height / lineHeight).toInt().coerceAtLeast(1)
        val oldCellHeight = cellHeight
        cellHeight = height / rows.toFloat()
        val historyBefore = em.buffer.scrollback.size
        val topRowBefore = if (scrollTopPx > 0f) historyBefore - scrollTopPx / oldCellHeight else null
        if (cols == em.columns && rows == em.rows) {
            if (topRowBefore != null) {
                scrollTopPx = (em.buffer.scrollback.size - topRowBefore) * cellHeight
                clampScroll()
            }
            lastHistoryRows = em.buffer.scrollback.size
            lastPageRows = pageRows()
            if (cellHeight != oldCellHeight) invalidate()
            return
        }
        em.setCellPixels(cellWidth.toInt(), cellHeight.toInt())
        em.resize(cols, rows)
        onResize?.invoke(cols, rows)
        if (em.inBandResize) {
            inputSink?.invoke(
                "\u001b[48;$rows;$cols;${height};${width}t".toByteArray(Charsets.US_ASCII),
            )
        }
        if (topRowBefore != null) {
            scrollTopPx = ((em.buffer.scrollback.size - topRowBefore) * cellHeight).coerceAtLeast(0f)
        }
        lastHistoryRows = em.buffer.scrollback.size
        lastPageRows = pageRows()
        clampScroll()
        rememberAnchor()
        invalidate()
    }


    /**
     * Rows of history the page may be pulled down over the live screen.
     * The alternate screen has none of its own, and a program that asked for
     * the mouse takes a drag as a wheel instead, so in both cases the page
     * stays exactly where the program put it.
     */
    private fun maxScrollPx(): Float {
        val em = emulator ?: return 0f
        if (em.mouseReporting() || em.alternateScreen) return 0f
        return em.buffer.scrollback.size * cellHeight
    }

    private fun clampScroll() {
        scrollTopPx = scrollTopPx.coerceIn(0f, maxScrollPx())
        val atBottom = scrollTopPx <= 0f
        if (atBottom != pinnedToBottom) {
            pinnedToBottom = atBottom
            onScrollChanged?.invoke(atBottom)
        }
    }

    /** Set the one-shot Ctrl/Alt/Shift chips; they are spent by the next keystroke. */
    fun setLatchedMods(ctrl: Boolean, alt: Boolean, shift: Boolean) {
        latchedCtrl = ctrl
        latchedAlt = alt
        latchedShift = shift
    }

    /**
     * Text produced by the keyboard. A latched modifier is applied to the
     * first character and then released, so Ctrl then c really does send 0x03;
     * Shift leaves a letter the IME already capitalised alone and capitalises
     * a lowercase one. The rest of a multi-character commit rides unchanged.
     */
    fun sendTyped(text: String) {
        if (text.isEmpty()) return
        if (!latchedCtrl && !latchedAlt && !latchedShift) {
            sendText(text)
            return
        }
        val mods = latchMods()
        consumeLatch()
        sendText(TerminalKeys.typed(text, mods))
    }

    private fun latchMods() = KeyMods(latchedCtrl, latchedAlt, latchedShift)

    /** Sends a key the on-screen bar drew, then spends the latches like a keystroke. */
    fun sendChord(bytes: ByteArray) {
        if (bytes.isEmpty()) return
        sendBytes(bytes)
        consumeLatch()
    }

    /** An arrow from the bar: application mode and the latches belong to the view. */
    fun sendBarCursor(final: Char) {
        val mods = latchMods()
        val bytes = emulator?.cursorKey(final, mods)
            ?: TerminalKeys.cursor(final, mods, false).toByteArray(Charsets.US_ASCII)
        sendBytes(bytes)
        consumeLatch()
    }

    /**
     * The IME's Backspace. A latched modifier makes it that chord — Ctrl is the
     * readline word-erase — the same bytes the hardware path sends.
     */
    fun deleteBackward(count: Int) {
        if (count <= 0) return
        val mods = latchMods()
        if (mods.any) {
            sendText(TerminalKeys.backspace(mods))
            consumeLatch()
            return
        }
        repeat(count) { sendText(TerminalKeys.backspace(KeyMods.NONE)) }
    }

    /**
     * The syllable the IME is building, replacing whatever it was building a
     * moment before. What the two versions share stays on the line; the rest is
     * taken back and retyped, which is the only edit a line the shell owns
     * understands. Without this a Thai keyboard shows nothing at all until the
     * reader presses space, because a composition is not a commit.
     */
    fun updateComposing(text: String) {
        val edit = TerminalCompose.edit(composing, text)
        composing = text
        if (edit.erases > 0) deleteBackward(edit.erases)
        if (edit.types.isNotEmpty()) sendText(edit.types)
    }

    /**
     * The composition is over, and what it put on the line belongs to the shell
     * now. A commit arrives through here too when the keyboard was satisfied
     * with what it had already shown: those bytes are on the line, so ending the
     * record is the whole of the job.
     */
    fun endComposing() {
        composing = ""
    }

    /** The text the IME settled on, in place of the one it was showing. */
    fun commitComposed(text: String) {
        // A multi-line commit is a paste, whatever door it came through.
        // Into a bracketed-paste program it must arrive bracketed, or each
        // line executes / autoindents on its own.
        val em = emulator
        if (composing.isEmpty() && em != null && em.bracketedPaste &&
            ('\n' in text || '\r' in text)
        ) {
            pasteText(text)
            return
        }
        val edit = if (text.isNotEmpty() && text[0].code < 0x20) {
            // A control submits or moves; it does not replace the syllable the
            // reader was offered, which is already sitting on the line.
            TerminalCompose.Edit(erases = 0, types = text)
        } else {
            TerminalCompose.edit(composing, text)
        }
        composing = ""
        if (edit.erases > 0) deleteBackward(edit.erases)
        if (edit.types.isNotEmpty()) sendTyped(edit.types)
    }

    /** Called by the panel whenever the emulator produced output. */
    fun onContentChanged() {
        contentVersion++
        val em = emulator
        val rows = em?.buffer?.scrollback?.size ?: 0
        val page = pageRows()
        // A page that got *shorter* was rebuilt — the engine's reset, or history
        // trimmed at its cap — and the offset is about to be measured against rows
        // that are gone. This is noted before the offset moves, because moving it
        // is what drops the memory being held. The search is given its time from
        // here, not from when the reader dragged: a page held for a quiet minute
        // and then rebuilt under them is exactly the case this exists for, and the
        // refill itself is what has to finish before the memory is given up on.
        if (page < lastPageRows && anchorText != null) {
            anchorPending = true
            anchorDeadline = android.os.SystemClock.uptimeMillis() + ANCHOR_RETRY_MS
        }
        // New output pushes rows off the live screen into the history above it.
        // Measuring the page from the bottom, each of those rows would slide the
        // text the reader is looking at down one line; adding the same height
        // back holds the history still, the way a terminal does when you read it
        // while something keeps printing.
        if (rows > lastHistoryRows && scrollTopPx > 0f) {
            scrollTopPx += (rows - lastHistoryRows) * cellHeight
        }
        lastHistoryRows = rows
        clampScroll()
        if (anchorPending) restoreAnchor()
        if (scrollTopPx > 0f) anchorPending = false
        lastPageRows = page
        rememberAnchor()
        invalidate()
    }

    /** Rows in the whole document: the history the normal buffer keeps, then the screen. */
    private fun pageRows(): Int {
        val buffer = emulator?.buffer ?: return 0
        return buffer.scrollback.size + buffer.lines.size
    }

    /** The row at a page index, counting from the top of the history. */
    private fun pageRow(index: Int): TerminalRow? {
        val buffer = emulator?.buffer ?: return null
        val history = buffer.scrollback
        return if (index < history.size) history.getOrNull(index) else buffer.lines.getOrNull(index - history.size)
    }

    /** The line at the top of the view, or null for a blank one — a blank matches everywhere. */
    private fun topRowText(): String? {
        val em = emulator ?: return null
        if (scrollTopPx <= 0f || cellHeight <= 0f) return null
        val index = (em.buffer.scrollback.size - (scrollTopPx / cellHeight).toInt()).coerceIn(0, pageRows() - 1)
        return pageRow(index)?.text()?.takeIf { it.isNotEmpty() }
    }

    /** Keep the line the reader is looking at, and how far down it was. */
    private fun rememberAnchor() {
        val text = topRowText()
        if (text != null && scrollTopPx > 0f) {
            anchorText = text
            anchorRow = (emulator!!.buffer.scrollback.size - (scrollTopPx / cellHeight).toInt())
                .coerceIn(0, pageRows() - 1)
            return
        }
        if (anchorPending) return
        clearAnchor()
    }

    /**
     * Look for the remembered line in the rebuilt page and slide it back to the
     * top of the view. The nearest match wins: a rewrap keeps the shape of the
     * page even where it changes the number of rows.
     */
    private fun restoreAnchor() {
        val want = anchorText ?: return
        if (android.os.SystemClock.uptimeMillis() > anchorDeadline) {
            anchorPending = false
            clearAnchor()
            return
        }
        val buffer = emulator?.buffer ?: return
        val history = buffer.scrollback
        val total = history.size + buffer.lines.size
        var best = -1
        var bestGap = Int.MAX_VALUE
        for (i in 0 until total) {
            val text = (if (i < history.size) history[i] else buffer.lines[i - history.size]).text()
            if (text != want) continue
            val gap = kotlin.math.abs(i - anchorRow)
            if (gap < bestGap) {
                bestGap = gap
                best = i
            }
        }
        if (best < 0) return
        scrollTopPx = ((history.size - best) * cellHeight).coerceAtLeast(0f)
        clampScroll()
    }

    /** The reader dragged or typed onto the live screen; nothing is being held. */
    private fun clearAnchor() {
        anchorText = null
        anchorRow = -1
        anchorDeadline = 0L
        anchorPending = false
    }

    /**
     * Repaint every row, not just the cells the last write touched. A fresh
     * stream has no local dirty region to rely on: its replay may start with
     * the screen still showing the previous connection. The version bump is
     * what makes the repaint real — without it the bitmap cache happily
     * draws the last frame again and the replay that already landed in the
     * buffer never reaches the glass until something else invalidates.
     */
    fun redrawAll() {
        contentVersion++
        invalidate()
    }

    /** A copyable dump of what this view is actually showing, for debug dialogs. */
    fun debugState(): String {
        val em = emulator ?: return "view size: ${width}x$height\nno emulator bound"
        val buffer = em.buffer
        val page = buffer.scrollback + buffer.lines
        val cell = if (cellHeight > 0f) cellHeight else 1f
        val topIndex = if (page.isEmpty()) {
            -1
        } else {
            (buffer.scrollback.size - (scrollTopPx / cell).toInt()).coerceIn(0, page.size - 1)
        }
        return buildString {
            append("view size: ").append(width).append("x").append(height).append('\n')
            append("cell: ").append(cellWidth).append(" x ").append(cellHeight)
                .append(" baseline ").append(baseline).append('\n')
            append("emulator: ").append(em.columns).append("x").append(em.rows)
                .append(" cursor=").append(buffer.cursorRow).append(",").append(buffer.cursorCol)
                .append(" alt=").append(em.alternateScreen).append('\n')
            append("scrollback rows: ").append(buffer.scrollback.size)
                .append(", live rows: ").append(buffer.lines.size)
                .append(", live nonblank: ").append(buffer.lines.count { !it.isBlank() }).append('\n')
            append("pan (scrollTopPx): ").append(scrollTopPx).append('\n')
            append("top visible row: [").append(page.getOrNull(topIndex)?.text().orEmpty()).append("]\n")
            append("first live row: [").append(buffer.lines.firstOrNull()?.text().orEmpty()).append("]\n")
            append("last live row: [").append(buffer.lines.lastOrNull()?.text().orEmpty()).append("]\n")
            append("contentVersion/cacheVersion: ").append(contentVersion).append("/").append(cacheVersion)
        }
    }

    fun scrollToBottom() {
        resetScroll()
        invalidate()
    }

    /** Changes the cell size live without rebuilding the view. */
    fun setFontSize(sizeSp: Float) {
        val clamped = sizeSp.coerceIn(10f, 24f)
        if (fontSizeSp == clamped) return
        fontSizeSp = clamped
        updateMetrics()
        // The grid is a function of the cell size: without re-fitting, a
        // larger font clipped and a smaller one underfilled until some
        // unrelated layout change happened to resize.
        resizeToView()
        contentVersion++
        invalidate()
    }

    // ---- search -----------------------------------------------------------

    private var searchMatches: List<TerminalEmulator.Match> = emptyList()
    private var searchIndex = -1
    private var searchQuery = ""
    private var promptIndex = -1

    /** Searches the page and jumps to the first match; returns match count. */
    fun search(query: String): Int {
        val em = emulator ?: return 0
        searchQuery = query
        searchMatches = em.findMatches(query)
        searchIndex = if (searchMatches.isEmpty()) -1 else 0
        searchMatches.getOrNull(searchIndex)?.let { revealMatch(it) }
        contentVersion++
        invalidate()
        return searchMatches.size
    }

    /** Moves to the next or previous match; returns the current match number. */
    fun stepSearch(forward: Boolean): Int {
        if (searchMatches.isEmpty()) return 0
        searchIndex = (searchIndex + if (forward) 1 else -1 + searchMatches.size) % searchMatches.size
        revealMatch(searchMatches[searchIndex])
        contentVersion++
        invalidate()
        return searchIndex + 1
    }

    fun clearSearch() {
        searchMatches = emptyList()
        searchIndex = -1
        searchQuery = ""
        contentVersion++
        invalidate()
    }

    /** Jumps to the next/previous shell prompt; returns the 1-based position. */
    fun jumpPrompt(forward: Boolean): Int {
        val em = emulator ?: return 0
        val prompts = em.findPrompts()
        if (prompts.isEmpty()) return 0
        promptIndex = if (promptIndex < 0) {
            if (forward) prompts.lastIndex else 0
        } else {
            (promptIndex + if (forward) 1 else probesCount(prompts.size)) % prompts.size
        }
        revealMatch(prompts[promptIndex])
        return promptIndex + 1
    }

    private fun probesCount(size: Int): Int = if (size <= 1) 0 else size - 1

    /**
     * The page row under a y coordinate, counting from the top of the
     * history. Drawing puts live row v at v*cellHeight+pan and history row
     * i at (i-history)*cellHeight+pan, so the document index is
     * history + (y-pan)/cellHeight — the formula selection, links and
     * search all share.
     */
    private fun pageRowAt(y: Float): Int {
        val em = emulator ?: return 0
        if (cellHeight <= 0f) return 0
        val history = em.buffer.scrollback.size
        val index = history + kotlin.math.floor((y - scrollTopPx) / cellHeight).toInt()
        return index.coerceIn(0, maxOf(0, pageRows() - 1))
    }

    /** The top edge of a page row, in view pixels. */
    private fun pageRowTop(pageRow: Int): Float {
        val history = emulator?.buffer?.scrollback?.size ?: 0
        return (pageRow - history) * cellHeight + scrollTopPx
    }

    /** A link under a tap: an OSC 8 target first, then a bare URL in text. */
    private fun urlAt(x: Float, y: Float): String? {
        val em = emulator ?: return null
        if (cellHeight <= 0f || cellWidth <= 0f) return null
        val row = pageRow(pageRowAt(y)) ?: return null
        val col = (x / cellWidth).toInt().coerceIn(0, maxOf(0, row.columns - 1))
        row.linkAt(col)?.let { return it }
        // Build the row text with a column map, so wide and combining
        // glyphs before the URL do not shift the hit test off it.
        val text = StringBuilder()
        val colOfChar = ArrayList<Int>()
        var c = 0
        while (c <= row.lastWritten && c < row.columns) {
            val cp = row.chars[c]
            if (cp != 0) {
                val glyph = String(Character.toChars(cp)) + (row.combiningAt(c) ?: "")
                text.append(glyph)
                repeat(glyph.length) { colOfChar += c }
            }
            c += maxOf(1, row.width[c].toInt())
        }
        val urls = Regex("https?://[^\\s]+").findAll(text)
        return urls.firstOrNull { match ->
            val from = colOfChar.getOrNull(match.range.first) ?: return@firstOrNull false
            val to = colOfChar.getOrNull(match.range.last) ?: return@firstOrNull false
            col in from..to
        }?.value?.trimEnd('.', ',', ')', ']', '}', ';', ':')
    }

    private fun revealMatch(match: TerminalEmulator.Match) {
        val em = emulator ?: return
        val center = match.row - pageRows() / 2
        val history = em.buffer.scrollback.size
        scroller.forceFinished(true)
        scrollTopPx = ((history - center) * cellHeight).coerceAtLeast(0f)
        clearAnchor()
        clampScroll()
        invalidate()
    }

    /** Back onto the live screen, with the history count re-anchored to it. */
    private fun resetScroll() {
        scroller.forceFinished(true)
        scrollTopPx = 0f
        lastHistoryRows = emulator?.buffer?.scrollback?.size ?: 0
        lastPageRows = pageRows()
        clearAnchor()
        clampScroll()
    }

    fun pageUp() {
        // PgUp stays a key rather than a page of local history: a program that
        // owns the screen (less, vim, opencode) pages with exactly this byte,
        // and reading a plain prompt's scrollback is what dragging is for.
        inputSink?.invoke("\u001b[5~".toByteArray())
    }

    fun pageDown() {
        inputSink?.invoke("\u001b[6~".toByteArray())
    }

    // =======================================================================
    // drawing
    // =======================================================================

    override fun onDraw(canvas: Canvas) {
        val em = emulator ?: return
        canvas.drawColor(if (em.reverseVideo) em.dynamicFg else em.dynamicBg)
        val buffer = em.buffer
        // While the keyboard animates, the layout has already changed size
        // but the grid deliberately has not (see onSizeChanged's settle):
        // the page is taller or shorter than the view for a few frames.
        // The pan anchors on the cursor row (see terminalPanPx) so the
        // prompt stays on screen through every frame of the animation.
        val pan = terminalPanPx(
            scrollTopPx, height, buffer.lines.size, cellHeight, buffer.cursorRow,
        )
        val cache = gridCache
        val cacheHit = cache != null && cacheVersion == contentVersion &&
            cacheWidth == width && cacheHeight == height && cachePan == pan
        if (cacheHit) {
            canvas.drawBitmap(cache, 0f, 0f, null)
        } else {
            val w = width.coerceAtLeast(1)
            val h = height.coerceAtLeast(1)
            var fresh = cache
            if (fresh == null || fresh.width != w || fresh.height != h) {
                fresh?.recycle()
                fresh = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888)
            }
            fresh!!.eraseColor(if (em.reverseVideo) em.dynamicFg else em.dynamicBg)
            drawGrid(Canvas(fresh), buffer, pan)
            gridCache = fresh
            cacheVersion = contentVersion
            cacheWidth = w
            cacheHeight = h
            cachePan = pan
            canvas.drawBitmap(fresh, 0f, 0f, null)
        }

        if (selecting) drawSelection(canvas, buffer)

        val cursorBlinks = em.cursorBlink &&
            (em.cursorStyle == 0 || em.cursorStyle == 1 || em.cursorStyle == 3 || em.cursorStyle == 5)
        if (em.cursorVisible && hasFocus() && scrollTopPx <= 0f &&
            (!cursorBlinks || blinkOn)
        ) {
            drawCursor(canvas, em, buffer, buffer.cursorRow * cellHeight + pan)
        }
    }

    /** The history above the page and the live screen, painted into one bitmap. */
    private fun drawGrid(canvas: Canvas, buffer: TerminalBuffer, pan: Float) {
        // Images with a negative z-index sit under the text; the rest go
        // over it, the way the protocol layers them.
        drawPlacements(canvas, buffer, pan, underText = true)
        // The page is the history the normal buffer keeps, with the live screen
        // under it. At rest the screen starts at the top of the view; pulling the
        // page down slides the newest history rows in above it.
        if (pan > 0f) {
            val history = buffer.scrollback
            var i = history.size - 1
            while (i >= 0) {
                val top = (i - history.size) * cellHeight + pan
                if (top + cellHeight <= 0f) break
                if (top < height.toFloat()) drawRow(canvas, history[i], top, i)
                i--
            }
        }
        for (v in 0 until buffer.lines.size) {
            val top = v * cellHeight + pan
            if (top >= height) break
            drawRow(canvas, buffer.lines[v], top, v)
        }
        drawPlacements(canvas, buffer, pan, underText = false)
        drawSearchHighlights(canvas, buffer, pan)
    }

    private fun drawSearchHighlights(canvas: Canvas, buffer: TerminalBuffer, pan: Float) {
        if (searchMatches.isEmpty() || searchQuery.isEmpty()) return
        val history = buffer.scrollback.size
        searchMatches.forEachIndexed { index, match ->
            val top = (match.row - history) * cellHeight + pan
            if (top + cellHeight < 0f || top > height) return@forEachIndexed
            bgPaint.color = if (index == searchIndex) 0x88F6C66B.toInt() else 0x554A90D9
            canvas.drawRect(
                match.col * cellWidth,
                top,
                (match.col + searchQuery.length) * cellWidth,
                top + cellHeight,
                bgPaint,
            )
        }
    }

    /**
     * Inline images anchored to buffer rows. A placement whose row has left
     * the page (trimmed history, a reset) is pruned rather than drawn at a
     * guessed position.
     */
    private fun drawPlacements(
        canvas: Canvas,
        buffer: TerminalBuffer,
        pan: Float,
        underText: Boolean,
    ) {
        val em = emulator ?: return
        if (em.graphics.placements.isEmpty()) return
        val history = buffer.scrollback
        val liveRows = HashSet<TerminalRow>(history.size + buffer.lines.size)
        liveRows.addAll(history)
        liveRows.addAll(buffer.lines)
        em.graphics.prune(liveRows)
        val placements = em.graphics.placements
            .filter { it.alternate == em.alternateScreen && (it.z < 0) == underText }
            .sortedBy { it.z }
        for (placement in placements) {
            val historyIndex = history.indexOfFirst { it === placement.row }
            val top = if (historyIndex >= 0) {
                (historyIndex - history.size) * cellHeight + pan
            } else {
                val liveIndex = buffer.lines.indexOfFirst { it === placement.row }
                if (liveIndex < 0) continue
                liveIndex * cellHeight + pan
            }
            val destHeight = placement.rows * cellHeight
            if (top + destHeight < 0f || top > height) continue
            val bitmap = bitmapFor(em, placement.imageId) ?: continue
            val src = Rect(
                placement.srcX.coerceIn(0, bitmap.width),
                placement.srcY.coerceIn(0, bitmap.height),
                if (placement.srcWidth > 0) {
                    (placement.srcX + placement.srcWidth).coerceAtMost(bitmap.width)
                } else {
                    bitmap.width
                },
                if (placement.srcHeight > 0) {
                    (placement.srcY + placement.srcHeight).coerceAtMost(bitmap.height)
                } else {
                    bitmap.height
                },
            )
            if (src.width() <= 0 || src.height() <= 0) continue
            val left = placement.col * cellWidth + placement.xOffsetPx
            val dest = RectF(
                left,
                top + placement.yOffsetPx,
                left + placement.cols * cellWidth,
                top + placement.yOffsetPx + destHeight,
            )
            canvas.drawBitmap(bitmap, src, dest, imagePaint)
        }
    }

    private fun bitmapFor(em: TerminalEmulator, imageId: Int): Bitmap? {
        val image = em.graphics.images[imageId] ?: return null
        imageBitmaps[imageId]?.let { (version, bitmap) ->
            if (version == image.version) return bitmap
            bitmap.recycle()
        }
        val bitmap = when (image.format) {
            100 -> BitmapFactory.decodeByteArray(image.data, 0, image.data.size)
            32, 24 -> {
                val pixels = IntArray(image.pixelWidth * image.pixelHeight)
                val bytesPerPixel = if (image.format == 32) 4 else 3
                for (i in pixels.indices) {
                    val at = i * bytesPerPixel
                    if (at + bytesPerPixel > image.data.size) break
                    val r = image.data[at].toInt() and 0xFF
                    val g = image.data[at + 1].toInt() and 0xFF
                    val b = image.data[at + 2].toInt() and 0xFF
                    val a = if (bytesPerPixel == 4) image.data[at + 3].toInt() and 0xFF else 0xFF
                    pixels[i] = (a shl 24) or (r shl 16) or (g shl 8) or b
                }
                Bitmap.createBitmap(
                    pixels, image.pixelWidth, image.pixelHeight, Bitmap.Config.ARGB_8888,
                )
            }
            else -> null
        } ?: return null
        imageBitmaps[imageId] = image.version to bitmap
        return bitmap
    }

    private fun drawRow(canvas: Canvas, row: TerminalRow, top: Float, contentIndex: Int) {
        val count = row.columns
        var col = 0
        // Backgrounds first, batched into runs of one colour.
        while (col < count) {
            val bg = row.bg[col]
            var end = col + 1
            while (end < count && row.bg[end] == bg) end++
            if (bg != TerminalColors.DEFAULT_BG) {
                bgPaint.color = bg
                canvas.drawRect(col * cellWidth, top, end * cellWidth, top + cellHeight, bgPaint)
            }
            col = end
        }

        if (glyphRun.size < count) glyphRun = CharArray(count)
        val y = top + baseline
        var runStart = 0
        var runLen = 0
        var runPaint: Paint? = null
        var runColor = 0

        fun flushRun() {
            if (runLen == 0) return
            canvas.drawText(glyphRun, 0, runLen, runStart * cellWidth, y, runPaint!!)
            runLen = 0
        }

        col = 0
        while (col < count) {
            val cp = row.chars[col]
            val attr = row.flags[col].toInt()
            val blinkHidden = attr and TerminalAttr.BLINK != 0 && !blinkOn
            if (cp != 0 && cp != TerminalRow.SPACE && attr and TerminalAttr.INVISIBLE == 0 &&
                !blinkHidden
            ) {
                val cellFg = if (attr and TerminalAttr.INVERSE != 0) row.bg[col] else row.fg[col]
                val cellBg = if (attr and TerminalAttr.INVERSE != 0) row.fg[col] else row.bg[col]
                if (attr and TerminalAttr.INVERSE != 0 && cellBg != TerminalColors.DEFAULT_BG) {
                    bgPaint.color = cellBg
                    canvas.drawRect(col * cellWidth, top, (col + row.width[col]) * cellWidth, top + cellHeight, bgPaint)
                }
                val p = paintFor(attr)
                val color = applyDim(cellFg, attr)
                val x = col * cellWidth
                val combining = row.combiningAt(col)
                // Box drawing, blocks and shades are shapes, not glyphs: a panel
                // of `─` only reads as a panel when every cell's line meets its
                // neighbour's, and no font promises that. See CellArt.
                val art = if (combining == null) CellArt.of(cp, cellWidth, cellHeight) else null
                // Plain ASCII cells can be drawn a row-run at a time. Wide,
                // combining, and fallback-font glyphs stay one by one so their
                // advances cannot drift away from the cell grid.
                if (art != null) {
                    flushRun()
                    drawArt(canvas, art, x, top, color)
                } else if (combining == null && cp < 0x80 && row.width[col].toInt() == 1) {
                    // Flush before changing a shared Paint's colour: the run
                    // that is already open still owns the old colour.
                    if (runLen > 0 && (p !== runPaint || color != runColor)) flushRun()
                    if (runLen == 0) {
                        runPaint = p
                        runColor = color
                        p.color = color
                        runStart = col
                    }
                    glyphRun[runLen++] = cp.toChar()
                } else {
                    flushRun()
                    p.color = color
                    if (combining == null && cp < 0x10000) {
                        glyph[0] = cp.toChar()
                        canvas.drawText(glyph, 0, 1, x, y, p)
                    } else {
                        val text = if (combining != null) {
                            String(Character.toChars(cp)) + combining
                        } else {
                            String(Character.toChars(cp))
                        }
                        canvas.drawText(text, x, y, p)
                    }
                }
                val underlineColor = row.underlineColor[col].takeIf { it != 0 } ?: color
                if (row.underlineStyle[col].toInt() != 0) {
                    drawUnderline(
                        canvas, x, top, row.width[col], underlineColor,
                        row.underlineStyle[col].toInt(),
                    )
                } else if (row.linkAt(col) != null) {
                    // A hyperlink the program marked is underlined like one,
                    // dotted so it does not read as SGR underline.
                    drawUnderline(canvas, x, top, row.width[col], color, style = 4)
                }
                if (attr and TerminalAttr.STRIKE != 0) drawStrike(canvas, x, top, row.width[col], color)
                if (row.extraFlags[col].toInt() and TerminalAttr.OVERLINE != 0) {
                    bgPaint.color = color
                    canvas.drawRect(x, top + 1f, x + cellWidth * row.width[col], top + 2.5f, bgPaint)
                }
            } else {
                flushRun()
            }
            col += maxOf(1, row.width[col].toInt())
        }
        flushRun()
    }

    private fun drawArt(canvas: Canvas, fills: List<CellArt.Fill>, x: Float, top: Float, color: Int) {
        val ink = color ushr 24 and 0xFF
        for (fill in fills) {
            bgPaint.color = if (fill.alpha >= 1f) {
                color
            } else {
                ((ink * fill.alpha).toInt() shl 24) or (color and 0x00FFFFFF)
            }
            canvas.drawRect(
                x + fill.left,
                top + fill.top,
                x + fill.right,
                top + fill.bottom,
                bgPaint,
            )
        }
    }

    private fun paintFor(attr: Int): Paint {
        val bold = attr and TerminalAttr.BOLD != 0
        val italic = attr and TerminalAttr.ITALIC != 0
        return when {
            bold && italic -> boldItalicPaint
            bold -> boldPaint
            italic -> italicPaint
            else -> paint
        }
    }

    private fun applyDim(color: Int, attr: Int): Int {
        if (attr and TerminalAttr.DIM == 0) return color
        val a = (color ushr 24) and 0xFF
        val r = ((color ushr 16) and 0xFF) * 6 / 10
        val g = ((color ushr 8) and 0xFF) * 6 / 10
        val b = (color and 0xFF) * 6 / 10
        return (a shl 24) or (r shl 16) or (g shl 8) or b
    }

    /** SGR 4:x styles: 1 single, 2 double, 3 curly, 4 dotted, 5 dashed. */
    private fun drawUnderline(
        canvas: Canvas,
        x: Float,
        top: Float,
        cells: Byte,
        color: Int,
        style: Int = 1,
    ) {
        bgPaint.color = color
        val width = cellWidth * cells
        val y = top + cellHeight - 2f
        when (style) {
            2 -> {
                canvas.drawRect(x, y - 2.5f, x + width, y - 1f, bgPaint)
                canvas.drawRect(x, y, x + width, y + 1.5f, bgPaint)
            }
            3 -> {
                // Curly: a sine approximated by short segments, the shape
                // spell-checkers and LSP diagnostics are recognised by.
                val step = 2f
                var at = 0f
                while (at < width) {
                    val phase = ((at / step).toInt() % 2 == 0)
                    val yy = if (phase) y - 1.5f else y + 0.5f
                    canvas.drawRect(x + at, yy, x + minOf(width, at + step), yy + 1.5f, bgPaint)
                    at += step
                }
            }
            4 -> {
                var at = 0f
                while (at < width) {
                    canvas.drawRect(x + at, y, x + minOf(width, at + 2f), y + 1.5f, bgPaint)
                    at += 4f
                }
            }
            5 -> {
                var at = 0f
                while (at < width) {
                    canvas.drawRect(x + at, y, x + minOf(width, at + cellWidth * 0.6f), y + 1.5f, bgPaint)
                    at += cellWidth
                }
            }
            else -> canvas.drawRect(x, y, x + width, y + 1.5f, bgPaint)
        }
    }

    private fun drawStrike(canvas: Canvas, x: Float, top: Float, cells: Byte, color: Int) {
        bgPaint.color = color
        val y = top + cellHeight / 2f
        canvas.drawRect(x, y, x + cellWidth * cells, y + 1.5f, bgPaint)
    }

    private fun drawCursor(canvas: Canvas, em: TerminalEmulator, buffer: TerminalBuffer, top: Float) {
        val x = buffer.cursorCol * cellWidth
        val row = buffer.lines[buffer.cursorRow]
        val wide = row.width.getOrElse(buffer.cursorCol) { 1 }.toInt().coerceAtLeast(1)
        cursorPaint.color = em.dynamicCursor
        // The setting speaks 0 block / 1 underline / 2 bar; DECSCUSR speaks
        // 0-2 block, 3-4 underline, 5-6 bar. They were fed through one
        // mapping, so the setting's underline and bar both drew a block.
        val shape = if (forcedCursorStyle >= 0) {
            forcedCursorStyle
        } else {
            when (em.cursorStyle) {
                3, 4 -> 1
                5, 6 -> 2
                else -> 0
            }
        }
        when (shape) {
            1 -> { // underline
                val y = top + cellHeight - 2f
                canvas.drawRect(x, y, x + cellWidth * wide, y + 2f, cursorPaint)
            }
            2 -> { // bar
                canvas.drawRect(x, top, x + 2f, top + cellHeight, cursorPaint)
            }
            else -> { // block: draw behind, then the glyph in the background colour
                canvas.drawRect(x, top, x + cellWidth * wide, top + cellHeight, cursorPaint)
                val cp = row.chars.getOrElse(buffer.cursorCol) { 0 }
                if (cp != 0 && cp != TerminalRow.SPACE) {
                    paint.color = em.dynamicBg
                    val text = String(Character.toChars(cp)) + (row.combiningAt(buffer.cursorCol) ?: "")
                    canvas.drawText(text, x, top + baseline, paint)
                }
            }
        }
    }

    // =======================================================================
    // selection and copy
    // =======================================================================

    private fun comparePositions(r1: Int, c1: Int, r2: Int, c2: Int): Int = when {
        r1 < r2 -> -1
        r1 > r2 -> 1
        c1 < c2 -> -1
        c1 > c2 -> 1
        else -> 0
    }

    /**
     * Paint only the cells that actually contain text. A multi-row selection
     * used to fill the whole terminal width from edge to edge, which made a
     * copied line look like it included the empty right half of the screen.
     */
    private fun drawSelection(canvas: Canvas, buffer: TerminalBuffer) {
        // Selection rows are page rows (history + live screen), so a
        // selection made while scrolled back draws where it was made.
        val count = buffer.scrollback.size + buffer.lines.size
        if (count == 0) return
        val first = selStartRow.coerceIn(0, count - 1)
        val last = selEndRow.coerceIn(0, count - 1)
        for (r in first..last) {
            val row = pageRow(r) ?: continue
            if (row.columns == 0) continue
            val rawFrom = if (r == first) selStartCol else 0
            val rawTo = if (r == last) selEndCol else row.columns - 1
            val from = rawFrom.coerceIn(0, row.columns - 1)
            val to = rawTo.coerceIn(0, row.columns - 1)
            val textEnd = TerminalSelection.lastTextCol(row)
            if (textEnd < from || to < from) continue
            canvas.drawRect(
                from * cellWidth,
                pageRowTop(r),
                (minOf(to, textEnd) + 1) * cellWidth,
                pageRowTop(r) + cellHeight,
                selectionPaint,
            )
        }
        drawSelectionHandles(canvas, buffer)
    }

    /** Start and end handle centres, followed by the two selection boundaries. */
    private fun handleGeometry(buffer: TerminalBuffer): FloatArray {
        val count = buffer.scrollback.size + buffer.lines.size
        val first = selStartRow.coerceIn(0, count - 1)
        val last = selEndRow.coerceIn(0, count - 1)
        val minX = handleRadius
        val maxX = (width - handleRadius).coerceAtLeast(minX)
        val startX = (selStartCol * cellWidth - handleRadius * 0.45f).coerceIn(minX, maxX)
        val endX = ((selEndCol + 1) * cellWidth + handleRadius * 0.45f).coerceIn(minX, maxX)
        val startY = pageRowTop(first)
        val endY = pageRowTop(last) + cellHeight
        val startCentreY = if (startY - handleRadius - handleGap >= 0f) {
            startY - handleRadius - handleGap
        } else {
            startY + handleRadius + handleGap
        }
        val endCentreY = if (endY + handleRadius + handleGap <= height) {
            endY + handleRadius + handleGap
        } else {
            endY - handleRadius - handleGap
        }
        return floatArrayOf(startX, startCentreY, endX, endCentreY, startY, endY)
    }

    private fun drawSelectionHandles(canvas: Canvas, buffer: TerminalBuffer) {
        if (pageRows() == 0) return
        val g = handleGeometry(buffer)
        // A short stem joins each round grip to the exact start or end cell.
        canvas.drawLine(g[0], g[4], g[0], g[1], handleStrokePaint)
        canvas.drawLine(g[2], g[5], g[2], g[3], handleStrokePaint)
        canvas.drawCircle(g[0], g[1], handleRadius, handleFillPaint)
        canvas.drawCircle(g[0], g[1], handleRadius, handleStrokePaint)
        canvas.drawCircle(g[2], g[3], handleRadius, handleFillPaint)
        canvas.drawCircle(g[2], g[3], handleRadius, handleStrokePaint)
    }

    /** Which selection handle, if any, is under the finger. */
    private fun selectionHandleAt(x: Float, y: Float): Int {
        val em = emulator ?: return HANDLE_NONE
        if (pageRows() == 0) return HANDLE_NONE
        val g = handleGeometry(em.buffer)
        val dsx = x - g[0]
        val dsy = y - g[1]
        val dex = x - g[2]
        val dey = y - g[3]
        val startDistance = dsx * dsx + dsy * dsy
        val endDistance = dex * dex + dey * dey
        val reach = handleTouchRadius * handleTouchRadius
        // A one-cell selection puts the grips close together. Pick the nearer
        // one instead of always preferring the start handle.
        return when {
            startDistance <= reach && endDistance <= reach ->
                if (startDistance <= endDistance) HANDLE_START else HANDLE_END
            startDistance <= reach -> HANDLE_START
            endDistance <= reach -> HANDLE_END
            else -> HANDLE_NONE
        }
    }

    /**
     * Long press: select the word under the finger. A press on the blank part
     * of a line snaps to the nearest word on that line instead of selecting a
     * lone blank cell; a blank line has nothing to select.
     */
    private fun beginSelection(x: Float, y: Float) {
        val em = emulator ?: return
        val buffer = em.buffer
        if (pageRows() == 0 || cellWidth <= 0f || cellHeight <= 0f) return
        val row = pageRowAt(y)
        val line = pageRow(row) ?: return
        if (line.columns == 0) return
        var col = (x / cellWidth).toInt().coerceIn(0, line.columns - 1)
        if (!line.hasGlyph(col)) {
            col = nearestGlyphCol(line, col)
            if (col < 0) return
        }

        var from = col
        var to = col
        while (from > 0 && isWordCell(line, from - 1)) from--
        while (to < line.columns - 1 && isWordCell(line, to + 1)) to++
        selStartRow = row
        selStartCol = from
        selEndRow = row
        selEndCol = to
        selectingHandle = HANDLE_NONE
        setSelecting(true)
        selectingDrag = false
        vibrateHaptic(hapticStrength, strong = true)
        startSelectionMode()
        invalidate()
    }

    private fun nearestGlyphCol(row: TerminalRow, col: Int): Int {
        var left = col
        while (left >= 0 && !row.hasGlyph(left)) left--
        var right = col
        while (right < row.columns && !row.hasGlyph(right)) right++
        return when {
            left >= 0 && (right >= row.columns || col - left <= right - col) -> left
            right < row.columns -> right
            else -> -1
        }
    }

    private fun setSelecting(value: Boolean) {
        if (selecting == value) return
        selecting = value
        onSelectionChanged?.invoke(value)
    }

    private fun isWordCell(row: TerminalRow, col: Int): Boolean {
        val cp = row.chars[col]
        if (cp == 0 || cp == TerminalRow.SPACE) return false
        return !Character.isWhitespace(cp)
    }

    /**
     * Dragging after a long press only grows the word it started on. Moving
     * back into the word must not shrink it: the handles exist for fine
     * adjustments in both directions.
     */
    private fun extendSelection(x: Float, y: Float) {
        val em = emulator ?: return
        val buffer = em.buffer
        if (pageRows() == 0 || cellWidth <= 0f || cellHeight <= 0f) return
        val row = pageRowAt(y)
        val line = pageRow(row) ?: return
        if (line.columns == 0) return
        val col = (x / cellWidth).toInt().coerceIn(0, line.columns - 1)
        var changed = false
        if (comparePositions(row, col, selStartRow, selStartCol) < 0) {
            selStartRow = row
            selStartCol = col
            changed = true
        }
        if (comparePositions(row, col, selEndRow, selEndCol) > 0) {
            selEndRow = row
            selEndCol = col
            changed = true
        }
        if (changed) {
            invalidate()
            selectionMode?.invalidateContentRect()
        }
    }

    /** Move one end of the selection; crossing the other end swaps the grips. */
    private fun moveSelectionHandle(x: Float, y: Float) {
        val em = emulator ?: return
        val buffer = em.buffer
        if (pageRows() == 0 || cellWidth <= 0f || cellHeight <= 0f) return
        val row = pageRowAt(y)
        val line = pageRow(row) ?: return
        if (line.columns == 0) return
        val col = (x / cellWidth).toInt().coerceIn(0, line.columns - 1)
        when (selectingHandle) {
            HANDLE_START -> {
                if (comparePositions(row, col, selEndRow, selEndCol) > 0) {
                    selStartRow = selEndRow
                    selStartCol = selEndCol
                    selEndRow = row
                    selEndCol = col
                    selectingHandle = HANDLE_END
                } else {
                    selStartRow = row
                    selStartCol = col
                }
            }
            HANDLE_END -> {
                if (comparePositions(row, col, selStartRow, selStartCol) < 0) {
                    selEndRow = selStartRow
                    selEndCol = selStartCol
                    selStartRow = row
                    selStartCol = col
                    selectingHandle = HANDLE_START
                } else {
                    selEndRow = row
                    selEndCol = col
                }
            }
            else -> return
        }
        invalidate()
        selectionMode?.invalidateContentRect()
    }

    private fun selectAll() {
        val em = emulator ?: return
        val buffer = em.buffer
        val first = firstTextPosition(buffer) ?: return
        val last = lastTextPosition(buffer) ?: return
        setSelecting(true)
        selectingDrag = false
        selectingHandle = HANDLE_NONE
        selStartRow = first[0]
        selStartCol = first[1]
        selEndRow = last[0]
        selEndCol = last[1]
        invalidate()
        startSelectionMode()
        selectionMode?.invalidateContentRect()
    }

    private fun selectLine() {
        val em = emulator ?: return
        val buffer = em.buffer
        if (pageRows() == 0) return
        val row = if (selecting) selStartRow else pageRowAt(lastTouchY)
        val line = pageRow(row) ?: return
        val from = TerminalSelection.firstTextCol(line)
        val to = TerminalSelection.lastTextCol(line)
        if (from < 0 || to < 0) return
        setSelecting(true)
        selectingDrag = false
        selectingHandle = HANDLE_NONE
        selStartRow = row
        selStartCol = from
        selEndRow = row
        selEndCol = to
        invalidate()
        selectionMode?.invalidateContentRect()
    }

    private fun firstTextPosition(buffer: TerminalBuffer): IntArray? {
        for (r in 0 until pageRows()) {
            val row = pageRow(r) ?: continue
            val col = TerminalSelection.firstTextCol(row)
            if (col >= 0) return intArrayOf(r, col)
        }
        return null
    }

    private fun lastTextPosition(buffer: TerminalBuffer): IntArray? {
        for (r in pageRows() - 1 downTo 0) {
            val row = pageRow(r) ?: continue
            val col = TerminalSelection.lastTextCol(row)
            if (col >= 0) return intArrayOf(r, col)
        }
        return null
    }

    private fun clearSelection() {
        if (!selecting) return
        setSelecting(false)
        selectingHandle = HANDLE_NONE
        selectingDrag = false
        invalidate()
        selectionMode?.finish()
        selectionMode = null
    }

    private fun selectedText(): String {
        val em = emulator ?: return ""
        return TerminalSelection.text(
            em.buffer.scrollback + em.buffer.lines,
            selStartRow,
            selStartCol,
            selEndRow,
            selEndCol,
        )
    }

    /**
     * Pastes the clipboard into the program. When the program asked for
     * bracketed paste (vim, Codex, readline), the text is wrapped so it
     * lands as one paste instead of a burst of keystrokes that executes
     * line by line; the end marker inside the text is stripped so a paste
     * cannot break out of its own brackets.
     */
    fun pasteFromClipboard() {
        val cm = context.getSystemService(ClipboardManager::class.java) ?: return
        val text = cm.primaryClip?.takeIf { it.itemCount > 0 }
            ?.getItemAt(0)?.coerceToText(context)?.toString() ?: return
        pasteText(text)
    }

    fun pasteText(text: String) {
        if (text.isEmpty()) return
        val em = emulator
        if (em != null && em.bracketedPaste) {
            val safe = text.replace("\u001b[201~", "")
            sendText("\u001b[200~$safe\u001b[201~")
        } else {
            sendText(text.replace("\r\n", "\r").replace('\n', '\r'))
        }
    }

    private fun copySelection() {
        val text = selectedText()
        if (text.isNotEmpty()) {
            val cm = context.getSystemService(ClipboardManager::class.java)
            if (cm != null) {
                cm.setPrimaryClip(ClipData.newPlainText(context.getString(R.string.app_name), text))
                // Android 13 and later show the system clipboard preview by
                // themselves. A second Toast covers that preview and makes the
                // copy look like it never reached the clipboard, so keep our
                // own confirmation only on releases that have no system UI.
                if (Build.VERSION.SDK_INT <= Build.VERSION_CODES.S_V2) {
                    Toast.makeText(context, R.string.copied, Toast.LENGTH_SHORT).show()
                }
            }
        }
        clearSelection()
    }

    private fun startSelectionMode() {
        if (selectionMode != null) return
        selectionMode = startActionMode(object : ActionMode.Callback2() {
            override fun onCreateActionMode(mode: ActionMode, menu: Menu): Boolean {
                menu.add(Menu.NONE, MENU_COPY, Menu.NONE, context.getString(R.string.terminal_copy))
                menu.add(
                    Menu.NONE,
                    MENU_SELECT_ALL,
                    Menu.NONE,
                    context.getString(R.string.terminal_select_all),
                )
                menu.add(
                    Menu.NONE,
                    MENU_SELECT_LINE,
                    Menu.NONE,
                    context.getString(R.string.terminal_select_line),
                )
                menu.add(Menu.NONE, MENU_PASTE, Menu.NONE, "Paste")
                return true
            }

            override fun onPrepareActionMode(mode: ActionMode, menu: Menu): Boolean = false

            override fun onActionItemClicked(mode: ActionMode, item: MenuItem): Boolean = when (item.itemId) {
                MENU_COPY -> {
                    copySelection()
                    true
                }

                MENU_SELECT_ALL -> {
                    selectAll()
                    true
                }

                MENU_SELECT_LINE -> {
                    selectLine()
                    true
                }

                MENU_PASTE -> {
                    clearSelection()
                    pasteFromClipboard()
                    true
                }

                else -> false
            }

            override fun onDestroyActionMode(mode: ActionMode) {
                selectionMode = null
                selectingHandle = HANDLE_NONE
                selectingDrag = false
                if (!selecting) return
                setSelecting(false)
                invalidate()
            }

            override fun onGetContentRect(mode: ActionMode, view: View, outRect: Rect) {
                if (!selecting) {
                    outRect.set(0, 0, view.width, view.height)
                    return
                }
                val first = selStartRow
                val last = selEndRow
                val left = if (first == last) minOf(selStartCol, selEndCol) * cellWidth else 0f
                val right = if (first == last) {
                    (maxOf(selStartCol, selEndCol) + 1) * cellWidth
                } else {
                    view.width.toFloat()
                }
                outRect.set(
                    left.toInt(),
                    pageRowTop(first).toInt(),
                    right.toInt(),
                    (pageRowTop(last) + cellHeight).toInt(),
                )
            }
        }, ActionMode.TYPE_FLOATING)
    }

    // =======================================================================
    // touch
    // =======================================================================

    override fun onTouchEvent(event: MotionEvent): Boolean {
        val em = emulator ?: return false
        // A drag moves the page only when the page is actually ours: no explicit
        // mouse mode, no alternate screen, a scrollback of at least a screenful,
        // and no sign that a program is painting the screen. That last one is the
        // full-screen *guess*, and it is believed here: a session attached
        // mid-stream has no mode sequences left to say it is a TUI, and the one
        // thing that must not happen on a TUI is a drag that does nothing.
        val panMode = em.pansLocalHistory()
        val wheelMode = !panMode
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                removeCallbacks(longPress)
                selectingHandle = HANDLE_NONE
                pressDismissedSelection = selecting
                if (selecting) {
                    val handle = selectionHandleAt(event.x, event.y)
                    if (handle != HANDLE_NONE) {
                        selectingHandle = handle
                        selectingDrag = false
                        return true
                    }
                    clearSelection()
                }
                // A tap is a tap and nothing more: it must not take focus, or
                // the command field loses the IME and the keyboard falls shut
                // under the finger that only meant to click or look.
                scroller.forceFinished(true)
                wheelFlinging = false
                lastTouchY = event.y
                downY = event.y
                downX = event.x
                downTime = event.eventTime
                dragging = false
                endDragAxis()
                wheelAccum = 0f
                lastWheelAt = 0L
                velocityTracker.clear()
                velocityTracker.addMovement(event)
                // A press that holds still becomes a selection instead of a
                // mouse click; releasing or moving cancels the timer.
                postDelayed(longPress, android.view.ViewConfiguration.getLongPressTimeout().toLong())
                return true
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                // A second finger is always a scroll.
                removeCallbacks(longPress)
                dragAxisLocked = true
                if (!verticalDrag) {
                    verticalDrag = true
                    onVerticalDrag?.invoke(true)
                }
                lastTouchY = event.y
                return true
            }
            MotionEvent.ACTION_MOVE -> {
                if (selecting) {
                    if (selectingHandle != HANDLE_NONE) {
                        moveSelectionHandle(event.x, event.y)
                        return true
                    }
                    if (!selectingDrag &&
                        (kotlin.math.abs(event.y - downY) > touchSlop ||
                            kotlin.math.abs(event.x - downX) > touchSlop)
                    ) {
                        selectingDrag = true
                    }
                    if (selectingDrag) extendSelection(event.x, event.y)
                    return true
                }
                velocityTracker.addMovement(event)
                val dx = event.x - downX
                val totalDy = event.y - downY
                val dy = lastTouchY - event.y
                // Decide the axis once. Until the finger lifts, a vertical
                // scroll stays a scroll even if it drifts sideways later; that
                // drift used to hand the gesture to the drawer mid-scroll.
                // The page only claims a drag that is clearly vertical — the
                // drawer is a horizontal gesture and answers the rest.
                if (!dragAxisLocked) {
                    when (dragAxis(dx, totalDy, touchSlop.toFloat())) {
                        DragAxis.Vertical -> {
                            dragAxisLocked = true
                            verticalDrag = true
                            onVerticalDrag?.invoke(true)
                        }
                        DragAxis.Horizontal -> {
                            dragAxisLocked = true
                            verticalDrag = false
                        }
                        null -> Unit
                    }
                }
                if (!dragging && dragAxisLocked) {
                    dragging = true
                    removeCallbacks(longPress)
                }
                lastTouchY = event.y
                // A locked vertical drag belongs to the terminal: an ancestor
                // that also watches drags (the drawer) must not take over.
                if (verticalDrag) parent?.requestDisallowInterceptTouchEvent(true)
                if (em.mouseTracking >= 3 && dragAxisLocked) {
                    val col = (event.x / cellWidth).toInt().coerceIn(0, em.columns - 1)
                    val row = (event.y / cellHeight).toInt().coerceIn(0, em.rows - 1)
                    if (!mouseDragActive) {
                        mouseDragActive = true
                        mouseDragCol = (downX / cellWidth).toInt().coerceIn(0, em.columns - 1)
                        mouseDragRow = (downY / cellHeight).toInt().coerceIn(0, em.rows - 1)
                        em.mouseReport(0, mouseDragCol, mouseDragRow, release = false, mods = latchMods())
                            ?.let { inputSink?.invoke(it) }
                    }
                    if (col != mouseDragCol || row != mouseDragRow) {
                        mouseDragCol = col
                        mouseDragRow = row
                        // Button 32 is "left button held, moving".
                        em.mouseReport(32, col, row, release = false, mods = latchMods())
                            ?.let { inputSink?.invoke(it) }
                    }
                    return true
                }
                if (wheelMode && verticalDrag) {
                    wheelAccum += dy
                    dispatchWheel(em, event)
                } else if (verticalDrag) {
                    // Nobody else is holding the screen, so the page follows the
                    // finger: down pulls the history into view, up puts it back
                    // and walks towards the prompt.
                    scroller.forceFinished(true)
                    scrollTopPx -= dy
                    clampScroll()
                    invalidate()
                }
                // A horizontal drag belongs to the drawer.
                return true
            }
            MotionEvent.ACTION_UP -> {
                removeCallbacks(longPress)
                velocityTracker.addMovement(event)
                // Whatever the last frame held back goes out with the finger: the
                // gate is there to stop a queue, not to eat a drag.
                if (verticalDrag && !wheelMode) releaseFling()
                if (verticalDrag && wheelMode) {
                    lastWheelAt = 0L
                    dispatchWheel(em, event)
                    releaseWheelFling()
                }
                endDragAxis()
                if (selecting) {
                    // The finger has left the screen; the selection stays put
                    // until Copy, Select all, a handle drag, or a tap elsewhere.
                    if (selectingHandle != HANDLE_NONE) {
                        selectingHandle = HANDLE_NONE
                        return true
                    }
                    if (selectingDrag) extendSelection(event.x, event.y)
                    selectingDrag = false
                    return true
                }
                if (mouseDragActive) {
                    mouseDragActive = false
                    val col = (event.x / cellWidth).toInt().coerceIn(0, em.columns - 1)
                    val row = (event.y / cellHeight).toInt().coerceIn(0, em.rows - 1)
                    em.mouseReport(0, col, row, release = true, mods = latchMods())
                        ?.let { inputSink?.invoke(it) }
                    return true
                }
                val quick = event.eventTime - downTime < 200
                if (!dragging && quick && !em.mouseReporting()) {
                    urlAt(event.x, event.y)?.let { url ->
                        runCatching {
                            context.startActivity(
                                android.content.Intent(
                                    android.content.Intent.ACTION_VIEW,
                                    android.net.Uri.parse(url),
                                ).addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK),
                            )
                        }
                        return true
                    }
                }
                // A tap is a click. A drag has already gone out as wheel
                // notches, so it must not also fire a click. On the alternate
                // screen with no mouse mode the program deliberately did not ask
                // for clicks; only the mid-stream case is a guess.
                val guessedMouse = em.fullScreenDetected && !em.alternateScreen
                if (!dragging && quick && (em.mouseReporting() || guessedMouse)) {
                    sendMouse(em, event, button = 0, release = false)
                    sendMouse(em, event, button = 0, release = true)
                }
                // A tap is a tap and nothing more. It used to raise the IME,
                // which put the keyboard over the grid every time a reader
                // touched the page to click, scroll back, or simply look. The
                // command field is where the keyboard belongs, and the chrome
                // keeps its own keyboard up around it.
                if (quick && !dragging && !pressDismissedSelection) {
                    onUserInteraction?.invoke()
                }
                return true
            }
            MotionEvent.ACTION_CANCEL -> {
                removeCallbacks(longPress)
                if (mouseDragActive) {
                    mouseDragActive = false
                    em.mouseReport(0, mouseDragCol, mouseDragRow, release = true, mods = latchMods())
                        ?.let { inputSink?.invoke(it) }
                }
                if (selecting) {
                    selectingHandle = HANDLE_NONE
                    selectingDrag = false
                    return true
                }
                dragging = false
                endDragAxis()
                return true
            }
        }
        return super.onTouchEvent(event)
    }

    /** Releases the gesture's axis lock and re-arms the drawer for the next one. */
    private fun endDragAxis() {
        if (verticalDrag) onVerticalDrag?.invoke(false)
        dragAxisLocked = false
        verticalDrag = false
    }

    /** Carries a flick of the page into a decelerating scroll. */
    private fun releaseFling() {
        val max = maxScrollPx()
        if (max <= 0f) return
        velocityTracker.computeCurrentVelocity(1000)
        val vy = velocityTracker.yVelocity
        if (kotlin.math.abs(vy) < minFlingVelocity) return
        // The page runs with the finger: a flick downwards is positive y and
        // keeps pulling history in, exactly as the drag it continues did.
        scroller.fling(0, scrollTopPx.toInt(), 0, vy.toInt(), 0, 0, 0, max.toInt())
        postInvalidateOnAnimation()
    }

    /** Hands accumulated vertical motion to the program as wheel notches. */
    private fun dispatchWheel(em: TerminalEmulator, event: MotionEvent) {
        dispatchWheelAt(em, wheelCol(event.x), wheelRow(event.y), event.eventTime)
    }

    /**
     * A notch per couple of rows the finger covers, sent as one message.
     *
     * The notch is the unit a program understands: it moves the page by a line or
     * two, so the page follows the thumb instead of jumping a screenful when it
     * lifts. A single frame can produce several notches and they leave together on
     * purpose — each one used to be its own WebSocket message and its own write
     * into the pty, so the program woke once per notch and repainted once per
     * notch. Batched, it reads the whole move and paints once.
     */
    private fun dispatchWheelAt(em: TerminalEmulator, col: Int, row: Int, at: Long) {
        // Dragging up (dy > 0) means "show me later content", which is wheel
        // down; dragging down is wheel up. Truncation towards zero keeps the
        // fraction that is not a notch yet.
        val step = wheelStep(em)
        val notches = (wheelAccum / step).toInt()
        if (notches == 0) return
        // Let the notches pile up until the previous message has had time to land
        // and paint; sending each frame's worth only builds a queue the page then
        // has to work through after the finger is gone. The clock is the event's,
        // which is the same uptime the fling passes in.
        if (at - lastWheelAt < WHEEL_MIN_INTERVAL_MS) return
        lastWheelAt = at
        wheelAccum = 0f
        // A fling can cover a screen in one frame; past a wheel's worth the
        // program only repaints what the last notch left it at.
        val capped = notches.coerceIn(-MAX_NOTCHES_PER_FRAME, MAX_NOTCHES_PER_FRAME)
        val button = if (capped > 0) 65 else 64
        val repeated = kotlin.math.abs(capped)
        val bytes = wheelBytes(em, button, col, row) ?: return
        val many = ByteArray(bytes.size * repeated)
        for (i in 0 until repeated) {
            bytes.copyInto(many, i * bytes.size)
        }
        inputSink?.invoke(many)
    }

    /**
     * How far a finger travels for one notch.
     *
     * A mouse report moves one line, so a line of drag buys a line there. A TUI
     * that never asked for the mouse repaints its whole screen for every notch it
     * reads, so it is asked one notch per couple of rows: finer floods the tunnel,
     * coarser and the page stops following the finger.
     */
    private fun wheelStep(em: TerminalEmulator): Float =
        if (em.mouseReporting()) cellHeight.coerceAtLeast(1f)
        else (cellHeight * TUI_ROWS_PER_NOTCH).coerceAtLeast(1f)

    private fun wheelCol(x: Float = downX): Int {
        val em = emulator ?: return 0
        return (x / cellWidth).toInt().coerceIn(0, em.columns - 1)
    }

    private fun wheelRow(y: Float = lastTouchY): Int {
        val em = emulator ?: return 0
        // The row in the report decides which surface the program routes the
        // wheel to, and a full-screen program parks its input box where a thumb
        // naturally drags: pi's editor eats the wheel on the bottom rows and
        // the page never moves, while the same drag over the transcript works.
        // Scrolling cares about the direction, not the point, so the report
        // names the middle row of the screen.
        return (em.rows / 2).coerceIn(0, em.rows - 1)
    }

    /**
     * What one wheel notch looks like to this program, or nothing at all.
     *
     * Nothing is the honest answer for a plain prompt with no history above it:
     * a drag used to be sent as a wheel report for a multiplexer to page, which
     * made the pane's history a mode a keystroke could get stuck in.
     */
    private fun wheelBytes(em: TerminalEmulator, button: Int, col: Int, row: Int): ByteArray? {
        if (em.mouseReporting()) {
            return em.mouseReport(button, col, row, release = false, mods = latchMods())
        }
        // A TUI that owns the screen wants the wheel even when it never asked for
        // mouse tracking: pi and opencode both answer an SGR wheel report without
        // enabling a mouse mode, and it moves them a line or two instead of a
        // screenful. It is SGR on purpose — that is the encoding they parse
        // without being told which one to expect. Only a prompt that never paints
        // (and so has nothing to scroll) keeps its bytes to itself.
        if (em.alternateScreen || em.fullScreenDetected || !em.cursorVisible) {
            return em.sgrReport(button, col, row, release = false)
        }
        return null
    }

    private fun sendMouse(em: TerminalEmulator, event: MotionEvent, button: Int, release: Boolean) {
        val col = (event.x / cellWidth).toInt().coerceIn(0, em.columns - 1)
        val row = (event.y / cellHeight).toInt().coerceIn(0, em.rows - 1)
        val report = em.mouseReport(button, col, row, release, mods = latchMods())
            ?: if (em.fullScreenDetected) em.sgrReport(button, col, row, release) else null
        report?.let { inputSink?.invoke(it) }
    }

    /**
     * Keeps sending wheel notches after the finger leaves, at the pace it left.
     *
     * Without this a drag was the only way to move a full-screen program: the
     * notches stopped the instant the finger lifted, so a flick that would have
     * paged a screenful in a local page moved it a few lines instead. The
     * scroller is the same physics the page uses, so the notches decelerate the
     * way the finger would have.
     */
    private fun releaseWheelFling() {
        velocityTracker.computeCurrentVelocity(1000)
        val vy = velocityTracker.yVelocity
        // A flick keeps turning the wheel after the finger is gone, through the
        // same scroller the page uses, so a throw coasts the way a real wheel does.
        if (kotlin.math.abs(vy) < minFlingVelocity) return
        // The accumulator runs opposite to the scroller's axis: a flick downwards
        // is negative y and pulls earlier content into view, exactly as the drag
        // that started it did.
        scroller.fling(0, 0, 0, vy.toInt(), 0, 0, Int.MIN_VALUE / 2, Int.MAX_VALUE / 2)
        wheelFlinging = true
        wheelFlingLast = 0
        postInvalidateOnAnimation()
    }

    override fun computeScroll() {
        if (wheelFlinging) {
            val em = emulator
            if (em == null || !scroller.computeScrollOffset()) {
                wheelFlinging = false
                return
            }
            wheelAccum -= (scroller.currY - wheelFlingLast).toFloat()
            wheelFlingLast = scroller.currY
            dispatchWheelAt(em, wheelCol(), wheelRow(), android.os.SystemClock.uptimeMillis())
            postInvalidateOnAnimation()
            return
        }
        if (scroller.computeScrollOffset()) {
            scrollTopPx = scroller.currY.toFloat()
            clampScroll()
            postInvalidateOnAnimation()
        }
    }

    // =======================================================================
    // keyboard
    // =======================================================================

    override fun onCheckIsTextEditor(): Boolean = true

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        // Keep the terminal an ordinary text editor. The visible-password
        // variation made some OEM keyboards/screenshot services (vivo/iQOO
        // among them) refuse a screenshot while the keyboard was up, and
        // private/incognito keyboard modes disable Gboard's clipboard history.
        // Normal suggestions are fine here: the terminal still sends each
        // committed character through its input connection.
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT
        outAttrs.imeOptions = EditorInfo.IME_ACTION_NONE or
            EditorInfo.IME_FLAG_NO_FULLSCREEN
        return TerminalInputConnection(this, false)
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        if (handleKey(event)) return true
        return super.onKeyDown(keyCode, event)
    }

    private fun sendText(text: String) {
        if (text.isEmpty()) return
        // Text lands at the prompt, so the page goes back to look at it rather
        // than typing blind into history.
        if (scrollTopPx > 0f) scrollToBottom()
        inputSink?.invoke(text.toByteArray(Charsets.UTF_8))
    }

    /** Maps a key press to the bytes a terminal expects. */
    fun handleKey(event: KeyEvent): Boolean {
        val em = emulator
        // The line is about to be edited by something the IME did not tell us
        // about, so the composition it described is no longer ours to correct.
        composing = ""
        val mods = KeyMods(
            ctrl = event.isCtrlPressed || latchedCtrl,
            alt = event.isAltPressed || latchedAlt,
            shift = event.isShiftPressed || latchedShift,
        )
        val kittyFlags = em?.kittyKeyboardFlags ?: 0
        fun kittyOr(codePoint: Int, legacy: () -> String): String =
            TerminalKeys.kitty(codePoint, mods, kittyFlags) ?: legacy()
        var handled = true
        when (event.keyCode) {
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER ->
                sendText(kittyOr('\r'.code) { TerminalKeys.enter(mods) })
            KeyEvent.KEYCODE_DEL ->
                sendText(kittyOr(0x7F) { TerminalKeys.backspace(mods) })
            KeyEvent.KEYCODE_FORWARD_DEL -> sendText(TerminalKeys.tilde(3, mods))
            KeyEvent.KEYCODE_TAB ->
                sendText(kittyOr('\t'.code) { TerminalKeys.tab(mods) })
            KeyEvent.KEYCODE_ESCAPE ->
                sendText(kittyOr(0x1B) { TerminalKeys.escape(mods) })
            in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 ->
                sendText(TerminalKeys.functionKey(event.keyCode - KeyEvent.KEYCODE_F1 + 1, mods))
            KeyEvent.KEYCODE_DPAD_UP -> sendBytes(em?.cursorKey('A', mods) ?: TerminalKeys.cursor('A', mods, false).toByteArray(Charsets.US_ASCII))
            KeyEvent.KEYCODE_DPAD_DOWN -> sendBytes(em?.cursorKey('B', mods) ?: TerminalKeys.cursor('B', mods, false).toByteArray(Charsets.US_ASCII))
            KeyEvent.KEYCODE_DPAD_RIGHT -> sendBytes(em?.cursorKey('C', mods) ?: TerminalKeys.cursor('C', mods, false).toByteArray(Charsets.US_ASCII))
            KeyEvent.KEYCODE_DPAD_LEFT -> sendBytes(em?.cursorKey('D', mods) ?: TerminalKeys.cursor('D', mods, false).toByteArray(Charsets.US_ASCII))
            KeyEvent.KEYCODE_MOVE_HOME ->
                sendText(TerminalKeys.home(mods, em?.applicationCursorKeys ?: false))
            KeyEvent.KEYCODE_MOVE_END ->
                sendText(TerminalKeys.end(mods, em?.applicationCursorKeys ?: false))
            KeyEvent.KEYCODE_PAGE_UP -> sendText(TerminalKeys.tilde(5, mods))
            KeyEvent.KEYCODE_PAGE_DOWN -> sendText(TerminalKeys.tilde(6, mods))
            KeyEvent.KEYCODE_INSERT -> sendText(TerminalKeys.tilde(2, mods))
            else -> handled = false
        }
        if (handled) {
            consumeLatch()
            return true
        }

        // Some keyboards report no character at all for a Ctrl chord. The code
        // still names the letter, so the chord is built from that instead of
        // being dropped on the floor.
        val cp = if (event.unicodeChar != 0) {
            event.unicodeChar
        } else {
            (if (event.keyCode in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z) {
                'a'.code + (event.keyCode - KeyEvent.KEYCODE_A)
            } else {
                return false
            })
        }
        val kitty = TerminalKeys.kitty(cp, mods, kittyFlags)
        if (kitty != null) {
            sendText(kitty)
        } else {
            sendText(TerminalKeys.typed(String(Character.toChars(cp)), mods))
        }
        consumeLatch()
        return true
    }

    private fun consumeLatch() {
        if (latchedCtrl || latchedAlt || latchedShift) {
            latchedCtrl = false
            latchedAlt = false
            latchedShift = false
            onModsConsumed?.invoke()
        }
    }

    private fun sendBytes(bytes: ByteArray) {
        // A key is not part of the composition, whatever the IME thought it was
        // building: an arrow, a chord, a Tab takes the line over, and the bytes
        // the composition left there stay exactly as they were typed.
        composing = ""
        inputSink?.invoke(bytes)
    }

    fun sendRaw(text: String) = sendText(text)

    fun showSoftKeyboard() {
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager ?: return
        if (!isFocused) requestFocus()
        imm.showSoftInput(this, InputMethodManager.SHOW_IMPLICIT)
    }

    /**
     * Keep the grid's keyboard up after a tap on the chrome (Ctrl, Alt, a key
     * chip), but only when the grid owns the IME and it was already up. A key
     * chip is a terminal key, not a text field: tapping Esc or an arrow must not
     * pull the IME over the grid. The command field has a keyboard of its own
     * that it keeps while it is the focused view.
     */
    fun keepSoftKeyboardIfShown() {
        // Only the grid's own keyboard is ours to keep. When the command field
        // owns it, taking focus back to the grid is exactly what makes the
        // system hide the field's IME and the restore below show it again: the
        // keyboard shut and reopened on every extra key pressed into the field.
        if (!isFocused) return
        val insets = ViewCompat.getRootWindowInsets(this) ?: return
        if (!insets.isVisible(WindowInsetsCompat.Type.ime())) return
        keepSoftKeyboard()
    }

    /**
     * Keep the keyboard up after a tap on the chrome (Ctrl, Alt, a key chip).
     * Taking focus back from the Compose text field is what the system uses as
     * its cue to hide the IME, so ask again once that focus change settles.
     */
    fun keepSoftKeyboard() {
        if (!isFocused) requestFocus()
        removeCallbacks(restoreKeyboard)
        post(restoreKeyboard)
        postDelayed(restoreKeyboard, KEYBOARD_RESTORE_MS)
    }

    fun hideSoftKeyboard() {
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager ?: return
        imm.hideSoftInputFromWindow(windowToken, 0)
    }

    override fun onDetachedFromWindow() {
        super.onDetachedFromWindow()
        removeCallbacks(blinkTick)
        removeCallbacks(pendingResize)
        removeCallbacks(longPress)
        removeCallbacks(restoreKeyboard)
        setSelecting(false)
        selectionMode = null
        velocityTracker.recycle()
    }

    /** A plain bridge: IME edits and hardware keys both become terminal bytes. */
    private class TerminalInputConnection(
        private val view: TerminalView,
        fullEditor: Boolean,
    ) : BaseInputConnection(view, fullEditor) {

        override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
            val s = text?.toString().orEmpty()
            // Enter arrives as a newline from most keyboards; a terminal wants CR.
            view.commitComposed(if (s == "\n") "\r" else s)
            return true
        }

        /**
         * The composition as it is being built. A keyboard that assembles a
         * syllable one mark at a time says it here rather than in [commitText],
         * and a terminal that ignored the call would show a reader nothing of
         * what they were typing until they pressed space.
         */
        override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
            view.updateComposing(text?.toString().orEmpty())
            return true
        }

        override fun finishComposingText(): Boolean {
            view.endComposing()
            return true
        }

        override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
            // Through the same door as the hardware DEL key, so a latched Ctrl
            // makes the IME's Backspace the word-erase chord too.
            view.endComposing()
            view.deleteBackward(beforeLength)
            if (afterLength > 0) view.sendRaw(TerminalKeys.tilde(3, KeyMods.NONE))
            return true
        }

        override fun sendKeyEvent(event: KeyEvent): Boolean {
            if (event.action == KeyEvent.ACTION_DOWN) return view.handleKey(event)
            return true
        }
    }
}

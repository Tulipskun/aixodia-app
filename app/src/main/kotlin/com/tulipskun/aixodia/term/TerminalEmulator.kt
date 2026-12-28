package com.tulipskun.aixodia.term

/**
 * The terminal modes a program can set, kept so they can be put back when the
 * terminal reattaches to a session that is already running.
 *
 * The engine only replays the tail of a session's output. A full-screen program
 * (opencode, vim) turned on its mouse, alternate screen and cursor keys when it
 * started — long before the tail — so without this the fresh emulator would
 * think it is at a plain prompt and scroll its own history instead of the
 * program's.
 */
data class TerminalModes(
    val mouseTracking: Int = 0,
    val mouseSgr: Boolean = false,
    val mouseUtf8: Boolean = false,
    val alternate: Boolean = false,
    val applicationCursorKeys: Boolean = false,
    val bracketedPaste: Boolean = false,
    val cursorVisible: Boolean = true,
    val fullScreen: Boolean = false,
    val focusTracking: Boolean = false,
    val kittyKeyboardFlags: Int = 0,
)

/**
 * A VT/ANSI terminal emulator, written here so the app owns it outright: the
 * bytes from the shell go in, a grid of cells comes out, and a small view draws
 * it. There is no dependancy to match a version against and no web engine in
 * the way of the keyboard or the finger.
 *
 * The interface is deliberately small: [write] feeds output, [resize] changes
 * the grid, and the rest is read by the renderer (the active [buffer], the
 * cursor, and the modes that decide how a key or a click is encoded).
 */
class TerminalEmulator(
    cols: Int,
    rows: Int,
    private val output: TerminalOutput,
    scrollbackLimit: Int = 5000,
) {
    var columns = cols
        private set
    var rows = rows
        private set

    private val normal = TerminalBuffer(cols, rows, scrollbackLimit).apply {
        keepScrollback = true
        setDefaults(TerminalColors.DEFAULT_FG, TerminalColors.DEFAULT_BG)
    }
    private val alternate = TerminalBuffer(cols, rows, 0).apply {
        keepScrollback = false
        setDefaults(TerminalColors.DEFAULT_FG, TerminalColors.DEFAULT_BG)
    }

    /** The buffer the renderer should draw. */
    var buffer: TerminalBuffer = normal
        private set

    /** True while a full-screen program has the alternate screen up. */
    val alternateScreen: Boolean get() = activeAlternate

    /**
     * True once the output has painted cells anywhere but the top-left, which
     * is what a full-screen program does and a shell prompt does not. It is
     * used when the session was attached mid-stream and the mode sequences that
     * would have told us "this is a TUI, the mouse is on" are no longer in the
     * replay.
     */
    var fullScreenDetected = false
        private set

    // ---- current pen -------------------------------------------------------
    private var fg = TerminalColors.DEFAULT_FG
    private var bg = TerminalColors.DEFAULT_BG
    private var attr = 0
    private var underlineStyle = 0
    private var underlineColor = 0
    private var overline = false

    /** The OSC 8 link the next printed cells belong to, if any. */
    private var currentLink: String? = null

    // Dynamic colours (OSC 10/11/12): what "default" currently means. A
    // program that asks gets these back; a program that sets them recolours
    // the page it is painting on.
    var dynamicFg = TerminalColors.DEFAULT_FG
        private set
    var dynamicBg = TerminalColors.DEFAULT_BG
        private set
    var dynamicCursor = TerminalColors.DEFAULT_CURSOR
        private set

    /** OSC 4 palette overrides, by index; absent means the built-in palette. */
    private val paletteOverrides = HashMap<Int, Int>()

    fun paletteColor(index: Int): Int =
        paletteOverrides[index] ?: TerminalColors.indexed(index)

    // ---- modes -------------------------------------------------------------
    var autoWrap = true
        private set
    var originMode = false
        private set
    var insertMode = false
        private set
    var cursorVisible = true
        private set
    var applicationCursorKeys = false
        private set
    var applicationKeypad = false
        private set
    var bracketedPaste = false
        private set
    var cursorStyle = 0
        private set

    /** DECSET 5: the whole screen in reverse video. */
    var reverseVideo = false
        private set

    /** DECSET 12: the cursor blinks. */
    var cursorBlink = true
        private set

    /** Mode 20 (LNM): a line feed also returns the carriage. */
    var lineFeedNewLine = false
        private set

    /** 0 none, 1 X10, 2 VT200, 3 DRAG, 4 ANY. */
    var mouseTracking = 0
        private set
    var mouseSgr = false
        private set
    var mouseUtf8 = false
        private set

    /** DECSET 1004: the program wants focus in/out reports (CSI I / CSI O). */
    var focusTracking = false
        private set

    /** DECSET 2026: a frame is being painted; redraws wait for its end. */
    var synchronizedOutput = false
        private set

    /** DECSET 2048: report resizes in-band (CSI 48;rows;cols;ypx;xpx t). */
    var inBandResize = false
        private set

    /** DECSET 1007: wheel over the alternate screen becomes cursor keys. */
    var alternateScroll = false
        private set

    /** xterm modifyOtherKeys level (CSI >4;level m); 0 is off. */
    var modifyOtherKeys = 0
        private set

    // Kitty keyboard protocol: a stack of flag sets, pushed/popped by the
    // program (CSI >flags u / CSI < u). The top is what key encoding obeys.
    private val kittyKeyboardStack = ArrayDeque<Int>()
    val kittyKeyboardFlags: Int get() = kittyKeyboardStack.lastOrNull() ?: 0

    /** Cell size in pixels, told by the view; graphics and XTWINOPS need it. */
    var cellWidthPx = 10
        private set
    var cellHeightPx = 20
        private set

    fun setCellPixels(widthPx: Int, heightPx: Int) {
        if (widthPx > 0) cellWidthPx = widthPx
        if (heightPx > 0) cellHeightPx = heightPx
    }

    /** Inline images (Kitty graphics), anchored to buffer rows. */
    val graphics = KittyGraphics()

    /** OSC 7 working directory, as last reported by the shell. */
    var cwd: String = ""
        private set

    /** OSC 133 shell-integration marks: prompt rows and the last exit code. */
    private val promptMarkRows = ArrayList<TerminalRow>()
    var lastCommandExit: Int? = null
        private set

    private var titleStack = ArrayDeque<String>()

    /** Window title, set by OSC 0/2. */
    var title: String = ""
        private set

    // Save/restore cursor (DECSC/DECRC), one slot for the active screen.
    private var savedCol = 0
    private var savedRow = 0
    private var savedFg = TerminalColors.DEFAULT_FG
    private var savedBg = TerminalColors.DEFAULT_BG
    private var savedAttr = 0
    private var savedOrigin = false
    private var savedAutoWrap = true
    private var savedCharset = 0
    private var savedGl = 0
    private var savedUnderlineStyle = 0
    private var savedUnderlineColor = 0
    private var savedOverline = false

    // Character sets: G0..G3 designated by ESC ( ) * +, GL invoked by SI/SO.
    // 0 is ASCII, 1 is the DEC special graphics set vim/htop draw boxes with.
    private val charsets = IntArray(4)
    private var gl = 0
    private var singleShift = -1

    // Pending wrap: the cursor sits past the last column until the next glyph.
    private var wrapPending = false
    private var lastPrinted = 0

    private var tabStops = BooleanArray(cols) { it % 8 == 0 }
    private var activeAlternate = false
    private var absoluteCsiCount = 0

    // ---- parser state ------------------------------------------------------
    private var state = ST_GROUND
    private val params = IntArray(32)
    private var paramCount = 0
    private var paramFilled = 0
    private var privateMarker = 0
    private var intermediate = 0

    /** True for a parameter introduced by ':' — an SGR sub-parameter. */
    private val paramIsSub = BooleanArray(32)

    // OSC/APC/DCS bodies accumulate as bytes and decode once at the end, so
    // UTF-8 titles and links survive; the old char-at-a-time builder mangled
    // every non-ASCII byte. Caps keep a runaway program from pinning memory:
    // a clipboard yank or a graphics chunk is large but not unbounded.
    private val stringBytes = java.io.ByteArrayOutputStream()
    private var stringKind = 0
    private var escIntermediate = 0
    private val utf8 = IntArray(4)
    private var utf8Len = 0
    private var utf8Need = 0

    fun write(bytes: ByteArray, length: Int = bytes.size) {
        var i = 0
        while (i < length) {
            feed(bytes[i].toInt() and 0xFF)
            i++
        }
        // Inside a synchronized-output frame the program is mid-paint; the
        // redraw waits for the frame's end (mode 2026 off) so a half-drawn
        // TUI never reaches the glass.
        if (!synchronizedOutput) output.onScreenChanged()
    }

    // =======================================================================
    // screen helpers
    // =======================================================================

    private fun row(): TerminalRow = buffer.lines[buffer.cursorRow]

    private fun index() {
        if (buffer.cursorRow == buffer.scrollBottom) {
            buffer.scrollUp(buffer.scrollTop, buffer.scrollBottom, 1, fg, bg)
        } else if (buffer.cursorRow < rows - 1) {
            buffer.cursorRow++
        }
        wrapPending = false
    }

    private fun reverseIndex() {
        if (buffer.cursorRow == buffer.scrollTop) {
            buffer.scrollDown(buffer.scrollTop, buffer.scrollBottom, 1, fg, bg)
        } else if (buffer.cursorRow > 0) {
            buffer.cursorRow--
        }
        wrapPending = false
    }

    private fun carriageReturn() {
        buffer.cursorCol = 0
        wrapPending = false
    }

    private fun lineFeed() {
        if (lineFeedNewLine) carriageReturn()
        // A full-screen program positions the cursor repeatedly within one frame;
        // a shell prompt parks it once per command, with a newline in between.
        // Without clearing the count on a newline, three ordinary prompts added
        // up to "full screen" and a later drag sent SGR wheel reports into bash.
        absoluteCsiCount = 0
        index()
    }

    private fun backspace() {
        if (buffer.cursorCol > 0) buffer.cursorCol--
        wrapPending = false
    }

    private fun tab() {
        var c = buffer.cursorCol + 1
        while (c < columns && !tabStops[c]) c++
        buffer.cursorCol = if (c >= columns) columns - 1 else c
        wrapPending = false
    }

    private fun setCursor(col: Int, row: Int) {
        buffer.cursorCol = col.coerceIn(0, columns - 1)
        buffer.cursorRow = row.coerceIn(0, rows - 1)
        wrapPending = false
    }

    /**
     * The row the cursor is leaving soft-wrapped into the next one. Copy joins
     * the two halves back into one line; without the mark every screen row is
     * read as its own line and a long `ls` comes apart in the clipboard.
     */
    private fun markWrapped() {
        buffer.lines.getOrNull(buffer.cursorRow)?.wrapped = true
    }

    private fun printCodePoint(rawCp: Int) {
        var cp = rawCp
        val charset = if (singleShift >= 0) charsets[singleShift] else charsets[gl]
        singleShift = -1
        if (charset == 1 && cp in 0x5F..0x7E) cp = DEC_SPECIAL[cp - 0x5F]
        val w = WcWidth.width(cp)
        if (w == 0) {
            // A combining mark joins the cell the cursor last left. Thai is
            // built this way, so dropping it would break the text outright.
            if (buffer.cursorCol > 0 || wrapPending) {
                val col = if (wrapPending) columns - 1 else buffer.cursorCol - 1
                if (col in 0 until columns) row().appendCombining(col, cp)
            }
            return
        }
        if (wrapPending) {
            markWrapped()
            carriageReturn()
            index()
            wrapPending = false
        }
        if (insertMode) buffer.insertChars(buffer.cursorRow, buffer.cursorCol, w, fg, bg)
        val line = row()
        // A wide glyph will not fit in the last column: wrap it rather than
        // split it, the way a terminal does.
        if (w == 2 && buffer.cursorCol == columns - 1) {
            if (autoWrap) {
                markWrapped()
                carriageReturn()
                index()
            } else {
                return
            }
        }
        val target = row()
        // A real glyph landing on the page means the shell has painted at the
        // clamped cursor after a resize — the rows remembered as "above the
        // top" are stale and must not be hauled back on the next grow.
        buffer.noteWritten()
        target.setChar(
            buffer.cursorCol, cp, w, fg, bg, attr,
            underline = underlineStyle,
            underlineCol = underlineColor,
            extra = if (overline) TerminalAttr.OVERLINE else 0,
            link = currentLink,
        )
        lastPrinted = cp
        buffer.cursorCol += w
        if (buffer.cursorCol >= columns) {
            buffer.cursorCol = columns - 1
            if (autoWrap) wrapPending = true
        }
    }

    // =======================================================================
    // parser
    // =======================================================================

    private fun feed(byte: Int) {
        when (state) {
            ST_GROUND -> ground(byte, utf8 = true)
            ST_ESC -> escape(byte)
            ST_ESC_INTERMEDIATE -> escape(byte)
            ST_CSI_ENTRY, ST_CSI_PARAM, ST_CSI_INTERMEDIATE -> csi(byte)
            ST_CSI_IGNORE -> if (byte in 0x40..0x7E) state = ST_GROUND
            ST_OSC -> osc(byte)
            ST_OSC_ESC -> {
                if (byte == '\\'.code) {
                    handleOsc(stringBytes.toString(Charsets.UTF_8.name()))
                    state = ST_GROUND
                } else {
                    stringBytes.write(0x1B)
                    state = ST_OSC
                    osc(byte)
                }
            }
            ST_STRING -> stringByte(byte)
            ST_STRING_ESC -> {
                if (byte == '\\'.code) {
                    handleString(stringKind, stringBytes.toString(Charsets.UTF_8.name()))
                    state = ST_GROUND
                } else {
                    stringBytes.write(0x1B)
                    state = ST_STRING
                    stringByte(byte)
                }
            }
        }
    }

    private fun ground(byte: Int, utf8: Boolean) {
        when {
            byte == 0x1B -> { resetSeq(); state = ST_ESC }
            byte < 0x20 -> control(byte)
            byte < 0x7F -> { flushUtf8(); printCodePoint(byte) }
            byte == 0x7F -> { /* DEL ignored */ }
            else -> decodeUtf8(byte)
        }
    }

    private fun control(byte: Int) {
        when (byte) {
            0x07 -> { /* BEL: nothing to ring */ }
            0x08 -> backspace()
            0x09 -> tab()
            0x0A, 0x0B, 0x0C -> lineFeed()
            0x0D -> carriageReturn()
            0x0E -> gl = 1 // SO: invoke G1 (DEC graphics when designated so)
            0x0F -> gl = 0 // SI: back to G0
            else -> Unit
        }
    }

    private fun flushUtf8() {
        if (utf8Len > 0) { utf8Len = 0; utf8Need = 0 }
    }

    private fun decodeUtf8(byte: Int) {
        if (utf8Need == 0) {
            when {
                byte and 0xE0 == 0xC0 -> { utf8[0] = byte and 0x1F; utf8Need = 1 }
                byte and 0xF0 == 0xE0 -> { utf8[0] = byte and 0x0F; utf8Need = 2 }
                byte and 0xF8 == 0xF0 -> { utf8[0] = byte and 0x07; utf8Need = 3 }
                else -> { printCodePoint(byte); return } // stray continuation
            }
            utf8Len = 1
        } else if (byte and 0xC0 == 0x80) {
            utf8[utf8Len++] = byte and 0x3F
            utf8Need--
            if (utf8Need == 0) {
                var cp = utf8[0]
                for (i in 1 until utf8Len) cp = (cp shl 6) or utf8[i]
                printCodePoint(cp)
                utf8Len = 0
            }
        } else {
            // Malformed: drop the partial sequence and reprocess this byte.
            utf8Len = 0; utf8Need = 0
            ground(byte, utf8 = true)
        }
    }

    private fun resetSeq() {
        paramCount = 0
        paramFilled = 0
        privateMarker = 0
        intermediate = 0
        escIntermediate = 0
        stringBytes.reset()
        stringKind = 0
    }

    private fun escape(byte: Int) {
        when {
            byte in 0x20..0x2F -> {
                // An intermediate byte: charset designation ESC ( 0, DECALN
                // ESC # 8, and friends are told apart by it, so keep it.
                escIntermediate = byte
                state = ST_ESC_INTERMEDIATE
            }
            escIntermediate != 0 -> {
                val inter = escIntermediate
                escIntermediate = 0
                state = ST_GROUND
                when (inter) {
                    '('.code -> charsets[0] = if (byte == '0'.code) 1 else 0
                    ')'.code -> charsets[1] = if (byte == '0'.code) 1 else 0
                    '*'.code -> charsets[2] = if (byte == '0'.code) 1 else 0
                    '+'.code -> charsets[3] = if (byte == '0'.code) 1 else 0
                    '#'.code -> if (byte == '8'.code) {
                        // DECALN: fill the screen with E for alignment.
                        for (row in buffer.lines) {
                            for (c in 0 until columns) {
                                row.setChar(c, 'E'.code, 1, fg, bg, attr)
                            }
                        }
                    }
                    else -> Unit
                }
            }
            else -> when (byte) {
                '['.code -> { resetSeq(); state = ST_CSI_ENTRY }
                ']'.code -> { resetSeq(); state = ST_OSC }
                'P'.code, '_'.code, '^'.code, 'X'.code -> {
                    resetSeq()
                    stringKind = byte
                    state = ST_STRING
                }
                '7'.code -> { saveCursor(); state = ST_GROUND }
                '8'.code -> { restoreCursor(); state = ST_GROUND }
                'D'.code -> { index(); state = ST_GROUND }
                'E'.code -> { carriageReturn(); index(); state = ST_GROUND }
                'M'.code -> { reverseIndex(); state = ST_GROUND }
                'H'.code -> { tabStops[buffer.cursorCol] = true; state = ST_GROUND }
                'N'.code -> { singleShift = 2; state = ST_GROUND }
                'O'.code -> { singleShift = 3; state = ST_GROUND }
                'c'.code -> { reset(); output.onScreenChanged(); state = ST_GROUND }
                '='.code -> { applicationKeypad = true; state = ST_GROUND }
                '>'.code -> { applicationKeypad = false; state = ST_GROUND }
                else -> state = ST_GROUND
            }
        }
    }

    private fun parseParam(byte: Int) {
        if (byte == ';'.code || byte == ':'.code) {
            if (paramCount < params.size) {
                paramCount++
                if (paramCount < params.size) paramIsSub[paramCount] = byte == ':'.code
            }
            paramFilled = paramCount
        } else {
            if (paramCount >= params.size) return
            val v = if (params[paramCount] < 0) 0 else params[paramCount]
            params[paramCount] = (v * 10 + (byte - '0'.code)).coerceAtMost(65535)
            paramFilled = paramCount + 1
            if (paramCount + 1 > paramFilled) paramFilled = paramCount + 1
        }
    }

    private fun param(index: Int, default: Int): Int {
        if (index >= paramFilled) return default
        val v = params[index]
        return if (v < 0) default else v
    }

    private fun csi(byte: Int) {
        when {
            byte == 0x1B -> { resetSeq(); state = ST_ESC }
            byte < 0x20 -> control(byte)
            state == ST_CSI_ENTRY && byte in 0x30..0x3B -> {
                for (i in 0 until params.size) { params[i] = -1; paramIsSub[i] = false }
                paramCount = 0; paramFilled = 0
                state = ST_CSI_PARAM
                parseParam(byte)
            }
            state == ST_CSI_ENTRY && byte in 0x3C..0x3F -> {
                privateMarker = byte
                for (i in 0 until params.size) { params[i] = -1; paramIsSub[i] = false }
                paramCount = 0; paramFilled = 0
                state = ST_CSI_PARAM
            }
            byte in 0x20..0x2F -> { intermediate = byte; state = ST_CSI_INTERMEDIATE }
            byte in 0x30..0x39 -> { if (state == ST_CSI_ENTRY) state = ST_CSI_PARAM; parseParam(byte) }
            byte == ';'.code || byte == ':'.code -> { state = ST_CSI_PARAM; parseParam(byte) }
            byte in 0x40..0x7E -> { dispatchCsi(byte.toChar()); state = ST_GROUND }
            else -> state = ST_CSI_IGNORE
        }
    }

    private fun osc(byte: Int) {
        when (byte) {
            0x07 -> { handleOsc(stringBytes.toString(Charsets.UTF_8.name())); state = ST_GROUND }
            0x1B -> state = ST_OSC_ESC
            else -> if (stringBytes.size() < MAX_OSC_BYTES) stringBytes.write(byte)
        }
    }

    private fun stringByte(byte: Int) {
        when (byte) {
            0x07 -> {
                // BEL ends a string only for OSC; inside DCS/APC it is data
                // for some senders and a terminator for others. Kitty and
                // sixel senders use ST, so BEL is kept as payload there.
                if (stringBytes.size() < MAX_STRING_BYTES) stringBytes.write(byte)
            }
            0x1B -> state = ST_STRING_ESC
            else -> if (stringBytes.size() < MAX_STRING_BYTES) stringBytes.write(byte)
        }
    }

    /** DCS/APC/PM/SOS bodies, dispatched by their introducer. */
    private fun handleString(kind: Int, body: String) {
        when (kind) {
            '_'.code -> { // APC: Kitty graphics is APC G ...
                if (body.startsWith("G")) {
                    val result = graphics.handle(
                        body.substring(1),
                        cursorRow = buffer.lines[buffer.cursorRow],
                        cursorCol = buffer.cursorCol,
                        alternate = activeAlternate,
                        columns = columns,
                        cellWidthPx = cellWidthPx,
                        cellHeightPx = cellHeightPx,
                    )
                    result.reply?.let { output.write(it) }
                    if (result.cursorDown > 0) {
                        repeat(result.cursorDown) { index() }
                    }
                    if (result.cursorRight > 0) {
                        buffer.cursorCol = (buffer.cursorCol + result.cursorRight)
                            .coerceAtMost(columns - 1)
                        wrapPending = false
                    }
                }
            }
            'P'.code -> handleDcs(body)
            else -> Unit // PM/SOS: nothing we honour
        }
    }

    private fun handleDcs(body: String) {
        when {
            // XTGETTCAP: DCS + q <hex name> ST. Answer the capabilities this
            // terminal really has, so a program can stop guessing from TERM.
            body.startsWith("+q") -> {
                val name = decodeHex(body.substring(2).trim())
                val value = when (name) {
                    "TN" -> "xterm-256color"
                    "Co" -> "256"
                    "RGB" -> "8/8/8"
                    "Tc" -> null // boolean capability: no value
                    "Smulx" -> "\u001b[4:%p1%dm"
                    "Setulc" -> "\u001b[58:2:%p1%d:%p2%d:%p3%dm"
                    else -> return // unknown: silence is the "no" answer
                }
                val reply = if (value == null) {
                    "\u001bP1+r${encodeHex(name)}\u001b\\"
                } else {
                    "\u001bP1+r${encodeHex(name)}=${encodeHex(value)}\u001b\\"
                }
                output.write(reply.toByteArray(Charsets.US_ASCII))
            }
            // DECRQSS: DCS $ q <request> ST — report a setting back.
            body.startsWith("\$q") -> {
                val request = body.substring(2).trim()
                val value = when (request) {
                    "m" -> currentSgrReport()
                    "r" -> "${buffer.scrollTop + 1};${buffer.scrollBottom + 1}r"
                    " q" -> "$cursorStyle q"
                    else -> return
                }
                output.write(
                    "\u001bP1\$r$value\u001b\\".toByteArray(Charsets.US_ASCII),
                )
            }
            // Sixel: DCS <params> q <data> ST. Decoded to an image and
            // placed like a Kitty one, so chafa --format sixel also lands.
            else -> {
                val qAt = body.indexOf('q')
                if (qAt in 0..12 && body.substring(0, qAt).all { it.isDigit() || it == ';' }) {
                    val image = Sixel.decode(body.substring(qAt + 1)) ?: return
                    val id = graphics.transmitRaw(image)
                    val result = graphics.placeRaw(
                        id, buffer.lines[buffer.cursorRow], buffer.cursorCol,
                        activeAlternate, columns, cellWidthPx, cellHeightPx,
                    )
                    if (result.cursorDown > 0) repeat(result.cursorDown) { index() }
                    if (result.cursorRight > 0) {
                        buffer.cursorCol = (buffer.cursorCol + result.cursorRight)
                            .coerceAtMost(columns - 1)
                        wrapPending = false
                    }
                }
            }
        }
    }

    private fun currentSgrReport(): String {
        val parts = ArrayList<String>()
        parts += "0"
        if (attr and TerminalAttr.BOLD != 0) parts += "1"
        if (attr and TerminalAttr.DIM != 0) parts += "2"
        if (attr and TerminalAttr.ITALIC != 0) parts += "3"
        if (underlineStyle != 0) parts += "4:$underlineStyle"
        if (attr and TerminalAttr.BLINK != 0) parts += "5"
        if (attr and TerminalAttr.INVERSE != 0) parts += "7"
        if (attr and TerminalAttr.INVISIBLE != 0) parts += "8"
        if (attr and TerminalAttr.STRIKE != 0) parts += "9"
        if (overline) parts += "53"
        parts += "38;2;${(fg shr 16) and 0xFF};${(fg shr 8) and 0xFF};${fg and 0xFF}"
        parts += "48;2;${(bg shr 16) and 0xFF};${(bg shr 8) and 0xFF};${bg and 0xFF}"
        return parts.joinToString(";") + "m"
    }

    private fun encodeHex(text: String): String =
        text.toByteArray(Charsets.US_ASCII).joinToString("") { "%02X".format(it) }

    private fun decodeHex(text: String): String {
        if (text.length % 2 != 0) return ""
        val bytes = ByteArray(text.length / 2)
        for (i in bytes.indices) {
            bytes[i] = text.substring(i * 2, i * 2 + 2).toIntOrNull(16)?.toByte() ?: return ""
        }
        return String(bytes, Charsets.US_ASCII)
    }

    private fun handleOsc(s: String) {
        val sep = s.indexOf(';')
        val cmd = if (sep < 0) s else s.substring(0, sep)
        val rest = if (sep < 0) "" else s.substring(sep + 1)
        when (cmd) {
            "0", "2" -> { title = rest; output.onTitleChanged(rest) }
            "1" -> Unit
            "4" -> oscPalette(rest)
            "7" -> {
                // file://host/path — keep the path, percent-decoded.
                val path = rest.substringAfter("://", rest)
                    .let { if (it.contains('/')) it.substring(it.indexOf('/')) else it }
                cwd = percentDecode(path)
                output.onCwdChanged(cwd)
            }
            "8" -> {
                // OSC 8 ; params ; URI — an empty URI ends the link.
                val uri = rest.substringAfter(';', "")
                currentLink = uri.ifEmpty { null }
            }
            "9" -> output.onNotification("", rest)
            "10" -> oscDynamicColor(rest, isFg = true)
            "11" -> oscDynamicColor(rest, isFg = false)
            "12" -> {
                if (rest == "?") {
                    respondOsc("12", rgbReport(dynamicCursor))
                } else {
                    parseColorSpec(rest)?.let { dynamicCursor = it }
                }
            }
            "52" -> oscClipboard(rest)
            "104" -> {
                if (rest.isEmpty()) {
                    paletteOverrides.clear()
                } else {
                    rest.split(';').forEach { it.toIntOrNull()?.let(paletteOverrides::remove) }
                }
            }
            "110" -> dynamicFg = TerminalColors.DEFAULT_FG
            "111" -> dynamicBg = TerminalColors.DEFAULT_BG
            "112" -> dynamicCursor = TerminalColors.DEFAULT_CURSOR
            "133" -> oscShellIntegration(rest)
            "777" -> {
                // OSC 777 ; notify ; title ; body
                val parts = rest.split(';', limit = 3)
                if (parts.size >= 3 && parts[0] == "notify") {
                    output.onNotification(parts[1], parts[2])
                }
            }
            "99" -> {
                // Kitty notifications: OSC 99 ; metadata ; payload
                val payload = rest.substringAfter(';', rest)
                if (payload.isNotEmpty()) output.onNotification("", payload)
            }
            else -> Unit
        }
    }

    private fun oscShellIntegration(rest: String) {
        when (rest.firstOrNull()) {
            'A' -> {
                val row = buffer.lines[buffer.cursorRow]
                if (promptMarkRows.lastOrNull() !== row) {
                    promptMarkRows += row
                    if (promptMarkRows.size > 512) promptMarkRows.removeAt(0)
                }
            }
            'D' -> lastCommandExit = rest.substringAfter(';', "").toIntOrNull()
            else -> Unit // B/C mark input/output starts; nothing to store yet
        }
    }

    private fun oscClipboard(rest: String) {
        val parts = rest.split(';', limit = 2)
        if (parts.size < 2) return
        val selection = parts[0]
        val payload = parts[1]
        if (payload == "?") {
            val text = output.onClipboardQuery(selection) ?: return
            val encoded = java.util.Base64.getEncoder()
                .encodeToString(text.toByteArray(Charsets.UTF_8))
            respondOsc("52", "$selection;$encoded")
            return
        }
        if (payload.isEmpty()) {
            output.onClipboard("")
            return
        }
        runCatching { java.util.Base64.getMimeDecoder().decode(payload) }
            .onSuccess { output.onClipboard(String(it, Charsets.UTF_8)) }
    }

    private fun oscPalette(rest: String) {
        val parts = rest.split(';')
        var i = 0
        while (i + 1 < parts.size) {
            val index = parts[i].toIntOrNull()
            val spec = parts[i + 1]
            if (index != null && index in 0..255) {
                if (spec == "?") {
                    respondOsc("4", "$index;${rgbReport(paletteColor(index))}")
                } else {
                    parseColorSpec(spec)?.let { paletteOverrides[index] = it }
                }
            }
            i += 2
        }
    }

    private fun oscDynamicColor(rest: String, isFg: Boolean) {
        if (rest == "?") {
            respondOsc(if (isFg) "10" else "11", rgbReport(if (isFg) dynamicFg else dynamicBg))
            return
        }
        val color = parseColorSpec(rest) ?: return
        if (isFg) dynamicFg = color else dynamicBg = color
    }

    /** `rgb:r/g/b` with 1-4 hex digits per channel, or `#rrggbb`. */
    private fun parseColorSpec(spec: String): Int? {
        val text = spec.trim()
        if (text.startsWith("#") && text.length == 7) {
            val v = text.substring(1).toIntOrNull(16) ?: return null
            return TerminalColors.rgb(v shr 16, v shr 8, v)
        }
        if (!text.startsWith("rgb:")) return null
        val channels = text.substring(4).split('/')
        if (channels.size != 3) return null
        val values = channels.map { channel ->
            val v = channel.toIntOrNull(16) ?: return null
            when (channel.length) {
                1 -> v * 17
                2 -> v
                3 -> v shr 4
                4 -> v shr 8
                else -> return null
            }
        }
        return TerminalColors.rgb(values[0], values[1], values[2])
    }

    private fun rgbReport(color: Int): String {
        fun channel(shift: Int): String {
            val v = (color shr shift) and 0xFF
            return "%02x%02x".format(v, v)
        }
        return "rgb:${channel(16)}/${channel(8)}/${channel(0)}"
    }

    private fun respondOsc(cmd: String, value: String) {
        output.write("\u001b]$cmd;$value\u001b\\".toByteArray(Charsets.US_ASCII))
    }

    private fun percentDecode(text: String): String {
        if ('%' !in text) return text
        val bytes = java.io.ByteArrayOutputStream()
        var i = 0
        while (i < text.length) {
            if (text[i] == '%' && i + 2 < text.length) {
                val v = text.substring(i + 1, i + 3).toIntOrNull(16)
                if (v != null) {
                    bytes.write(v)
                    i += 3
                    continue
                }
            }
            bytes.write(text[i].code)
            i++
        }
        return String(bytes.toByteArray(), Charsets.UTF_8)
    }

    // =======================================================================
    // CSI dispatch
    // =======================================================================

    private fun dispatchCsi(final: Char) {
        when (final) {
            'A' -> setCursor(buffer.cursorCol, buffer.cursorRow - param(0, 1).coerceAtLeast(1))
            'B' -> setCursor(buffer.cursorCol, buffer.cursorRow + param(0, 1).coerceAtLeast(1))
            'C' -> setCursor(buffer.cursorCol + param(0, 1).coerceAtLeast(1), buffer.cursorRow)
            'D' -> setCursor(buffer.cursorCol - param(0, 1).coerceAtLeast(1), buffer.cursorRow)
            'E' -> { setCursor(buffer.cursorCol, buffer.cursorRow + param(0, 1).coerceAtLeast(1)); carriageReturn() }
            'F' -> { setCursor(buffer.cursorCol, buffer.cursorRow - param(0, 1).coerceAtLeast(1)); carriageReturn() }
            'G', '`' -> setCursor(param(0, 1) - 1, buffer.cursorRow)
            'd' -> setCursor(buffer.cursorCol, param(0, 1) - 1)
            'H', 'f' -> {
                val r = param(0, 1) - 1
                val c = param(1, 1) - 1
                setCursor(c, if (originMode) r + buffer.scrollTop else r)
                // A prompt occasionally parks the cursor, but a program that
                // keeps placing it further down the screen is painting a UI.
                if (r > 0 || c > 0) {
                    absoluteCsiCount++
                    if (absoluteCsiCount >= 3) fullScreenDetected = true
                }
            }
            'J' -> {
                buffer.eraseInDisplay(param(0, 0), fg, bg)
                if (param(0, 0) >= 2) graphics.clearScreen(activeAlternate)
                wrapPending = false
            }
            'a' -> setCursor(buffer.cursorCol + param(0, 1).coerceAtLeast(1), buffer.cursorRow)
            'e' -> setCursor(buffer.cursorCol, buffer.cursorRow + param(0, 1).coerceAtLeast(1))
            'j' -> setCursor(buffer.cursorCol - param(0, 1).coerceAtLeast(1), buffer.cursorRow)
            'k' -> setCursor(buffer.cursorCol, buffer.cursorRow - param(0, 1).coerceAtLeast(1))
            'K' -> {
                when (param(0, 0)) {
                    1 -> buffer.eraseInLine(buffer.cursorRow, 0, buffer.cursorCol, fg, bg)
                    2 -> buffer.eraseInLine(buffer.cursorRow, 0, columns - 1, fg, bg)
                    else -> buffer.eraseInLine(buffer.cursorRow, buffer.cursorCol, columns - 1, fg, bg)
                }
                wrapPending = false
            }
            'L' -> buffer.insertLines(buffer.cursorRow, param(0, 1).coerceAtLeast(1), fg, bg)
            'M' -> buffer.deleteLines(buffer.cursorRow, param(0, 1).coerceAtLeast(1), fg, bg)
            'P' -> buffer.deleteChars(buffer.cursorRow, buffer.cursorCol, param(0, 1).coerceAtLeast(1), fg, bg)
            '@' -> buffer.insertChars(buffer.cursorRow, buffer.cursorCol, param(0, 1).coerceAtLeast(1), fg, bg)
            'X' -> buffer.eraseInLine(buffer.cursorRow, buffer.cursorCol, buffer.cursorCol + param(0, 1).coerceAtLeast(1) - 1, fg, bg)
            'S' -> buffer.scrollUp(buffer.scrollTop, buffer.scrollBottom, param(0, 1).coerceAtLeast(1), fg, bg)
            'T' -> buffer.scrollDown(buffer.scrollTop, buffer.scrollBottom, param(0, 1).coerceAtLeast(1), fg, bg)
            'r' -> {
                val top = (param(0, 1) - 1).coerceIn(0, rows - 1)
                val bottom = (param(1, rows) - 1).coerceIn(0, rows - 1)
                if (bottom > top) { buffer.scrollTop = top; buffer.scrollBottom = bottom }
                setCursor(0, if (originMode) top else 0)
            }
            's' -> if (intermediate == 0) saveCursor()
            'u' -> kittyKeyboardOrRestore()
            'p' -> when {
                intermediate == '!'.code -> softReset()
                intermediate == '$'.code -> reportMode()
                else -> Unit
            }
            'g' -> when (param(0, 0)) {
                0 -> tabStops[buffer.cursorCol] = false
                3 -> tabStops = BooleanArray(columns)
                else -> Unit
            }
            'Z' -> repeatTimes(param(0, 1).coerceAtLeast(1)) {
                var c = buffer.cursorCol - 1
                while (c > 0 && !tabStops[c]) c--
                buffer.cursorCol = if (c < 0) 0 else c
            }
            'b' -> if (lastPrinted != 0) repeatTimes(param(0, 1).coerceAtLeast(1)) { printCodePoint(lastPrinted) }
            'm' -> sgr()
            'h' -> modes(set = true)
            'l' -> modes(set = false)
            'n' -> when {
                param(0, 0) == 5 -> respond("\u001b[0n")
                param(0, 0) == 6 && privateMarker == '?'.code ->
                    respond("\u001b[?${buffer.cursorRow + 1};${buffer.cursorCol + 1}R")
                param(0, 0) == 6 ->
                    respond("\u001b[${buffer.cursorRow + 1};${buffer.cursorCol + 1}R")
                param(0, 0) == 15 -> respond("\u001b[?13n") // no printer
                param(0, 0) == 25 -> respond("\u001b[?20n") // UDK unlocked
                param(0, 0) == 26 -> respond("\u001b[?27;1n")
                else -> Unit
            }
            'c' -> when (privateMarker) {
                '='.code -> respond("\u001bP!|00000000\u001b\\") // tertiary DA
                // A secondary DA (CSI > c) is not the same question as the
                // primary one. Answering it with the primary report left tmux
                // with a reply it was not waiting for, which came back as
                // keyboard input and echoed as "1;2c0;276;0c".
                '>'.code -> respond("\u001b[>0;276;0c")
                else -> respond("\u001b[?1;2c")
            }
            'q' -> if (intermediate == ' '.code) cursorStyle = param(0, 0)
            't' -> windowOps()
            'x' -> respond("\u001b[${param(0, 0)};1;1;1;1;1;0x") // DECREQTPARM
            else -> Unit
        }
    }

    /**
     * CSI u is three sequences wearing one final byte: plain is SCORC
     * (restore cursor), `CSI >flags u` pushes Kitty keyboard flags,
     * `CSI < u` pops, `CSI =flags;mode u` sets, `CSI ? u` queries. Reading
     * a push as a restore teleported the cursor in every program that
     * negotiates the protocol (vim, Codex) — the flags are the point.
     */
    private fun kittyKeyboardOrRestore() {
        when (privateMarker) {
            '>'.code -> {
                kittyKeyboardStack.addLast(param(0, 0))
                if (kittyKeyboardStack.size > 16) kittyKeyboardStack.removeFirst()
            }
            '<'.code -> {
                val count = param(0, 1).coerceAtLeast(1)
                repeat(count) {
                    if (kittyKeyboardStack.isNotEmpty()) kittyKeyboardStack.removeLast()
                }
            }
            '='.code -> {
                val flags = param(0, 0)
                val mode = param(1, 1)
                val current = kittyKeyboardFlags
                val next = when (mode) {
                    1 -> flags
                    2 -> current or flags
                    3 -> current and flags.inv()
                    else -> flags
                }
                if (kittyKeyboardStack.isEmpty()) {
                    kittyKeyboardStack.addLast(next)
                } else {
                    kittyKeyboardStack[kittyKeyboardStack.lastIndex] = next
                }
            }
            '?'.code -> respond("\u001b[?${kittyKeyboardFlags}u")
            else -> restoreCursor()
        }
    }

    /** DECRQM: report whether a mode is set, reset, or unknown. */
    private fun reportMode() {
        val mode = param(0, 0)
        val value = if (privateMarker == '?'.code) {
            when (mode) {
                1 -> applicationCursorKeys
                6 -> originMode
                7 -> autoWrap
                12 -> cursorBlink
                25 -> cursorVisible
                47, 1047, 1049 -> activeAlternate
                1000, 1002, 1003 -> mouseTracking != 0
                1004 -> focusTracking
                1005 -> mouseUtf8
                1006 -> mouseSgr
                1007 -> alternateScroll
                2004 -> bracketedPaste
                2026 -> synchronizedOutput
                2048 -> inBandResize
                else -> null
            }
        } else {
            when (mode) {
                4 -> insertMode
                20 -> lineFeedNewLine
                else -> null
            }
        }
        val state = when (value) {
            null -> 0
            true -> 1
            false -> 2
        }
        if (privateMarker == '?'.code) {
            respond("\u001b[?$mode;$state\$y")
        } else {
            respond("\u001b[$mode;$state\$y")
        }
    }

    /** XTWINOPS: the size reports programs ask for; the rest is ignored. */
    private fun windowOps() {
        when (param(0, 0)) {
            14 -> respond("\u001b[4;${rows * cellHeightPx};${columns * cellWidthPx}t")
            16 -> respond("\u001b[6;$cellHeightPx;${cellWidthPx}t")
            18, 19 -> respond("\u001b[8;$rows;${columns}t")
            22 -> titleStack.addLast(title)
            23 -> {
                val restored = if (titleStack.isEmpty()) "" else titleStack.removeLast()
                title = restored
                output.onTitleChanged(restored)
            }
            else -> Unit
        }
    }

    /** DECSTR: soft reset — modes and pen back, screen contents kept. */
    private fun softReset() {
        cursorVisible = true
        insertMode = false
        originMode = false
        autoWrap = true
        applicationCursorKeys = false
        applicationKeypad = false
        charsets.fill(0)
        gl = 0
        singleShift = -1
        currentLink = null
        resetSgr()
        buffer.scrollTop = 0
        buffer.scrollBottom = rows - 1
        savedCol = 0
        savedRow = 0
    }

    private inline fun repeatTimes(times: Int, body: () -> Unit) {
        for (i in 0 until times) body()
    }

    private fun respond(s: String) {
        output.write(s.toByteArray(Charsets.US_ASCII))
    }

    private fun sgr() {
        // CSI >4;level m is modifyOtherKeys, not an SGR sequence; treating
        // it as one set underline+dim on every program that asked.
        if (privateMarker == '>'.code) {
            if (param(0, 0) == 4) modifyOtherKeys = param(1, 0)
            return
        }
        if (privateMarker != 0) return
        if (paramFilled == 0) { resetSgr(); return }
        var i = 0
        while (i < paramFilled) {
            if (paramIsSub[i]) { i++; continue } // consumed by its head
            when (val p = param(i, 0)) {
                0 -> resetSgr()
                1 -> attr = attr or TerminalAttr.BOLD
                2 -> attr = attr or TerminalAttr.DIM
                3 -> attr = attr or TerminalAttr.ITALIC
                4 -> {
                    // 4 alone is a plain underline; 4:x picks the style
                    // (0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed).
                    val style = if (i + 1 < paramFilled && paramIsSub[i + 1]) {
                        i++
                        param(i, 1)
                    } else {
                        1
                    }
                    underlineStyle = style.coerceIn(0, 5)
                    attr = if (underlineStyle == 0) {
                        attr and TerminalAttr.UNDERLINE.inv()
                    } else {
                        attr or TerminalAttr.UNDERLINE
                    }
                }
                5, 6 -> attr = attr or TerminalAttr.BLINK
                7 -> attr = attr or TerminalAttr.INVERSE
                8 -> attr = attr or TerminalAttr.INVISIBLE
                9 -> attr = attr or TerminalAttr.STRIKE
                21 -> attr = attr and TerminalAttr.BOLD.inv()
                22 -> attr = attr and (TerminalAttr.BOLD or TerminalAttr.DIM).inv()
                23 -> attr = attr and TerminalAttr.ITALIC.inv()
                24 -> {
                    attr = attr and TerminalAttr.UNDERLINE.inv()
                    underlineStyle = 0
                }
                25 -> attr = attr and TerminalAttr.BLINK.inv()
                27 -> attr = attr and TerminalAttr.INVERSE.inv()
                28 -> attr = attr and TerminalAttr.INVISIBLE.inv()
                29 -> attr = attr and TerminalAttr.STRIKE.inv()
                in 30..37 -> fg = paletteColor(p - 30)
                39 -> fg = dynamicFg
                in 40..47 -> bg = paletteColor(p - 40)
                49 -> bg = dynamicBg
                53 -> overline = true
                55 -> overline = false
                in 90..97 -> fg = paletteColor(p - 90 + 8)
                in 100..107 -> bg = paletteColor(p - 100 + 8)
                38 -> i = extendedColor(i) { fg = it }
                48 -> i = extendedColor(i) { bg = it }
                58 -> i = extendedColor(i) { underlineColor = it }
                59 -> underlineColor = 0
                else -> Unit
            }
            i++
        }
    }

    /**
     * Reads an extended colour after 38/48/58 in either spelling:
     * `38;5;n`, `38;2;r;g;b`, `38:5:n`, `38:2::r:g:b` (the empty slot is
     * the colour-space id). Returns the last parameter index consumed.
     */
    private inline fun extendedColor(index: Int, apply: (Int) -> Unit): Int {
        val kind = param(index + 1, 0)
        return when (kind) {
            5 -> {
                apply(paletteColor(param(index + 2, 0)))
                index + 2
            }
            2 -> {
                // Colon form may carry a colour-space id: 38:2::r:g:b has
                // five sub-parameters, 38:2:r:g:b has four.
                val colon = index + 1 < paramFilled && paramIsSub[index + 1]
                val base = if (colon && index + 5 < paramFilled && paramIsSub[index + 5]) {
                    index + 3
                } else {
                    index + 2
                }
                apply(
                    TerminalColors.rgb(
                        param(base, 0), param(base + 1, 0), param(base + 2, 0),
                    ),
                )
                base + 2
            }
            else -> index
        }
    }

    private fun resetSgr() {
        fg = dynamicFg
        bg = dynamicBg
        attr = 0
        underlineStyle = 0
        underlineColor = 0
        overline = false
    }

    private fun modes(set: Boolean) {
        if (privateMarker == '?'.code) {
            var i = 0
            while (i < paramFilled) {
                when (param(i, 0)) {
                    1 -> applicationCursorKeys = set
                    5 -> reverseVideo = set
                    6 -> originMode = set
                    7 -> autoWrap = set
                    9 -> mouseTracking = if (set) 1 else 0
                    12 -> cursorBlink = set
                    25 -> cursorVisible = set
                    47, 1047, 1049 -> switchAlternate(set, save = param(i, 0) == 1049)
                    1000 -> mouseTracking = if (set) 2 else 0
                    1002 -> mouseTracking = if (set) 3 else 0
                    1003 -> mouseTracking = if (set) 4 else 0
                    1004 -> focusTracking = set
                    1005 -> mouseUtf8 = set
                    1006 -> mouseSgr = set
                    1007 -> alternateScroll = set
                    1015 -> Unit
                    1016 -> Unit
                    1048 -> if (set) saveCursor() else restoreCursor()
                    2004 -> bracketedPaste = set
                    2026 -> {
                        synchronizedOutput = set
                        // The frame is complete: the redraw it held back
                        // goes out now, once, with the whole picture.
                        if (!set) output.onScreenChanged()
                    }
                    2048 -> inBandResize = set
                    else -> Unit
                }
                i++
            }
        } else {
            var i = 0
            while (i < paramFilled) {
                when (param(i, 0)) {
                    4 -> insertMode = set
                    20 -> lineFeedNewLine = set
                    else -> Unit
                }
                i++
            }
        }
    }

    private fun switchAlternate(on: Boolean, save: Boolean) {
        if (on == activeAlternate) return
        if (on) {
            if (save) saveCursor()
            activeAlternate = true
            fullScreenDetected = true
            buffer = alternate
            alternate.reset()
        } else {
            activeAlternate = false
            // The program that was painting a UI has finished; a swipe over the
            // prompt should scroll our own history again.
            fullScreenDetected = false
            absoluteCsiCount = 0
            buffer = normal
            if (save) restoreCursor()
        }
        wrapPending = false
    }

    private fun saveCursor() {
        savedCol = buffer.cursorCol; savedRow = buffer.cursorRow
        savedFg = fg; savedBg = bg; savedAttr = attr
        savedOrigin = originMode; savedAutoWrap = autoWrap
        savedCharset = charsets[gl]; savedGl = gl
        savedUnderlineStyle = underlineStyle
        savedUnderlineColor = underlineColor
        savedOverline = overline
    }

    private fun restoreCursor() {
        buffer.cursorCol = savedCol.coerceIn(0, columns - 1)
        buffer.cursorRow = savedRow.coerceIn(0, rows - 1)
        fg = savedFg; bg = savedBg; attr = savedAttr
        originMode = savedOrigin; autoWrap = savedAutoWrap
        gl = savedGl
        charsets[gl] = savedCharset
        underlineStyle = savedUnderlineStyle
        underlineColor = savedUnderlineColor
        overline = savedOverline
        wrapPending = false
    }

    /** RIS: everything back to how a fresh terminal looks. */
    private fun reset() {        normal.reset()
        alternate.reset()
        buffer = normal
        activeAlternate = false
        fg = TerminalColors.DEFAULT_FG
        bg = TerminalColors.DEFAULT_BG
        attr = 0
        autoWrap = true
        originMode = false
        insertMode = false
        cursorVisible = true
        applicationCursorKeys = false
        applicationKeypad = false
        mouseTracking = 0
        mouseSgr = false
        mouseUtf8 = false
        cursorStyle = 0
        bracketedPaste = false
        focusTracking = false
        synchronizedOutput = false
        inBandResize = false
        alternateScroll = false
        reverseVideo = false
        lineFeedNewLine = false
        modifyOtherKeys = 0
        kittyKeyboardStack.clear()
        charsets.fill(0)
        gl = 0
        singleShift = -1
        currentLink = null
        underlineStyle = 0
        underlineColor = 0
        overline = false
        dynamicFg = TerminalColors.DEFAULT_FG
        dynamicBg = TerminalColors.DEFAULT_BG
        dynamicCursor = TerminalColors.DEFAULT_CURSOR
        paletteOverrides.clear()
        graphics.clear()
        promptMarkRows.clear()
        titleStack.clear()
        fg = dynamicFg
        bg = dynamicBg
        tabStops = BooleanArray(columns) { it % 8 == 0 }
        wrapPending = false
        fullScreenDetected = false
        absoluteCsiCount = 0
    }

    /**
     * Clears the screen and the history. A session switch replays the new
     * shell's screen from the engine, so the old one must not be underneath it.
     */
    fun hardReset() {
        reset()
        output.onScreenChanged()
    }

    // =======================================================================
    // resize
    // =======================================================================

    fun resize(newColumns: Int, newRows: Int) {
        if (newColumns == columns && newRows == rows) return
        columns = newColumns
        rows = newRows
        normal.resize(newColumns, newRows)
        alternate.resize(newColumns, newRows)
        tabStops = BooleanArray(newColumns) { it % 8 == 0 }
        buffer.scrollTop = 0
        buffer.scrollBottom = newRows - 1
        buffer.cursorRow = buffer.cursorRow.coerceIn(0, newRows - 1)
        buffer.cursorCol = buffer.cursorCol.coerceIn(0, newColumns - 1)
        wrapPending = false
        output.onScreenChanged()
    }

    // =======================================================================
    // input encoding (called by the view)
    // =======================================================================

    /** The arrow/Home/End form depends on DECCKM, set by the program. */
    fun cursorKey(final: Char, mods: KeyMods = KeyMods.NONE): ByteArray {
        val sequence = TerminalKeys.cursor(final, mods, applicationCursorKeys)
        return sequence.toByteArray(Charsets.US_ASCII)
    }

    /** True when the program asked for the mouse, so a tap should be a click. */
    fun mouseReporting(): Boolean = mouseTracking != 0

    /**
     * Whether a vertical drag should move the page this emulator holds.
     *
     * A program that asked for the mouse wants the drag as a wheel report, and the
     * alternate screen is a canvas that repaints itself, so both keep the gesture.
     * Everything else pans what it holds — one row of history is worth panning,
     * because the alternative was sending wheel bytes to a shell that has no use
     * for them and would drop them into the prompt line.
     *
     * A shell behind a multiplexer used to fail this test for the reader who
     * needed it most: the program repaints its own viewport and the lines that
     * leave it go into the multiplexer's history, out of reach. The engine answers
     * that by handing the pane's history over at attach, so the scrollback here
     * *is* the pane's, and paging it costs no round trip.
     */
    fun pansLocalHistory(): Boolean =
        !mouseReporting() && !alternateScreen && !fullScreenDetected && cursorVisible &&
            buffer.scrollback.isNotEmpty()

    /** A text match in the scrollback plus live page, row counted from the top. */
    data class Match(val row: Int, val col: Int)

    /** Finds every occurrence of [query] in the page, case-insensitively. */
    fun findMatches(query: String): List<Match> {
        if (query.isEmpty()) return emptyList()
        val page = buffer.scrollback + buffer.lines
        val matches = ArrayList<Match>()
        page.forEachIndexed { row, line ->
            val text = line.text()
            var at = text.indexOf(query, ignoreCase = true)
            while (at >= 0) {
                matches += Match(row, at)
                at = text.indexOf(query, at + query.length.coerceAtLeast(1), ignoreCase = true)
            }
        }
        return matches
    }

    /** Rows that look like a shell prompt, oldest to newest. */
    fun findPrompts(): List<Match> {
        val page = buffer.scrollback + buffer.lines
        // OSC 133 marks are the shell saying where its prompts are; the
        // ends-with-$#%> guess below is only for shells that never said.
        if (promptMarkRows.isNotEmpty()) {
            val marked = promptMarkRows.mapNotNull { markedRow ->
                val index = page.indexOfFirst { it === markedRow }
                if (index < 0) null else Match(index, 0)
            }
            if (marked.isNotEmpty()) return marked
        }
        val prompts = ArrayList<Match>()
        page.forEachIndexed { row, line ->
            val text = line.text().trimEnd()
            if (text.isNotEmpty() && text.last() in "$#%>") {
                prompts += Match(row, text.length - 1)
            }
        }
        return prompts
    }

    /** The modes to restore if this session is reattached (see [TerminalModes]). */
    fun snapshotModes(): TerminalModes = TerminalModes(
        mouseTracking = mouseTracking,
        mouseSgr = mouseSgr,
        mouseUtf8 = mouseUtf8,
        alternate = activeAlternate,
        applicationCursorKeys = applicationCursorKeys,
        bracketedPaste = bracketedPaste,
        cursorVisible = cursorVisible,
        fullScreen = fullScreenDetected,
        focusTracking = focusTracking,
        kittyKeyboardFlags = kittyKeyboardFlags,
    )

    /**
     * Puts back the modes of a session that is already running. Called on a
     * fresh emulator before the engine's replay is written, so the replay lands
     * on the screen and in the mode the program expects.
     */
    fun applyModes(modes: TerminalModes) {
        mouseTracking = modes.mouseTracking
        mouseSgr = modes.mouseSgr
        mouseUtf8 = modes.mouseUtf8
        applicationCursorKeys = modes.applicationCursorKeys
        bracketedPaste = modes.bracketedPaste
        cursorVisible = modes.cursorVisible
        fullScreenDetected = modes.fullScreen
        focusTracking = modes.focusTracking
        kittyKeyboardStack.clear()
        if (modes.kittyKeyboardFlags != 0) {
            kittyKeyboardStack.addLast(modes.kittyKeyboardFlags)
        }
        if (modes.alternate != activeAlternate) {
            activeAlternate = modes.alternate
            buffer = if (modes.alternate) alternate else normal
            wrapPending = false
        }
    }

    /**
     * A mouse report, or null when the program has not asked for the mouse.
     * [button] uses the xterm codes (0 left, 1 middle, 2 right, 3 release,
     * 64/65 wheel up/down); [col]/[row] are zero-based cells.
     */
    fun mouseReport(
        button: Int,
        col: Int,
        row: Int,
        release: Boolean,
        mods: KeyMods = KeyMods.NONE,
    ): ByteArray? {
        if (!mouseReporting()) return null
        if (mouseTracking == 1 && release) return null // X10: press only
        val modBits = (if (mods.shift) 4 else 0) +
            (if (mods.alt) 8 else 0) + (if (mods.ctrl) 16 else 0)
        val cb = when {
            release && mouseSgr -> button + modBits
            release -> 3 + modBits
            else -> button + modBits
        }
        val x = col + 1
        val y = row + 1
        return when {
            mouseSgr -> sgrMouse(cb, x, y, release)
            mouseUtf8 -> {
                // DECSET 1005: coordinates as UTF-8 code points (32 + n),
                // which is what lets a wide grid report past column 223.
                val head = "\u001b[M".toByteArray(Charsets.US_ASCII)
                head + String(Character.toChars(cb + 32)).toByteArray(Charsets.UTF_8) +
                    String(Character.toChars(x + 32)).toByteArray(Charsets.UTF_8) +
                    String(Character.toChars(y + 32)).toByteArray(Charsets.UTF_8)
            }
            else -> byteArrayOf(
                0x1B, '['.code.toByte(), 'M'.code.toByte(),
                (cb + 32).toByte(),
                (32 + minOf(x, 223)).toByte(),
                (32 + minOf(y, 223)).toByte(),
            )
        }
    }

    /** An SGR mouse report regardless of the mode, for a reattached TUI. */
    fun sgrReport(button: Int, col: Int, row: Int, release: Boolean): ByteArray =
        sgrMouse(button, col + 1, row + 1, release)

    private fun sgrMouse(cb: Int, x: Int, y: Int, release: Boolean): ByteArray {
        val suffix = if (release) 'm' else 'M'
        return "\u001b[<$cb;$x;$y$suffix".toByteArray(Charsets.US_ASCII)
    }

    companion object {
        private const val ST_GROUND = 0
        private const val ST_ESC = 1
        private const val ST_ESC_INTERMEDIATE = 2
        private const val ST_CSI_ENTRY = 3
        private const val ST_CSI_PARAM = 4
        private const val ST_CSI_INTERMEDIATE = 5
        private const val ST_CSI_IGNORE = 6
        private const val ST_OSC = 7
        private const val ST_OSC_ESC = 8
        private const val ST_STRING = 9
        private const val ST_STRING_ESC = 10

        private const val MAX_OSC_BYTES = 1024 * 1024
        private const val MAX_STRING_BYTES = 32 * 1024 * 1024

        /** DEC special graphics: 0x5F..0x7E mapped to the glyphs they draw. */
        private val DEC_SPECIAL = intArrayOf(
            0x00A0, 0x25C6, 0x2592, 0x2409, 0x240C, 0x240D, 0x240A, 0x00B0,
            0x00B1, 0x2424, 0x240B, 0x2518, 0x2510, 0x250C, 0x2514, 0x253C,
            0x23BA, 0x23BB, 0x2500, 0x23BC, 0x23BD, 0x251C, 0x2524, 0x2534,
            0x252C, 0x2502, 0x2264, 0x2265, 0x03C0, 0x2260, 0x00A3, 0x00B7,
        )
    }
}

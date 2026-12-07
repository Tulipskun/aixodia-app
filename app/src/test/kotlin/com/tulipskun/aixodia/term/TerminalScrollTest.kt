package com.tulipskun.aixodia.term

import android.view.MotionEvent
import android.view.View
import app.cash.paparazzi.Paparazzi
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

/**
 * A finger on the grid. The page used to be pinned to the live screen, so a
 * drag did nothing unless the program turned it into a wheel; these tests move
 * a finger over a view that has history and look at where the page ended up.
 */
class TerminalScrollTest {

    @get:Rule
    val paparazzi = Paparazzi()

    private class Sink : TerminalOutput {
        val sent = StringBuilder()

        /** How many messages the view handed over, not how many bytes. */
        var writes = 0

        /** Wired to the view by the tests that care about a repaint, the way
         *  the panel wires it in the app. */
        var onChanged: (() -> Unit)? = null

        override fun write(bytes: ByteArray) {
            writes++
            sent.append(String(bytes, Charsets.ISO_8859_1))
        }

        override fun onScreenChanged() {
            onChanged?.invoke()
        }

        override fun onTitleChanged(title: String) = Unit
    }

    private class Tty(val view: TerminalView, val emulator: TerminalEmulator, val sink: Sink) {
        val atBottom = mutableListOf<Boolean>()

        val pan: Float
            get() = TerminalView::class.java
                .getDeclaredField("scrollTopPx")
                .apply { isAccessible = true }
                .getFloat(view)

        /** The height the grid is painting a row at. */
        val cellHeight: Float
            get() = TerminalView::class.java
                .getDeclaredField("cellHeight")
                .apply { isAccessible = true }
                .getFloat(view)

        /**
         * Which row of the whole page — history first, then the live screen —
         * sits at the top of the view. Holding it across a resize is what it
         * means for the text a reader is looking at not to move.
         */
        val anchorRow: Int
            get() = emulator.buffer.scrollback.size - (pan / cellHeight).toInt()

        /**
         * What the last row of the live screen says — the shell's own line, which
         * a reader standing at the prompt expects to be the bottom of the page.
         */
        val lastRowText: String
            get() {
                val row = emulator.buffer.lines.last()
                val end = row.lastWritten
                if (end < 0) return ""
                return buildString {
                    for (c in 0..end) {
                        val cp = row.chars[c]
                        if (cp != 0) appendCodePoint(cp)
                    }
                }
            }

        /**
         * The grid follows a layout change on the spot; this is the report that
         * waits for the layout to stop, asked for here rather than posted.
         */
        fun resizeToView() {
            TerminalView::class.java
                .getDeclaredMethod("resizeToView")
                .apply { isAccessible = true }
                .invoke(view)
        }

        /** What the row at the top of the view says — the line a reader is on. */
        val topRowText: String
            get() {
                val page = emulator.buffer.scrollback + emulator.buffer.lines
                if (page.isEmpty()) return ""
                return page[anchorRow.coerceIn(0, page.size - 1)].text()
            }

        /** Bytes off the wire, straight into the shell's screen. */
        fun feed(text: String) = emulator.write(text.toByteArray())
    }

    /** A view laid out at a phone-sized page, over a shell that has scrolled. */
    private fun tty(lines: Int, tail: String = ""): Tty {
        val sink = Sink()
        val emulator = TerminalEmulator(80, 24, sink)
        for (i in 1..lines) emulator.write("line $i of the history\r\n".toByteArray())
        if (tail.isNotEmpty()) emulator.write(tail.toByteArray())
        val view = TerminalView(paparazzi.context)
        val tty = Tty(view, emulator, sink)
        view.inputSink = { sink.write(it) }
        view.onScrollChanged = { tty.atBottom += it }
        view.setEmulator(emulator)
        view.measure(
            View.MeasureSpec.makeMeasureSpec(1080, View.MeasureSpec.EXACTLY),
            View.MeasureSpec.makeMeasureSpec(1920, View.MeasureSpec.EXACTLY),
        )
        view.layout(0, 0, 1080, 1920)
        return tty
    }

    private fun TerminalView.drag(fromY: Float, toY: Float, steps: Int = 10) {
        val down = 1_000L
        dispatchTouchEvent(MotionEvent.obtain(down, down, MotionEvent.ACTION_DOWN, 540f, fromY, 0))
        for (i in 1..steps) {
            val y = fromY + (toY - fromY) * i / steps
            dispatchTouchEvent(
                MotionEvent.obtain(down, down + i * 16L, MotionEvent.ACTION_MOVE, 540f, y, 0),
            )
        }
        dispatchTouchEvent(MotionEvent.obtain(down, down + (steps + 1) * 16L, MotionEvent.ACTION_UP, 540f, toY, 0))
    }

    /** A drag along an arbitrary path, for gestures that are not straight down. */
    private fun TerminalView.dragAlong(fromX: Float, fromY: Float, toX: Float, toY: Float, steps: Int = 10) {
        val down = 1_000L
        dispatchTouchEvent(MotionEvent.obtain(down, down, MotionEvent.ACTION_DOWN, fromX, fromY, 0))
        for (i in 1..steps) {
            val t = i.toFloat() / steps
            dispatchTouchEvent(
                MotionEvent.obtain(
                    down, down + i * 16L, MotionEvent.ACTION_MOVE,
                    fromX + (toX - fromX) * t, fromY + (toY - fromY) * t, 0,
                ),
            )
        }
        dispatchTouchEvent(MotionEvent.obtain(down, down + (steps + 1) * 16L, MotionEvent.ACTION_UP, toX, toY, 0))
    }

    private fun TerminalView.tap(y: Float) {
        val at = 2_000L
        dispatchTouchEvent(MotionEvent.obtain(at, at, MotionEvent.ACTION_DOWN, 540f, y, 0))
        dispatchTouchEvent(MotionEvent.obtain(at, at + 40L, MotionEvent.ACTION_UP, 540f, y, 0))
    }

    @Test
    fun dragDownShowsHistory() {
        val tty = tty(lines = 100)
        tty.view.drag(fromY = 600f, toY = 1200f)
        assertTrue("the page should follow the finger down into history", tty.pan > 0f)
        assertFalse("the page is no longer at the prompt", tty.atBottom.last())
    }

    /**
     * A sideways sweep with a thumb is not a level line; it drifts down as the
     * arc closes. The page used to call that drift a scroll at 45° and keep the
     * menu shut; now only a clearly vertical drag is the page's.
     */
    @Test
    fun aSlightlyDiagonalSwipeIsTheDrawers() {
        val tty = tty(lines = 100)
        var vertical = 0
        tty.view.onVerticalDrag = { if (it) vertical++ }
        tty.view.dragAlong(fromX = 300f, fromY = 600f, toX = 600f, toY = 957f)
        assertEquals("a 50° sweep is not a scroll", 0, vertical)
        assertEquals("and the page did not move", 0f, tty.pan, 0.5f)
    }

    @Test
    fun aClearlyVerticalSwipeStillScrolls() {
        val tty = tty(lines = 100)
        var vertical = 0
        tty.view.onVerticalDrag = { if (it) vertical++ }
        tty.view.dragAlong(fromX = 400f, fromY = 500f, toX = 600f, toY = 1049f)
        assertEquals("a 70° sweep is the page's", 1, vertical)
        assertTrue("and it moved the page", tty.pan > 0f)
    }

    @Test
    fun dragUpReturnsToThePrompt() {
        val tty = tty(lines = 100)
        tty.view.drag(fromY = 200f, toY = 1200f)
        assertTrue(tty.pan > 0f)
        repeat(6) { tty.view.drag(fromY = 1400f, toY = 400f) }
        assertEquals("back at the live screen", 0f, tty.pan, 0.5f)
        assertTrue("the button disappears again", tty.atBottom.last())
    }

    @Test
    fun thePageStopsAtTheOldestRow() {
        val tty = tty(lines = 100)
        repeat(30) { tty.view.drag(fromY = 100f, toY = 1800f) }
        val max = tty.pan
        tty.view.drag(fromY = 100f, toY = 1800f)
        assertEquals("dragging past the top changes nothing", max, tty.pan, 0.5f)
    }

    @Test
    fun typingBringsThePageBack() {
        val tty = tty(lines = 100)
        tty.view.drag(fromY = 600f, toY = 1200f)
        assertTrue(tty.pan > 0f)
        tty.view.sendTyped("l")
        assertEquals(0f, tty.pan, 0.5f)
    }

    /**
     * The keyboard is a resize, and a resize used to be answered by throwing the
     * page back onto the live screen: the history a reader had pulled up slid
     * off the top of the view every time a bar appeared. The rows already on
     * screen have to keep their place instead.
     */
    @Test
    fun readingHistoryHoldsItsPlaceThroughAResize() {
        val tty = tty(lines = 100)
        tty.sink.onChanged = { tty.view.onContentChanged() }
        tty.view.drag(fromY = 900f, toY = 1500f)
        val before = tty.anchorRow
        assertTrue("the page is reading history", tty.pan > 0f)

        tty.view.layout(0, 0, 1080, 1400)
        tty.resizeToView()

        assertEquals("the row at the top of the page never moved", before, tty.anchorRow)
        assertTrue("and the page is still in the history", tty.pan > 0f)
    }

    @Test
    fun aScreenThatGrowsBackHoldsThePageToo() {
        val tty = tty(lines = 100)
        tty.sink.onChanged = { tty.view.onContentChanged() }
        tty.view.drag(fromY = 900f, toY = 1500f)
        tty.view.layout(0, 0, 1080, 1400)
        tty.resizeToView()
        val before = tty.anchorRow

        tty.view.layout(0, 0, 1080, 1920)
        tty.resizeToView()

        assertEquals(before, tty.anchorRow)
    }

    /**
     * Holding the page is about a reader who pulled it up. Someone looking at
     * the prompt has no page to hold: a shorter screen simply takes its top rows
     * into the history, the way more output would.
     */
    @Test
    fun aReaderOnThePromptStaysOnThePrompt() {
        val tty = tty(lines = 100)
        tty.sink.onChanged = { tty.view.onContentChanged() }
        assertEquals("the page opens at the live screen", 0f, tty.pan, 0.5f)

        tty.view.layout(0, 0, 1080, 1400)
        tty.resizeToView()

        assertEquals("a resize does not pull the history down under it", 0f, tty.pan, 0.5f)
        assertFalse("nor does it report the page leaving the prompt", tty.atBottom.any { !it })
    }

    /**
     * The other half of the same complaint: a screen that gained rows put them
     * underneath its content, so after the keyboard closed the shell's line sat
     * part-way up the page with a band of nothing below it — read as the whole
     * page having scrolled itself back to the top.
     */
    @Test
    fun theShellsLineStaysTheBottomOfThePage() {
        val tty = tty(lines = 60, tail = "prompt")
        tty.sink.onChanged = { tty.view.onContentChanged() }
        assertEquals("prompt", tty.lastRowText)

        tty.view.layout(0, 0, 1080, 1400)
        tty.resizeToView()
        assertEquals("a shorter screen still ends on it", "prompt", tty.lastRowText)

        tty.view.layout(0, 0, 1080, 1920)
        tty.resizeToView()
        assertEquals("a taller one grows above it, not under it", "prompt", tty.lastRowText)
        assertEquals(0f, tty.pan, 0.5f)
    }

    /**
     * The row count is whole cells that fit, so a height that is not a multiple
     * of the font's line used to leave the leftover strip empty below the last
     * row — a blank band between the prompt and the keys. The rows must divide
     * the view exactly instead, and the count must not flap between tall and
     * short as a result.
     */
    @Test
    fun theGridFillsTheViewToItsLastPixel() {
        val tty = tty(lines = 60, tail = "prompt")
        tty.sink.onChanged = { tty.view.onContentChanged() }

        tty.view.layout(0, 0, 1080, 1919)
        tty.resizeToView()

        val rows = tty.emulator.rows
        assertEquals("the rows cover the view exactly", 1919f, rows * tty.cellHeight, 0.01f)

        tty.resizeToView()
        assertEquals("a second settled pass keeps the same row count", rows, tty.emulator.rows)
        assertEquals(1919f, tty.emulator.rows * tty.cellHeight, 0.01f)
        assertEquals("the prompt is still the bottom row", "prompt", tty.lastRowText)
    }

    /**
     * A flick up or down is a scroll, not a request to type; only a tap may
     * bring the IME up. The fast flick that ends inside the tap window used to
     * open the keyboard in the middle of scrolling.
     */
    @Test
    fun onlyATapAsksForTheKeyboard() {
        val tty = tty(lines = 100)
        var interactions = 0
        tty.view.onUserInteraction = { interactions++ }
        tty.view.drag(fromY = 600f, toY = 1200f)
        assertEquals("a drag is not a tap", 0, interactions)
        tty.view.tap(y = 900f)
        assertEquals("a tap still counts", 1, interactions)
    }

    @Test
    fun aProgramThatAskedForTheMouseGetsTheWheel() {
        val tty = tty(lines = 100, tail = "\u001b[?1000h")
        assertTrue(tty.emulator.mouseReporting())
        tty.view.drag(fromY = 1200f, toY = 600f)
        assertEquals("the page stays where the program put it", 0f, tty.pan, 0.5f)
        assertTrue("the drag arrived as a wheel", tty.sink.sent.isNotEmpty())
    }

    /**
     * A session attached mid-stream has no mode sequences left in its replay, so
     * the only witness that a full-screen program is up is the output itself: a
     * program that keeps parking the cursor to paint a UI. A drag over such a
     * session must reach the program as a wheel — before this it was spent on a
     * scrollback the program never left, and the view did not move at all.
     */
    @Test
    fun theFullScreenGuessSendsTheWheelItCannotPan() {
        val tty = tty(lines = 100, tail = "\u001b[5;10H\u001b[10;20H\u001b[15;5H")
        assertTrue(tty.emulator.fullScreenDetected)
        assertFalse(tty.emulator.mouseReporting())
        assertFalse(tty.emulator.alternateScreen)
        assertFalse("a painting program is not panned by the reader", tty.emulator.pansLocalHistory())
        tty.view.drag(fromY = 600f, toY = 1200f)
        assertTrue(
            "the wheel reaches the program that paints the screen",
            tty.sink.sent.contains("\u001b[<64;"),
        )
    }

    /**
     * A wheel that only turns when the finger leaves is a page that jumps, and a
     * message per frame is a queue the page works through long after the finger
     * has stopped. The notches therefore ride out a few messages, and whatever is
     * still held when the finger leaves goes out with it.
     */
    @Test
    fun theWheelTurnsWhileTheFingerMovesAndFlushesOnRelease() {
        val tty = tty(lines = 100, tail = "\u001b[5;10H\u001b[10;20H\u001b[15;5H")
        val down = 1_000L
        tty.view.dispatchTouchEvent(
            MotionEvent.obtain(down, down, MotionEvent.ACTION_DOWN, 540f, 600f, 0),
        )
        for (i in 1..10) {
            tty.view.dispatchTouchEvent(
                MotionEvent.obtain(
                    down, down + i * 16L, MotionEvent.ACTION_MOVE, 540f, 600f + i * 80f, 0,
                ),
            )
        }
        val rows = 800f / tty.cellHeight
        val during = tty.sink.writes
        assertTrue("the page moves while the finger is down", during >= 1)
        assertTrue("and no faster than the tunnel can paint it ($during sends)", during <= 3)
        tty.view.dispatchTouchEvent(
            MotionEvent.obtain(down, down + 200L, MotionEvent.ACTION_UP, 540f, 1400f, 0),
        )
        val total = Regex("\\u001b\\[<64;").findAll(tty.sink.sent).count()
        assertTrue(
            "the whole drag arrives, less the fraction of a notch it ends on ($total)",
            total >= (rows / 2).toInt() - 1 && total <= (rows / 2).toInt(),
        )
        assertFalse("a drag is not a page turn", tty.sink.sent.contains("\u001b[5~"))
    }

    @Test
    fun aTapIsStillAClickForAGuessedMouseProgram() {
        val tty = tty(lines = 100, tail = "\u001b[5;10H\u001b[10;20H\u001b[15;5H")
        tty.view.tap(y = 900f)
        assertTrue("a guessed program still sees the click", tty.sink.sent.contains("\u001b[<"))
    }

    /**
     * A multiplexer's pane is handed to the client at attach, so the scrollback
     * here is the pane's own — two rows of it is two rows the reader can reach.
     * It used to take a full screen before the page would move, and below that
     * the drag went out as wheel bytes for someone else to page.
     */
    @Test
    fun twoRowsOfHistoryAreStillWorthADrag() {
        val tty = tty(lines = 60)
        val history = tty.emulator.buffer.scrollback.size
        assertTrue(
            "less history than the screen holds ($history of ${tty.emulator.rows} rows)",
            history in 1 until tty.emulator.rows,
        )
        tty.view.drag(fromY = 600f, toY = 1200f)
        assertTrue("the page moves over what it holds", tty.pan > 0f)
        assertEquals("and nothing is sent to the shell to do it", 0, tty.sink.sent.length)
    }

    /**
     * A prompt that has not scrolled yet has nothing to show, and the drag that
     * used to ask a multiplexer for it would leave its bytes in the line a reader
     * is typing into.
     */
    @Test
    fun aPromptWithNoHistoryKeepsItsBytesToItself() {
        val tty = tty(lines = 5)
        assertEquals(0, tty.emulator.buffer.scrollback.size)
        tty.view.drag(fromY = 600f, toY = 1200f)
        assertEquals(0f, tty.pan, 0.5f)
        assertEquals("no wheel bytes reach a plain prompt", 0, tty.sink.sent.length)
    }

    /**
     * The engine answers an attach with the pane's own history, and that frame
     * opens with a reset — which empties the scrollback the page offset is
     * measured against, so the reader was thrown back onto the live screen by the
     * very bytes that were meant to give them more to read. What the page is
     * holding has to be the line, not its number: tmux re-wraps at the size the
     * pane has now.
     */
    @Test
    fun aReplayThatRewrapsTheHistoryKeepsThePage() {
        val tty = tty(lines = 100)
        tty.sink.onChanged = { tty.view.onContentChanged() }
        tty.view.drag(fromY = 900f, toY = 1500f)
        val reading = tty.topRowText
        assertTrue("the page is reading history", tty.pan > 0f)

        tty.feed("\u001bc")
        assertEquals("and the reset takes the page with it", 0, tty.emulator.buffer.scrollback.size)
        for (i in 1..100) tty.feed("line $i of the history\r\n")

        assertEquals("the same line is back at the top of the view", reading, tty.topRowText)
        assertTrue("and the page is still pulled up off the prompt", tty.pan > 0f)
    }

    /**
     * How long the reader had been looking at the page is not the question; the
     * rebuild refilling it is. Measuring the retry from the drag meant that a
     * page pulled up and then read for a couple of seconds was already out of
     * time when the next replay arrived, so it went back to the prompt — the
     * complaint, for anyone who reads before the engine moves.
     */
    @Test
    fun aPageReadForAWhileIsStillHeldWhenThePaneComesBack() {
        val tty = tty(lines = 100)
        tty.sink.onChanged = { tty.view.onContentChanged() }
        tty.view.drag(fromY = 900f, toY = 1500f)
        val reading = tty.topRowText
        assertTrue("the page is reading history", tty.pan > 0f)

        // Two minutes of reading, and nothing but the reader's own stillness.
        TerminalView::class.java.getDeclaredField("anchorDeadline")
            .apply { isAccessible = true }
            .setLong(tty.view, android.os.SystemClock.uptimeMillis() - 120_000)

        tty.feed("\u001bc")
        for (i in 1..100) tty.feed("line $i of the history\r\n")

        assertEquals("the rebuild starts its own clock, not the drag's", reading, tty.topRowText)
    }

    /**
     * Both halves of the complaint in one: the screen changes size, the grid is
     * re-derived, and the pane answers with a replay at the new width. The resize
     * alone used to hold, the replay alone used to hold, and the pair together is
     * what a rotation actually sends.
     */
    @Test
    fun aResizeAndTheReplayThatFollowsKeepThePage() {
        val tty = tty(lines = 120, tail = "prompt")
        tty.sink.onChanged = { tty.view.onContentChanged() }
        tty.view.drag(fromY = 900f, toY = 1500f)
        val reading = tty.topRowText

        tty.view.layout(0, 0, 1080, 1400)
        tty.resizeToView()
        tty.view.layout(0, 0, 1080, 1920)
        tty.resizeToView()

        tty.feed("\u001bc")
        for (i in 1..120) tty.feed("line $i of the history\r\n")
        tty.feed("prompt")

        assertEquals("the line the reader was on survived both", reading, tty.topRowText)
        assertTrue("and the page never fell back to the prompt", tty.pan > 0f)
    }


}

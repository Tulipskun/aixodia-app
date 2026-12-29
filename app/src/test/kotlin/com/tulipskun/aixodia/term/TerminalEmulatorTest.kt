package com.tulipskun.aixodia.term

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Captures what the emulator sends back and counts redraws. */
private class RecordingOutput : TerminalOutput {
    val responses = StringBuilder()
    var redraws = 0
    var title = ""
    var clipboard: String? = null

    override fun write(bytes: ByteArray) {
        responses.append(String(bytes, Charsets.UTF_8))
    }

    override fun onScreenChanged() {
        redraws++
    }

    override fun onTitleChanged(title: String) {
        this.title = title
    }

    override fun onClipboard(text: String) {
        clipboard = text
    }
}

class TerminalEmulatorTest {

    private fun emulator(cols: Int = 20, rows: Int = 5): Pair<TerminalEmulator, RecordingOutput> {
        val out = RecordingOutput()
        return TerminalEmulator(cols, rows, out) to out
    }

    private fun TerminalEmulator.send(s: String) = write(s.toByteArray(Charsets.UTF_8))

    private fun TerminalEmulator.textAt(row: Int, col: Int): String {
        val cp = buffer.lines[row].chars[col]
        return if (cp == 0) "" else String(Character.toChars(cp))
    }

    @Test
    fun plainTextAdvancesTheCursor() {
        val (term, _) = emulator()
        term.send("hello")
        assertEquals("h", term.textAt(0, 0))
        assertEquals("o", term.textAt(0, 4))
        assertEquals(5, term.buffer.cursorCol)
        assertEquals(0, term.buffer.cursorRow)
    }

    @Test
    fun carriageReturnAndLineFeed() {
        val (term, _) = emulator()
        term.send("one\r\n")
        assertEquals(0, term.buffer.cursorCol)
        assertEquals(1, term.buffer.cursorRow)
    }

    @Test
    fun cursorPositionIsOneBased() {
        val (term, _) = emulator()
        term.send("\u001b[3;5H")
        assertEquals(4, term.buffer.cursorCol)
        assertEquals(2, term.buffer.cursorRow)
    }

    @Test
    fun eraseToEndOfLineBlanksTheTail() {
        val (term, _) = emulator()
        term.send("abcdef")
        term.send("\u001b[3G") // column 3
        term.send("\u001b[K")  // erase from the cursor (inclusive) to the end
        assertEquals("b", term.textAt(0, 1))
        assertEquals(" ", term.textAt(0, 2))
        assertEquals(" ", term.textAt(0, 5))
    }

    @Test
    fun sgrStoresResolvedColours() {
        val (term, _) = emulator()
        term.send("\u001b[31;44mX")
        val line = term.buffer.lines[0]
        assertEquals(TerminalColors.indexed(1), line.fg[0])
        assertEquals(TerminalColors.indexed(4), line.bg[0])
    }

    @Test
    fun trueColourSgr() {
        val (term, _) = emulator()
        term.send("\u001b[38;2;10;20;30mX")
        assertEquals(TerminalColors.rgb(10, 20, 30), term.buffer.lines[0].fg[0])
    }

    @Test
    fun thinAndWideGlyphsOccupyTheRightCells() {
        val (term, _) = emulator()
        term.send("a\u4e2db") // a, CJK '中' (wide), b
        val line = term.buffer.lines[0]
        assertEquals("a", term.textAt(0, 0))
        assertEquals(2, line.width[1].toInt())
        assertEquals(0, line.chars[2])      // continuation cell
        assertEquals("b", term.textAt(0, 3))
    }

    @Test
    fun combiningMarkJoinsThePreviousCell() {
        val (term, _) = emulator()
        // 'ก' U+0E01 followed by the combining vowel 'ั' U+0E31.
        term.send("\u0E01\u0E31")
        val line = term.buffer.lines[0]
        assertEquals(0x0E01, line.chars[0])
        assertEquals("\u0E31", line.combiningAt(0)?.toString())
        // The mark must not have moved the cursor.
        assertEquals(1, term.buffer.cursorCol)
    }

    @Test
    fun scrollingToTheBottomKeepsHistory() {
        val (term, _) = emulator(rows = 3)
        term.send("a\r\nb\r\nc\r\nd")
        assertEquals(1, term.buffer.scrollback.size)
        val oldest = term.buffer.scrollback.first()
        assertEquals('a'.code, oldest.chars[0])
    }

    @Test
    fun resizingWidensScrollbackRowsToo() {
        val (term, _) = emulator(cols = 10, rows = 3)
        term.send("a\r\nb\r\nc\r\nd")
        val oldest = term.buffer.scrollback.first()
        assertEquals(10, oldest.columns)
        term.resize(30, 3)
        // History is painted now, so it has to follow the live grid's width.
        assertEquals(30, oldest.columns)
        assertEquals('a'.code, oldest.chars[0])
    }

    @Test
    fun alternateScreenHidesThenRestoresTheNormalScreen() {
        val (term, _) = emulator()
        term.send("normal")
        val normalScreen = term.buffer
        term.send("\u001b[?1049h")
        assertTrue(term.buffer !== normalScreen) // switched to the alt screen
        assertEquals(" ", term.textAt(0, 0))     // which starts blank
        term.send("alt")
        assertEquals("a", term.textAt(0, 0))
        term.send("\u001b[?1049l")
        assertTrue(term.buffer === normalScreen) // normal screen is back
        assertEquals("n", term.textAt(0, 0))
    }

    @Test
    fun oscSetsTheTitle() {
        val (term, out) = emulator()
        term.send("\u001b]0;my shell\u0007")
        assertEquals("my shell", out.title)
        assertEquals("my shell", term.title)
    }

    @Test
    fun deviceStatusReportAnswersTheCursorPosition() {
        val (term, out) = emulator()
        term.send("\u001b[2;3H")
        term.send("\u001b[6n")
        assertEquals("\u001b[2;3R", out.responses.toString())
    }

    /**
     * The keyboard is the resize an Android terminal lives through, and it goes
     * both ways. A screen that has scrolled lines off takes them back from the
     * history when it grows, so the line the shell is writing on stays where the
     * reader left it.
     */
    @Test
    fun aTallerScreenKeepsThePromptOnTheBottomRow() {
        val (term, _) = emulator(cols = 10, rows = 3)
        term.send("one\r\ntwo\r\nthree")
        term.resize(10, 6)
        assertEquals(6, term.buffer.lines.size)
        assertEquals("o", term.textAt(0, 0))
        assertEquals("t", term.textAt(1, 0))
        assertEquals("t", term.textAt(2, 0))
        assertEquals("nothing was scrolled off, so the space is below", " ", term.textAt(5, 0))
        assertEquals("the shell's line did not move", 2, term.buffer.cursorRow)
    }

    @Test
    fun aTallerScreenBringsTheHistoryBackDown() {
        val (term, _) = emulator(cols = 10, rows = 3)
        term.send("a\r\nb\r\nc\r\nd\r\ne")
        assertEquals(2, term.buffer.scrollback.size)
        term.resize(10, 5)
        assertEquals("the rows came back off the history, not out of nowhere", 0, term.buffer.scrollback.size)
        assertEquals("a", term.textAt(0, 0))
        assertEquals("e", term.textAt(4, 0))
        assertEquals(4, term.buffer.cursorRow)
    }

    @Test
    fun aShorterScreenLosesItsTopRowToTheHistory() {
        val (term, _) = emulator(cols = 10, rows = 5)
        term.send("a\r\nb\r\nc\r\nd\r\ne")
        term.resize(10, 3)
        assertEquals(2, term.buffer.scrollback.size)
        assertEquals("c", term.textAt(0, 0))
        assertEquals("e", term.textAt(2, 0))
        assertEquals("the line the shell is on is still under the cursor", 2, term.buffer.cursorRow)
        // The same screen again, row for row: a keyboard closing is the mirror of
        // a keyboard opening, not a fresh layout.
        term.resize(10, 5)
        assertEquals(0, term.buffer.scrollback.size)
        assertEquals("a", term.textAt(0, 0))
        assertEquals("e", term.textAt(4, 0))
        assertEquals(4, term.buffer.cursorRow)
    }

    /**
     * A full-screen program owns its canvas and repaints it from the top-left
     * corner the moment the size lands, so the alternate screen keeps growing
     * downward and stays out of a history it does not have.
     */
    @Test
    fun theAlternateScreenKeepsItsOwnAnchor() {
        val (term, _) = emulator(cols = 10, rows = 3)
        term.send("\u001b[?1049h")
        term.send("top")
        term.resize(10, 5)
        assertEquals("t", term.textAt(0, 0))
        assertEquals(" ", term.textAt(4, 0))
        assertEquals(0, term.buffer.cursorRow)
    }

    /**
     * A prompt behind a multiplexer keeps its history there and not here — until
     * the pane is handed over: the engine replays whatever the multiplexer holds
     * when a client attaches, so the rows above the screen arrive in this
     * scrollback and belong to the drag from the first one. Waiting for a full
     * screen of our own made the oldest lines unreachable and every drag a
     * round trip to something that paints on its own clock.
     */
    @Test
    fun aScreenThatNeverScrolledHasNoLocalHistoryToPan() {
        val (term, _) = emulator(cols = 10, rows = 3)
        term.send("one\r\ntwo\r\nthree")
        assertFalse(term.pansLocalHistory())
        term.send("\r\nfour")
        assertTrue("one line off the top is one line the reader can pull up", term.pansLocalHistory())
    }

    @Test
    fun aProgramThatPaintsTheScreenKeepsTheDragOffOurHistory() {
        val (term, _) = emulator(cols = 10, rows = 3)
        term.send("a\r\nb\r\nc\r\nd\r\ne")
        assertTrue(term.pansLocalHistory())
        // The mode sequences are gone with a rotated-out replay, but the painting
        // is still on the wire: a program that keeps placing the cursor is a TUI,
        // and a drag over it must page the program, not our stale rows.
        term.send("\u001b[5;1H\u001b[5;2H\u001b[5;3H")
        assertFalse(term.pansLocalHistory())
    }

    @Test
    fun aProgramThatTakesTheMouseOrTheScreenKeepsTheDragOffOurHistory() {
        val (term, _) = emulator(cols = 10, rows = 3)
        term.send("a\r\nb\r\nc\r\nd\r\ne\r\nf")
        assertTrue(term.pansLocalHistory())
        term.send("\u001b[?1000h")
        assertFalse("the program wants the wheel itself", term.pansLocalHistory())
        term.send("\u001b[?1000l")
        term.send("\u001b[?1049h")
        assertFalse("the alternate screen has no history of ours", term.pansLocalHistory())
    }

    @Test
    fun resizeChangesGeometry() {
        val (term, _) = emulator(10, 3)
        term.resize(30, 8)
        assertEquals(30, term.columns)
        assertEquals(8, term.rows)
        assertEquals(8, term.buffer.lines.size)
        // The buffer's own geometry has to follow: drawing and the CSI
        // operations read buffer.columns/rows, and a stale pair after a
        // keyboard resize was why the page stopped at the old height.
        assertEquals(30, term.buffer.columns)
        assertEquals(8, term.buffer.rows)
        // A full-screen clear must reach the rows that were just added.
        term.send("top\r\n\u001b[H\u001b[2J")
        assertEquals(" ", term.textAt(7, 0))
        assertEquals(30, term.buffer.lines[7].columns)
    }

    @Test
    fun mouseReportFollowsTheMode() {
        val (term, _) = emulator()
        assertEquals(null, term.mouseReport(0, 3, 4, release = false))
        term.send("\u001b[?1000h\u001b[?1006h")
        assertEquals(
            "\u001b[<0;4;5M",
            term.mouseReport(0, 3, 4, release = false)!!.toString(Charsets.US_ASCII),
        )
    }

    @Test
    fun wheelReportsGoToTheProgram() {
        val (term, _) = emulator()
        term.send("\u001b[?1000h\u001b[?1006h")
        assertEquals(
            "\u001b[<64;4;5M",
            term.mouseReport(64, 3, 4, release = false)!!.toString(Charsets.US_ASCII),
        )
        assertEquals(
            "\u001b[<65;4;5M",
            term.mouseReport(65, 3, 4, release = false)!!.toString(Charsets.US_ASCII),
        )
    }

    @Test
    fun alternateScreenFlagTracksTheSwitch() {
        val (term, _) = emulator()
        assertFalse(term.alternateScreen)
        term.send("\u001b[?1049h")
        assertTrue(term.alternateScreen)
        term.send("\u001b[?1049l")
        assertFalse(term.alternateScreen)
    }

    @Test
    fun fullScreenIsDetectedFromAbsoluteCursorMoves() {
        val (term, _) = emulator()
        // A prompt may park the cursor once; three moves down the screen is a
        // program drawing a UI.
        term.send("\u001b[1;1H")
        assertFalse(term.fullScreenDetected)
        term.send("\u001b[5;1H\u001b[6;1H\u001b[7;1H")
        assertTrue(term.fullScreenDetected)
    }

    @Test
    fun alternateScreenCountsAsFullScreen() {
        val (term, _) = emulator()
        term.send("\u001b[?1049h")
        assertTrue(term.fullScreenDetected)
    }

    @Test
    fun plainPromptsDoNotAccumulateIntoTheFullScreenGuess() {
        val (term, _) = emulator()
        // Three ordinary shell prompts, each parking the cursor once. They must
        // not add up to a TUI, or a drag at the prompt sends mouse bytes to bash.
        repeat(8) {
            term.send("\u001b[2;1Hroot@eta:~# ")
            term.send("\r\n")
        }
        assertFalse(term.fullScreenDetected)
        // With ordinary history above the prompt, a drag pans locally again
        // instead of sending SGR wheel reports into the shell.
        term.send("one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix")
        assertTrue(term.pansLocalHistory())
    }

    @Test
    fun modesSurviveAReattach() {
        // What a fresh emulator gets when the engine replays the tail of a
        // session that started long ago.
        val saved = TerminalModes(
            mouseTracking = 4,
            mouseSgr = true,
            alternate = true,
            applicationCursorKeys = true,
            bracketedPaste = true,
            cursorVisible = false,
            fullScreen = true,
        )
        val (term, _) = emulator()
        term.applyModes(saved)
        assertTrue(term.mouseReporting())
        assertTrue(term.alternateScreen)
        assertTrue(term.fullScreenDetected)
        assertFalse(term.cursorVisible)
        assertEquals(saved, term.snapshotModes())
        // And a wheel is still a wheel.
        assertEquals(
            "\u001b[<65;4;5M",
            term.mouseReport(65, 3, 4, release = false)!!.toString(Charsets.US_ASCII),
        )
    }

    @Test
    fun wheelCanBeEncodedWithoutTheMouseMode() {
        val (term, _) = emulator()
        // No ?1000h was seen (the session was attached mid-stream), but a
        // full-screen program speaks SGR and understands this.
        assertEquals(
            "\u001b[<64;1;1M",
            term.sgrReport(64, 0, 0, release = false).toString(Charsets.US_ASCII),
        )
        assertEquals(
            "\u001b[<0;2;3m",
            term.sgrReport(0, 1, 2, release = true).toString(Charsets.US_ASCII),
        )
    }

    @Test
    fun deviceAttributeQueriesGetTheReportTheyAskedFor() {
        val (term, out) = emulator()

        // DA1 (CSI c) asks what kind of terminal this is.
        term.send("\u001b[c")
        assertEquals("\u001b[?1;2c", out.responses.toString())

        // DA2 (CSI > c) asks a different question and needs a secondary DA
        // report. Sending the DA1 answer makes tmux treat it as input for the
        // pane, which shows up as digits typed at a prompt.
        out.responses.setLength(0)
        term.send("\u001b[>c")
        assertEquals("\u001b[>0;276;0c", out.responses.toString())
    }

    @Test
    fun cursorStatusReportsTheCursorPosition() {
        val (term, out) = emulator()
        term.send("\u001b[3;5H\u001b[6n")
        assertEquals("\u001b[3;5R", out.responses.toString())
    }

    @Test
    fun findsTextInScrollbackAndTheLivePage() {
        val (term, _) = emulator(cols = 20, rows = 3)
        term.send("alpha\r\nbeta\r\ngamma\r\nALPHA\r\nomega")
        val matches = term.findMatches("alpha")
        assertEquals(2, matches.size)
        assertEquals(0, matches[0].row)
        assertEquals(3, matches[1].row)
    }

    @Test
    fun findsShellPromptsAcrossThePage() {
        val (term, _) = emulator(cols = 20, rows = 4)
        term.send("root@eta:~# \r\nls\r\nroot@eta:~# ")
        val prompts = term.findPrompts()
        assertEquals(2, prompts.size)
        assertEquals(0, prompts[0].row)
        assertEquals(2, prompts[1].row)
    }

    @Test
    fun resetClearsEverything() {
        val (term, out) = emulator()
        term.send("junk\u001b[?1000h\u001b[31m")
        val redrawsBefore = out.redraws
        // The engine prefixes every attach replay with RIS, so the screen must
        // both clear and ask to be redrawn: a cleared buffer the view never
        // hears about still shows the old pixels.
        term.send("\u001bc")
        assertEquals(" ", term.textAt(0, 0))
        assertFalse(term.mouseReporting())
        assertEquals(TerminalColors.DEFAULT_FG, term.buffer.lines[0].fg[0])
        assertTrue(out.redraws > redrawsBefore)
    }
    /**
     * A reattach replays the whole screen: ESC c first, then the prompt. The
     * reset has to wipe what the previous connection left, or the reader sees
     * the old prompt above the new one.
     */
    @Test
    fun a_reset_clears_the_screen_the_previous_connection_left() {
        val (em, _) = emulator()
        em.send("old prompt$ ")
        em.send("\u001bc")
        em.send("new prompt$ ")
        // text() drops trailing blanks, so the space the shell left after $ is gone.
        assertEquals("new prompt$", em.buffer.lines[0].text())
    }

    /** The reset also drops the history above the screen. */
    @Test
    fun a_reset_clears_the_scrollback() {
        val (em, _) = emulator(rows = 3)
        repeat(6) { em.send("line$it\r\n") }
        assertTrue("history should have rows before the reset", em.buffer.scrollback.isNotEmpty())
        em.send("\u001bc")
        assertTrue("scrollback must be empty after ESC c", em.buffer.scrollback.isEmpty())
    }

    /**
     * Opening the keyboard shortens the page and closing it lengthens it again.
     * The screen must come back exactly as it was: a shell that repaints its
     * prompt over the moved cursor, or rows that survive on both sides of the
     * resize, is what makes the prompt appear twice.
     */
    @Test
    fun the_keyboard_coming_and_going_leaves_one_prompt() {
        val (em, _) = emulator(cols = 40, rows = 12)
        em.send("\u001bc")
        em.send("root@host:~# ")
        assertEquals("root@host:~#", em.buffer.lines[0].text())

        // Keyboard opens: fewer rows.
        em.resize(40, 8)
        // Keyboard closes: the page grows again.
        em.resize(40, 12)

        assertEquals("root@host:~#", em.buffer.lines[0].text())
        assertEquals("no history should have accumulated", 0, em.buffer.scrollback.size)
        // The cursor is the line the shell will write its prompt on. Leaving it
        // down the page is what puts a second prompt halfway down the screen.
        assertEquals("cursor must be back on the prompt line", 0, em.buffer.cursorRow)
    }

    /**
     * The real keyboard case has output between the two resizes: SIGWINCH makes
     * the shell repaint its prompt on the short page. When the keyboard closes,
     * the old prompt must not be pulled back out of the scrollback next to the
     * new one. This is the gap the plain round-trip test above leaves open.
     */
    @Test
    fun aShellRepaintBetweenShrinkAndGrowLeavesOnePrompt() {
        val (em, _) = emulator(cols = 40, rows = 12)
        em.send("\u001bc")
        em.send("root@host:~# ")

        em.resize(40, 8)
        // The shell got SIGWINCH and repainted its prompt in place.
        em.send("\rroot@host:~# ")
        // Keyboard closes: the page grows again.
        em.resize(40, 12)

        val allRows = em.buffer.scrollback.map { it.text() } + em.buffer.lines.map { it.text() }
        assertEquals(
            "one prompt across the whole page, not an old copy next to a new one: $allRows",
            1,
            allRows.count { it == "root@host:~#" },
        )
        assertEquals("no history should have accumulated", 0, em.buffer.scrollback.size)
    }

    /**
     * The device case: the screen is full, the prompt is on the bottom row,
     * and the keyboard takes four rows. Those four rows are real output
     * pushed into history, not copies of the prompt — the shell repainting
     * its prompt after SIGWINCH must not delete them. Closing the keyboard
     * has to hand back the exact page that was there before it opened.
     */
    @Test
    fun aFullScreenSurvivesTheKeyboardRoundTrip() {
        val (em, _) = emulator(cols = 40, rows = 12)
        for (i in 1..11) em.send("line $i\r\n")
        em.send("root@host:~# ")
        val before = em.buffer.lines.map { it.text() }
        assertEquals(11, em.buffer.cursorRow)

        em.resize(40, 8)
        // SIGWINCH: the shell repaints its prompt on the short page.
        em.send("\rroot@host:~# ")
        em.resize(40, 12)

        assertEquals(
            "every line is back where it was, none eaten by the repaint",
            before,
            em.buffer.lines.map { it.text() },
        )
        assertEquals("no history should have accumulated", 0, em.buffer.scrollback.size)
        assertEquals("cursor back on the prompt line", 11, em.buffer.cursorRow)
    }

    /**
     * The coloured prompt in the screenshot loses its colour because the row
     * that survives the round-trip is the stale one, not the freshly repainted
     * one. The surviving prompt must keep the colour the shell painted it with.
     */
    @Test
    fun sgrColourSurvivesKeyboardRoundTrip() {
        val (em, _) = emulator(cols = 40, rows = 12)
        em.send("\u001bc")
        em.send("\u001b[32m/root >\u001b[0m ")

        em.resize(40, 8)
        em.send("\r\u001b[32m/root >\u001b[0m ")
        em.resize(40, 12)

        val prompts = em.buffer.lines.filter { it.text() == "/root >" }
        assertEquals("exactly one prompt", 1, prompts.size)
        val green = em.buffer.lines[0].chars.indices
            .filter { em.buffer.lines[0].chars[it] != 0 && em.buffer.lines[0].chars[it] != 32 }
            .map { em.buffer.lines[0].fg[it] }
            .toSet()
        assertEquals(
            "the prompt keeps its green SGR colour",
            setOf(TerminalColors.indexed(2)),
            green,
        )
    }

    @Test
    fun partialScreenShrinkDropsBlanksBelowCursorNotOutputAbove() {
        val (em, _) = emulator(cols = 40, rows = 12)
        em.send("one\r\ntwo\r\nroot@host:~# ")
        val before = em.buffer.lines.map { it.text() }
        em.resize(40, 8)
        assertEquals("output and prompt stay put while keyboard is up",
            before.take(8), em.buffer.lines.map { it.text() })
        assertEquals(2, em.buffer.cursorRow)
        assertEquals(0, em.buffer.scrollback.size)
        em.send("\r\u001b[Kroot@host:~# ")
        em.resize(40, 12)
        assertEquals(before, em.buffer.lines.map { it.text() })
        assertEquals(0, em.buffer.scrollback.size)
    }

    @Test
    fun promptNearBottomWithBlanksBelowSurvivesRoundTrip() {
        val (em, _) = emulator(cols = 40, rows = 12)
        for (i in 1..7) em.send("line $i\r\n")
        em.send("root@host:~# ")
        val before = em.buffer.lines.map { it.text() }
        em.resize(40, 8)
        assertEquals(before.take(8), em.buffer.lines.map { it.text() })
        em.send("\rroot@host:~# ")
        em.resize(40, 12)
        assertEquals(before, em.buffer.lines.map { it.text() })
        assertEquals(0, em.buffer.scrollback.size)
        assertEquals(7, em.buffer.cursorRow)
    }

    @Test
    fun wrappedPromptSurvivesRoundTrip() {
        val (em, _) = emulator(cols = 20, rows = 12)
        em.send("out\r\n")
        em.send("root@very-long-hostname:~# echo hello")
        val before = em.buffer.lines.map { it.text() }
        em.resize(20, 8)
        assertEquals(before.take(8), em.buffer.lines.map { it.text() })
        // readline redraw: up to prompt start, clear, repaint both rows
        em.send("\r\u001b[1A\u001b[K" + before[1])
        em.send("\r\n\u001b[K" + before[2])
        em.resize(20, 12)
        assertEquals(before, em.buffer.lines.map { it.text() })
        assertEquals(0, em.buffer.scrollback.size)
    }

    @Test
    fun rapidResizesAndGrowThenShrinkKeepPage() {
        val (em, _) = emulator(cols = 40, rows = 12)
        for (i in 1..11) em.send("line $i\r\n")
        em.send("root@host:~# ")
        val before = em.buffer.lines.map { it.text() }
        em.resize(40, 8); em.resize(40, 6); em.resize(40, 10)
        em.send("\rroot@host:~# ")
        em.resize(40, 12)
        assertEquals(before, em.buffer.lines.map { it.text() })
        assertEquals(0, em.buffer.scrollback.size)
        // grow then shrink again (keyboard bounce), repaint late
        em.resize(40, 8)
        em.resize(40, 12)
        em.send("\rroot@host:~# ")
        assertEquals(before, em.buffer.lines.map { it.text() })
        assertEquals(0, em.buffer.scrollback.size)
    }

    @Test
    fun historyIsNotPulledDownOnGrowOfPartialScreen() {
        val (em, _) = emulator(cols = 40, rows = 12)
        for (i in 1..20) em.send("old $i\r\n")
        em.send("\u001b[H\u001b[2Jroot@host:~# ")
        val history = em.buffer.scrollback.size
        em.resize(40, 8)
        em.resize(40, 12)
        assertEquals("prompt stays at top", "root@host:~#", em.buffer.lines[0].text())
        assertEquals(history, em.buffer.scrollback.size)
        assertEquals(0, em.buffer.cursorRow)
    }

    @Test
    fun alternateScreenResizeKeepsTopAnchor() {
        val (em, _) = emulator(cols = 40, rows = 12)
        em.send("shell\r\nroot@host:~# ")
        em.send("\u001b[?1049h")
        for (i in 1..11) em.send("app $i\r\n")
        em.send("app 12")
        em.resize(40, 8)
        // Cursor/status row survives the shrink before any repaint arrives.
        assertEquals("app 5", em.buffer.lines[0].text())
        assertEquals("app 12", em.buffer.lines[7].text())
        assertEquals(7, em.buffer.cursorRow)
        em.resize(40, 12)
        assertEquals("app 5", em.buffer.lines[0].text())
        em.send("\u001b[?1049l")
        assertEquals("shell", em.buffer.lines[0].text())
        assertEquals("root@host:~#", em.buffer.lines[1].text())
    }

    @Test
    fun promptStaysVisibleThroughKeyboardAnimationFrames() {
        // 12-row grid, 50px cells; keyboard takes the view 600 -> 200px
        // frame by frame while the grid waits for the settle.
        for (cursorRow in listOf(0, 2, 7, 11)) {
            for (height in 600 downTo 200 step 25) {
                val pan = terminalPanPx(0f, height, 12, 50f, cursorRow)
                val top = pan + cursorRow * 50f
                assertTrue("cursor row $cursorRow visible at height $height (top=$top)",
                    top >= 0f && top + 50f <= height)
            }
            // ...and back down as the keyboard closes over an 8-row grid.
            for (height in 200..600 step 25) {
                val row = minOf(cursorRow, 7)
                val pan = terminalPanPx(0f, height, 8, 50f, row)
                val top = pan + row * 50f
                assertTrue("cursor row $row visible at height $height (top=$top)",
                    top >= 0f && top + 50f <= height)
            }
        }
        // A partial page does not move at all until the keyboard reaches it.
        assertEquals(0f, terminalPanPx(0f, 400, 12, 50f, 2))
        assertEquals(0f, terminalPanPx(0f, 600, 8, 50f, 2))
        // A full page rides the keyboard edge both ways.
        assertEquals(-200f, terminalPanPx(0f, 400, 12, 50f, 11))
        assertEquals(200f, terminalPanPx(0f, 600, 8, 50f, 7))
    }
}

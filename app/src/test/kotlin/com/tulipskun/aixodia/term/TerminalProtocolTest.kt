package com.tulipskun.aixodia.term

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Base64

/** Captures replies, clipboard traffic and redraws for protocol tests. */
private class ProtocolOutput : TerminalOutput {
    val responses = StringBuilder()
    var redraws = 0
    var clipboard: String? = null
    var clipboardAnswer: String? = null
    var cwd = ""
    var notification = ""

    override fun write(bytes: ByteArray) {
        responses.append(String(bytes, Charsets.UTF_8))
    }

    override fun onScreenChanged() {
        redraws++
    }

    override fun onTitleChanged(title: String) = Unit

    override fun onClipboard(text: String) {
        clipboard = text
    }

    override fun onClipboardQuery(selection: String): String? = clipboardAnswer

    override fun onCwdChanged(path: String) {
        cwd = path
    }

    override fun onNotification(title: String, body: String) {
        notification = "$title:$body"
    }
}

class TerminalProtocolTest {

    private fun emulator(cols: Int = 20, rows: Int = 5): Pair<TerminalEmulator, ProtocolOutput> {
        val out = ProtocolOutput()
        return TerminalEmulator(cols, rows, out) to out
    }

    private fun TerminalEmulator.send(s: String) = write(s.toByteArray(Charsets.UTF_8))

    @Test
    fun decSpecialGraphicsDrawsBoxLines() {
        val (term, _) = emulator()
        // ESC ( 0 designates DEC graphics as G0; q/x/l/k are ─ │ ┌ ┐ there.
        term.send("\u001b(0lqk")
        term.send("\u001b(Bx") // back to ASCII: x stays x
        val line = term.buffer.lines[0]
        assertEquals(0x250C, line.chars[0])
        assertEquals(0x2500, line.chars[1])
        assertEquals(0x2510, line.chars[2])
        assertEquals('x'.code, line.chars[3])
    }

    @Test
    fun shiftOutInvokesTheG1GraphicsSet() {
        val (term, _) = emulator()
        term.send("\u001b)0") // G1 = DEC graphics
        term.send("\u000Eq") // SO: q is ─
        term.send("\u000Fq") // SI: q is q again
        val line = term.buffer.lines[0]
        assertEquals(0x2500, line.chars[0])
        assertEquals('q'.code, line.chars[1])
    }

    @Test
    fun kittyKeyboardPushIsNotACursorRestore() {
        val (term, out) = emulator()
        term.send("\u001b[3;5H")
        term.send("\u001b[>1u")
        assertEquals("cursor must not teleport", 4, term.buffer.cursorCol)
        assertEquals(2, term.buffer.cursorRow)
        assertEquals(1, term.kittyKeyboardFlags)
        term.send("\u001b[?u")
        assertEquals("\u001b[?1u", out.responses.toString())
        term.send("\u001b[<u")
        assertEquals(0, term.kittyKeyboardFlags)
    }

    @Test
    fun modifyOtherKeysIsNotSgr() {
        val (term, _) = emulator()
        term.send("\u001b[>4;2mX")
        assertEquals(2, term.modifyOtherKeys)
        val line = term.buffer.lines[0]
        assertEquals("no underline/dim from the negotiation", 0, line.flags[0].toInt())
    }

    @Test
    fun synchronizedOutputHoldsTheRedrawUntilTheFrameEnds() {
        val (term, out) = emulator()
        term.send("\u001b[?2026h")
        val before = out.redraws
        term.send("painting")
        assertEquals("no redraw mid-frame", before, out.redraws)
        term.send("\u001b[?2026l")
        assertTrue(out.redraws > before)
    }

    @Test
    fun decrqmReportsModeState() {
        val (term, out) = emulator()
        term.send("\u001b[?2026h")
        term.send("\u001b[?2026\$p")
        assertEquals("\u001b[?2026;1\$y", out.responses.toString())
        out.responses.setLength(0)
        term.send("\u001b[?9999\$p")
        assertEquals("\u001b[?9999;0\$y", out.responses.toString())
    }

    @Test
    fun eraseInDisplay3ClearsTheScrollback() {
        val (term, _) = emulator(rows = 3)
        term.send("a\r\nb\r\nc\r\nd")
        assertTrue(term.buffer.scrollback.isNotEmpty())
        term.send("\u001b[3J")
        assertTrue(term.buffer.scrollback.isEmpty())
    }

    @Test
    fun resetClearsBracketedPasteAndKittyFlags() {
        val (term, _) = emulator()
        term.send("\u001b[?2004h\u001b[>1u")
        assertTrue(term.bracketedPaste)
        term.send("\u001bc")
        assertFalse(term.bracketedPaste)
        assertEquals(0, term.kittyKeyboardFlags)
    }

    @Test
    fun softResetKeepsTheScreen() {
        val (term, _) = emulator()
        term.send("\u001b[31mred\u001b[?25l")
        assertFalse(term.cursorVisible)
        term.send("\u001b[!p")
        assertTrue(term.cursorVisible)
        assertEquals('r'.code, term.buffer.lines[0].chars[0])
    }

    @Test
    fun sgrColonUnderlineStyleAndColour() {
        val (term, _) = emulator()
        // Curly underline in a true-colour, the LSP diagnostic spelling.
        term.send("\u001b[4:3;58:2::255:0:0mX")
        val line = term.buffer.lines[0]
        assertEquals(3, line.underlineStyle[0].toInt())
        assertEquals(TerminalColors.rgb(255, 0, 0), line.underlineColor[0])
        assertTrue(line.flags[0].toInt() and TerminalAttr.ITALIC == 0)
    }

    @Test
    fun sgrColonTrueColour() {
        val (term, _) = emulator()
        term.send("\u001b[38:2::10:20:30mX")
        assertEquals(TerminalColors.rgb(10, 20, 30), term.buffer.lines[0].fg[0])
    }

    @Test
    fun osc8LinkSticksToItsCells() {
        val (term, _) = emulator()
        term.send("\u001b]8;;https://example.com\u001b\\click\u001b]8;;\u001b\\ plain")
        val line = term.buffer.lines[0]
        assertEquals("https://example.com", line.linkAt(0))
        assertEquals("https://example.com", line.linkAt(4))
        assertNull(line.linkAt(6))
    }

    @Test
    fun osc52QueryAnswersWithTheClipboard() {
        val (term, out) = emulator()
        out.clipboardAnswer = "hello"
        term.send("\u001b]52;c;?\u0007")
        val encoded = Base64.getEncoder().encodeToString("hello".toByteArray())
        assertEquals("\u001b]52;c;$encoded\u001b\\", out.responses.toString())
    }

    @Test
    fun osc52LargeYankIsNotTruncatedAt4k() {
        val (term, out) = emulator()
        val text = "x".repeat(20_000)
        val encoded = Base64.getEncoder().encodeToString(text.toByteArray())
        term.send("\u001b]52;c;$encoded\u0007")
        assertEquals(text, out.clipboard)
    }

    @Test
    fun osc11QueryReportsTheBackground() {
        val (term, out) = emulator()
        term.send("\u001b]11;?\u0007")
        assertTrue(out.responses.toString().startsWith("\u001b]11;rgb:"))
        out.responses.setLength(0)
        term.send("\u001b]11;rgb:ff/00/00\u0007")
        assertEquals(TerminalColors.rgb(255, 0, 0), term.dynamicBg)
        term.send("\u001b]11;?\u0007")
        assertEquals("\u001b]11;rgb:ffff/0000/0000\u001b\\", out.responses.toString())
    }

    @Test
    fun osc7ReportsTheWorkingDirectory() {
        val (term, out) = emulator()
        term.send("\u001b]7;file://host/home/user/my%20dir\u0007")
        assertEquals("/home/user/my dir", out.cwd)
        assertEquals("/home/user/my dir", term.cwd)
    }

    @Test
    fun osc133PromptMarksDrivePromptSearch() {
        val (term, _) = emulator(cols = 20, rows = 5)
        term.send("\u001b]133;A\u0007\$ ls\r\nfile\r\n\u001b]133;A\u0007\$ ")
        val prompts = term.findPrompts()
        assertEquals(2, prompts.size)
        assertEquals(0, prompts[0].row)
        assertEquals(2, prompts[1].row)
    }

    @Test
    fun xtwinopsReportsTextAreaInCells() {
        val (term, out) = emulator(cols = 20, rows = 5)
        term.send("\u001b[18t")
        assertEquals("\u001b[8;5;20t", out.responses.toString())
    }

    @Test
    fun mouseReportCarriesModifiers() {
        val (term, _) = emulator()
        term.send("\u001b[?1000h\u001b[?1006h")
        val report = term.mouseReport(0, 3, 4, release = false, mods = KeyMods(ctrl = true))
        assertEquals("\u001b[<16;4;5M", report!!.toString(Charsets.US_ASCII))
    }

    @Test
    fun kittyGraphicsQueryAnswersOk() {
        val (term, out) = emulator()
        term.send("\u001b_Gi=31,a=q,t=d,f=24;AAAA\u001b\\")
        assertEquals("\u001b_Gi=31;OK\u001b\\", out.responses.toString())
    }

    @Test
    fun kittyGraphicsTransmitAndPlaceMovesTheCursor() {
        val (term, out) = emulator(cols = 20, rows = 5)
        term.setCellPixels(10, 20)
        // 20x40 RGBA image: 2 cells wide, 2 rows tall at this cell size.
        val data = Base64.getEncoder().encodeToString(ByteArray(20 * 40 * 4) { 0x7F })
        term.send("\u001b_Ga=T,f=32,s=20,v=40,i=7;$data\u001b\\")
        assertEquals("\u001b_Gi=7;OK\u001b\\", out.responses.toString())
        assertEquals(1, term.graphics.placements.size)
        val placement = term.graphics.placements[0]
        assertEquals(2, placement.cols)
        assertEquals(2, placement.rows)
        assertEquals(2, term.buffer.cursorCol)
        assertEquals(1, term.buffer.cursorRow)
        // Delete by id frees the placement and, uppercase, the image.
        term.send("\u001b_Ga=d,d=I,i=7\u001b\\")
        assertTrue(term.graphics.placements.isEmpty())
        assertTrue(term.graphics.images.isEmpty())
    }

    @Test
    fun kittyGraphicsChunkedTransmissionAssembles() {
        val (term, out) = emulator(cols = 20, rows = 5)
        val data = Base64.getEncoder().encodeToString(ByteArray(4 * 4 * 4) { 1 })
        val half = data.length / 2
        term.send("\u001b_Ga=T,f=32,s=4,v=4,i=9,m=1;${data.substring(0, half)}\u001b\\")
        assertEquals("", out.responses.toString())
        term.send("\u001b_Gm=0;${data.substring(half)}\u001b\\")
        assertEquals("\u001b_Gi=9;OK\u001b\\", out.responses.toString())
        assertEquals(1, term.graphics.placements.size)
    }

    @Test
    fun sixelDecodesToPixels() {
        // Palette 1 = red; one column of six pixels, then a repeat of three.
        val image = Sixel.decode("#1;2;100;0;0#1~!3~")
        assertNotNull(image)
        assertEquals(4, image!!.width)
        assertEquals(6, image.height)
        assertEquals(0xFF.toByte(), image.rgba[0]) // red channel
        assertEquals(0xFF.toByte(), image.rgba[3]) // alpha
    }

    @Test
    fun selectionTextReadsTheWholePage() {
        val (term, _) = emulator(cols = 20, rows = 3)
        term.send("alpha\r\nbeta\r\ngamma\r\ndelta")
        val page = term.buffer.scrollback + term.buffer.lines
        val text = TerminalSelection.text(page, 0, 0, page.size - 1, 19)
        assertEquals("alpha\nbeta\ngamma\ndelta", text)
    }

    @Test
    fun kittyKeyEncodingDisambiguates() {
        val ctrlI = TerminalKeys.kitty('i'.code, KeyMods(ctrl = true), flags = 1)
        assertEquals("\u001b[105;5u", ctrlI)
        val shiftEnter = TerminalKeys.kitty('\r'.code, KeyMods(shift = true), flags = 1)
        assertEquals("\u001b[13;2u", shiftEnter)
        assertNull("plain typing stays legacy", TerminalKeys.kitty('a'.code, KeyMods.NONE, flags = 1))
        assertNull("no flags, no protocol", TerminalKeys.kitty('i'.code, KeyMods(ctrl = true), flags = 0))
    }

    @Test
    fun functionAndHomeKeysFollowApplicationMode() {
        assertEquals("\u001bOP", TerminalKeys.functionKey(1, KeyMods.NONE))
        assertEquals("\u001b[15~", TerminalKeys.functionKey(5, KeyMods.NONE))
        assertEquals("\u001bOH", TerminalKeys.home(KeyMods.NONE, application = true))
        assertEquals("\u001b[H", TerminalKeys.home(KeyMods.NONE, application = false))
    }
}

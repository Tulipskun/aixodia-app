package com.tulipskun.aixodia.data.remote

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Control messages shared with the Engine's terminal stream.
 */
class TerminalSocketTest {

    @Test
    fun readyFrameCarriesTheShellAndItsSize() {
        val ev = parseEvent(
            """{"type":"ready","shell":"/bin/bash","cwd":"/kaggle/working","cols":100,"rows":30}"""
        )
        assertEquals(TermEvent.Ready("/bin/bash", "/kaggle/working", 100, 30), ev)
    }

    @Test
    fun readyFrameCarriesTheShellPid() {
        val ev = parseEvent(
            """{"type":"ready","shell":"/bin/bash","cwd":"/root","cols":100,"rows":30,"id":"t-1","pid":4242}"""
        )
        assertEquals(TermEvent.Ready("/bin/bash", "/root", 100, 30, "t-1", 4242), ev)
    }

    @Test
    fun exitFrameCarriesTheCode() {
        assertEquals(TermEvent.Exit(3), parseEvent("""{"type":"exit","code":3}"""))
    }

    @Test
    fun errorFrameCarriesTheReason() {
        assertEquals(
            TermEvent.Failed("shell not found: /bin/zsh"),
            parseEvent("""{"type":"error","error":"shell not found: /bin/zsh"}"""),
        )
    }

    @Test
    fun unknownOrBrokenControlFramesAreIgnored() {
        // Ending a working shell over a frame we do not understand would be the
        // worst possible answer, so these all read as "nothing to do".
        assertNull(parseEvent(""))
        assertNull(parseEvent("not json"))
        assertNull(parseEvent("[]"))
        assertNull(parseEvent("""{"type":"pong"}"""))
    }

    @Test
    fun aSizeMeasuredDuringOpenIsResentOnceTheStreamIsUp() {
        // The view laid out while openTerminal() was in flight: the open frame
        // carried the old/default size, so the latest measurement must follow.
        assertEquals(100 to 40, sizeToResend(100 to 40, sentCols = 0, sentRows = 0))
        assertEquals(90 to 30, sizeToResend(90 to 30, sentCols = 80, sentRows = 24))
        // Nothing new to say when the open already carried this exact size.
        assertNull(sizeToResend(90 to 30, sentCols = 90, sentRows = 30))
        // A view that has not been measured yet must not force a bogus size.
        assertNull(sizeToResend(null, sentCols = 0, sentRows = 0))
        assertNull(sizeToResend(0 to 0, sentCols = 80, sentRows = 24))
    }

    @Test
    fun resizeFrameCarriesBothDimensions() {
        // The engine ignores a resize that names only one dimension, so both
        // keys have to be in this frame — it is the whole point of the frame.
        val json = resizeFrame(cols = 100, rows = 30)
        assertTrue(json, json.contains("\"type\":\"resize\""))
        assertTrue(json, json.contains("\"cols\":100"))
        assertTrue(json, json.contains("\"rows\":30"))
    }

    @Test
    fun anEngineAddressMovingIsWhatRebindsTheTerminal() {
        // The address the links were dialled under against the one now stored:
        // only a real change hangs them up. A trailing slash is the same
        // address, and a blank on either side is no move — discovery has not
        // answered, or nothing was bound yet.
        assertTrue(
            engineMoved(
                "https://host/engine-a",
                "https://host/engine-b",
            ),
        )
        assertTrue(
            engineMoved(
                "https://engine.aixodia.dpdns.org",
                "https://flat-clip.trycloudflare.com",
            ),
        )
        assertFalse(engineMoved("https://host/engine-a", "https://host/engine-a/"))
        assertFalse(engineMoved("", "https://host/engine-a"))
        assertFalse(engineMoved("https://host/engine-a", ""))
        assertFalse(engineMoved("", ""))
    }

    @Test
    fun aClosedTabTheEngineStillListsIsOwedAnotherClose() {
        // The engine restarting is exactly when a DELETE is lost; tmux keeps the
        // shell, the next list names it again, and only a retry removes it.
        val (done, owed) = TerminalSocket.splitClosed(
            listed = setOf("a", "b"),
            closed = setOf("b", "c"),
        )
        assertEquals(setOf("c"), done)
        assertEquals(listOf("b"), owed)
    }

    @Test
    fun aStaleListDoesNotCloseTheTabJustOpened() {
        // The 5s list poll started before the new shell existed, so its
        // answer lacks the new id. That absence must not close the tab.
        assertEquals(
            listOf("a", "b", "t-new"),
            keepLocalCreations(listed = listOf("a", "b"), localCreated = listOf("t-new")),
        )
        // Once listed, no duplicate; a pending blank id adds nothing.
        assertEquals(
            listOf("a", "t-new"),
            keepLocalCreations(listed = listOf("a", "t-new"), localCreated = listOf("t-new", "")),
        )
        // A shell that was not created here and is gone stays gone.
        assertEquals(
            listOf("a"),
            keepLocalCreations(listed = listOf("a"), localCreated = emptyList()),
        )
    }

    @Test
    fun aClosedTabTheEngineDroppedIsForgotten() {
        val (done, owed) = TerminalSocket.splitClosed(
            listed = setOf("a"),
            closed = setOf("b"),
        )
        assertEquals(setOf("b"), done)
        assertTrue(owed.isEmpty())
    }
}

package com.tulipskun.aixodia.data.remote

import android.content.Context
import android.content.SharedPreferences
import com.tulipskun.aixodia.data.model.AiOutput
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mockito.kotlin.any
import org.mockito.kotlin.eq
import org.mockito.kotlin.mock
import org.mockito.kotlin.whenever

class RunSocketStreamTest {
    @Test
    fun `events arrive live and a new room resumes from the last applied event`() = runBlocking {
        RoomTestServer().use { server ->
            val first = server.enqueueRoom()
            val second = server.enqueueRoom()
            server.withRunSocket { socket ->
                val frames = Channel<AiOutput>(Channel.UNLIMITED)
                val collector = launch(start = CoroutineStart.UNDISPATCHED) { socket.frames.collect { frames.send(it) } }
                try {
                    val events = first.followRemembered(socket)
                    first.headers(events, 200)
                    val partial = event(7, "assistant", """{"text":"partial"}""")
                    first.packet(events, RoomKind.DATA, partial.take(21))
                    first.packet(events, RoomKind.DATA, partial.drop(21))
                    assertEquals("partial", frames.next("delta").text)

                    first.closeFromPeer()
                    val resumed = second.next(RoomKind.OPEN)
                    assertEquals("/api/runs/run-1/events?after=7", resumed.path)
                    second.headers(resumed, 200)
                    second.packet(resumed, RoomKind.DATA, partial + event(8, "assistant", """{"text":" more"}"""))
                    assertEquals(" more", frames.next("delta").text)

                    // The final row is not stored yet. The terminal status must
                    // carry that truth so the UI knows to read history again.
                    second.packet(resumed, RoomKind.DATA, event(9, "final", """{"turn":{"seq":0,"role":"assistant","text":"answer"},"usage":{}}"""))
                    second.packet(resumed, RoomKind.DATA, event(10, "status", """{"status":"done"}"""))
                    assertEquals("answer", frames.next("message").text)
                    assertFalse(frames.next("done").turnsSynced)
                    assertEquals(2, server.upgradeCount)
                } finally {
                    collector.cancel()
                }
            }
        }
    }

    @Test
    fun `heartbeats keep a turn open and silence only restarts its RPC stream`() = runBlocking {
        RoomTestServer().use { server ->
            val peer = server.enqueueRoom()
            server.withRunSocket(streamTimeout = 1_000) { socket ->
                val events = peer.followRemembered(socket)
                peer.headers(events, 200)
                repeat(3) {
                    delay(400)
                    peer.packet(events, RoomKind.DATA, ": keep-alive\n\n")
                    assertEquals(events.stream, peer.nextControl("credit").getInt("stream"))
                }
                val cancelled = peer.next(RoomKind.CANCEL)
                assertEquals(events.stream, cancelled.stream)
                val reopened = peer.next(RoomKind.OPEN)
                assertEquals(events.path, reopened.path)
                assertTrue(reopened.stream > events.stream)
                assertEquals(1, server.upgradeCount)
            }
        }
    }

    @Test
    fun `the production timeout allows three heartbeat intervals`() {
        assertTrue(STREAM_READ_TIMEOUT_MS >= 3 * 15_000)
    }

    private fun event(seq: Long, kind: String, data: String): String =
        "id: $seq\nevent: $kind\ndata: {\"seq\":$seq,\"kind\":\"$kind\",\"data\":$data}\n\n"

    private suspend fun Channel<AiOutput>.next(kind: String): AiOutput = withTimeout(5_000) {
        receive().also { assertEquals(kind, it.kind) }
    }
}

internal suspend fun RoomTestServer.withRunSocket(
    remembered: String? = "run-1",
    streamTimeout: Long = STREAM_READ_TIMEOUT_MS,
    test: suspend (RunSocket) -> Unit,
) {
    val context: Context = mock()
    val preferences: SharedPreferences = mock()
    val editor: SharedPreferences.Editor = mock()
    whenever(context.applicationContext).thenReturn(context)
    whenever(context.getSharedPreferences(any<String>(), eq(Context.MODE_PRIVATE))).thenReturn(preferences)
    whenever(preferences.getString("run:s", null)).thenReturn(remembered)
    whenever(preferences.edit()).thenReturn(editor)
    whenever(editor.remove(any<String>())).thenReturn(editor)
    val socket = RunSocket(settings(), client, context, streamReadTimeoutMs = streamTimeout)
    try {
        test(socket)
    } finally {
        socket.close()
        val scope = RunSocket::class.java.getDeclaredField("scope").apply { isAccessible = true }.get(socket)
        (scope as CoroutineScope).cancel()
    }
}

internal suspend fun RoomTestPeer.followRemembered(socket: RunSocket): RoomPacket {
    socket.open("s", 0)
    val run = next(RoomKind.OPEN)
    assertEquals("/api/runs/run-1", run.path)
    reply(run, 200, """{"run":{"status":"running"}}""")
    return next(RoomKind.OPEN).also { assertEquals("/api/runs/run-1/events?after=0", it.path) }
}

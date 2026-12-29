package com.tulipskun.aixodia.data.remote

import java.io.IOException
import java.util.concurrent.CopyOnWriteArrayList
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import okio.ByteString
import okio.ByteString.Companion.encodeUtf8
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * A slow link fills the outgoing queue while the writer waits on credits.
 * That used to close the whole stream ("Room stream cancelled" over a black
 * screen); it must degrade instead: moves coalesce to the latest, and a full
 * queue drops rather than disconnects.
 */
class RoomSocketQueueTest {
    private class FakeTransport : RoomStream.Transport {
        val gate = CompletableDeferred<Unit>()
        val sent = CopyOnWriteArrayList<String>()
        @Volatile var cancelledWith: IOException? = null

        override suspend fun send(stream: RoomStream, kind: RoomKind, bytes: ByteString) {
            gate.await()
            sent.add(bytes.utf8())
        }

        override fun consumed(stream: RoomStream) = Unit

        override fun cancel(stream: RoomStream, cause: IOException) {
            cancelledWith = cause
            stream.incoming.close(cause)
        }
    }

    @Test
    fun aFloodOfMovesOnASlowLinkCoalescesInsteadOfCancellingTheStream() = runBlocking {
        val transport = FakeTransport()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val socket = RoomSocket(RoomStream(transport, RoomChannel.SCREEN, 1), scope)
        try {
            // Writer is stuck behind the gate: every send queues. A trackpad
            // drag on a slow link produces far more than the queue holds.
            repeat(500) { socket.send("""{"type":"move","x":$it,"y":0}""", coalesceKey = "move") }
            assertEquals(null, transport.cancelledWith)

            transport.gate.complete(Unit)
            withTimeout(5_000) {
                while (transport.sent.none { it.contains("\"x\":499") }) {
                    kotlinx.coroutines.delay(10)
                }
            }
            // The flood collapsed to at most the move already in the writer
            // plus the latest one; every intermediate position was dropped.
            assertTrue(transport.sent.count { it.contains("\"move\"") } <= 2)
            assertEquals(null, transport.cancelledWith)
        } finally {
            socket.close()
            scope.cancel()
        }
    }

    @Test
    fun aFullQueueDropsAndEvictsMovesInsteadOfCancellingTheStream() = runBlocking {
        val transport = FakeTransport()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val socket = RoomSocket(RoomStream(transport, RoomChannel.SCREEN, 1), scope)
        try {
            // One key occupies the writer behind the gate, so the move below
            // is still queued when the pressure arrives.
            assertTrue(socket.send("""{"type":"key","keysym":"first"}"""))
            kotlinx.coroutines.delay(100)
            socket.send("""{"type":"move","x":1,"y":1}""", coalesceKey = "move")
            // Fill past capacity with messages that must not coalesce.
            var accepted = 1
            repeat(200) { if (socket.send("""{"type":"key","keysym":"k$it"}""")) accepted++ }
            assertTrue("some key messages queue", accepted > 0)
            assertTrue("the queue is bounded", accepted < 200)
            assertEquals(null, transport.cancelledWith)

            transport.gate.complete(Unit)
            withTimeout(5_000) {
                while (transport.sent.size < accepted) kotlinx.coroutines.delay(10)
            }
            // The queued move was evicted to make room for keys.
            assertFalse(transport.sent.any { it.contains("\"move\"") })
            assertEquals(null, transport.cancelledWith)
        } finally {
            socket.close()
            scope.cancel()
        }
    }

    @Test
    fun closingReportsAClientCloseNotACancellation() = runBlocking {
        val transport = FakeTransport()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val stream = RoomStream(transport, RoomChannel.SCREEN, 1)
        val socket = RoomSocket(stream, scope)
        try {
            socket.close()
            assertTrue(transport.cancelledWith is RoomClientClosedException)
        } finally {
            scope.cancel()
        }
    }
}

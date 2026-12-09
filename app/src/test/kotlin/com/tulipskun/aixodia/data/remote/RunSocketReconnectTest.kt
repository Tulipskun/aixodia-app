package com.tulipskun.aixodia.data.remote

import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Test

class RunSocketReconnectTest {
    @Test
    fun `reconnect wakes the existing reader and resets its backoff`() = runBlocking {
        RoomTestServer().use { server ->
            val peer = server.enqueueRoom()
            server.withRunSocket { socket ->
                val first = peer.followRemembered(socket)
                peer.reply(first, 503)
                val retry = peer.next(RoomKind.OPEN)
                assertEquals(first.path, retry.path)

                // The next wait would be about two seconds. Reconnect should
                // wake that same job and reset the curve to one second.
                peer.reply(retry, 503)
                val job = streamJob(socket)
                socket.reconnect()
                val woken = withTimeout(650) { peer.next(RoomKind.OPEN) }
                assertEquals(first.path, woken.path)
                assertSame(job, streamJob(socket))
                peer.reply(woken, 503)
                val afterWake = withTimeout(1_550) { peer.next(RoomKind.OPEN) }
                assertEquals(first.path, afterWake.path)
                assertEquals(1, server.upgradeCount)
            }
        }
    }

    private fun streamJob(socket: RunSocket) =
        RunSocket::class.java.getDeclaredField("streamJob").apply { isAccessible = true }.get(socket)
}

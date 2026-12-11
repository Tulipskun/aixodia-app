package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.R
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class RunSocketAuthTest {
    @Test
    fun `a refused room upgrade stops retries with the same credential`() = runBlocking {
        RoomTestServer().use { server ->
            server.rejectUpgrade(401)
            server.withRunSocket(remembered = null) { socket ->
                socket.open("s", 0)
                withTimeout(5_000) { socket.lastError.first { it != 0 } }
                assertEquals(ConnState.AUTH_FAILED, socket.state.value)
                assertEquals(R.string.offline_auth, socket.lastError.value)
                val retry = runCatching { server.client.connect(server.base, "gh-test-token") }.exceptionOrNull()
                assertEquals(401, (retry as? RoomUpgradeException)?.status)
                assertEquals(1, server.upgradeCount)
            }
        }
    }

    @Test
    fun `a refused run stream ends instead of opening it again`() = runBlocking {
        RoomTestServer().use { server ->
            val peer = server.enqueueRoom()
            server.withRunSocket { socket ->
                peer.reply(peer.followRemembered(socket), 403)
                withTimeout(5_000) { socket.lastError.first { it != 0 } }
                assertEquals(ConnState.AUTH_FAILED, socket.state.value)
                assertEquals(R.string.offline_auth, socket.lastError.value)
                assertNull(withTimeoutOrNull(1_250) { peer.next(RoomKind.OPEN) })
            }
        }
    }

    @Test
    fun `a temporarily unavailable stream is retried on the room`() = runBlocking {
        RoomTestServer().use { server ->
            val peer = server.enqueueRoom()
            server.withRunSocket { socket ->
                val events = peer.followRemembered(socket)
                peer.reply(events, 503)
                assertEquals(events.path, peer.next(RoomKind.OPEN).path)
                assertEquals(ConnState.OFFLINE, socket.state.value)
                assertEquals(0, socket.lastError.value)
                assertEquals(1, server.upgradeCount)
            }
        }
    }

    @Test
    fun `a run that is gone keeps its own answer instead of becoming an auth failure`() = runBlocking {
        RoomTestServer().use { server ->
            val peer = server.enqueueRoom()
            server.withRunSocket { socket ->
                val error = async(start = CoroutineStart.UNDISPATCHED) {
                    withTimeout(5_000) { socket.frames.first { it.kind == "error" } }
                }
                peer.reply(peer.followRemembered(socket), 404)
                assertEquals("this run is no longer available", error.await().text)
                assertEquals(ConnState.ONLINE, socket.state.value)
                assertEquals(0, socket.lastError.value)
                assertNull(withTimeoutOrNull(1_250) { peer.next(RoomKind.OPEN) })
            }
        }
    }
}

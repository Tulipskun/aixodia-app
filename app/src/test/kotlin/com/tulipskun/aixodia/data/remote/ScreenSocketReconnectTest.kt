package com.tulipskun.aixodia.data.remote

import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Test

class ScreenSocketReconnectTest {
    @Test
    fun aPeerCloseIsAcknowledgedAndTheScreenReopensOnTheReplacementRoom() = runBlocking {
        RoomTestServer().use { server ->
            val first = server.enqueueRoom()
            val second = server.enqueueRoom()
            val socket = ScreenSocket(server.settings(), server.client)
            val greetings = async(start = CoroutineStart.UNDISPATCHED) {
                withTimeout(8_000) { socket.stream.filterIsInstance<ScreenSocket.Event.Ready>().take(2).toList() }
            }
            socket.connect(server.base, ScreenSocket.Profile(width = 1280))
            try {
                val opening = first.next(RoomKind.OPEN)
                assertEquals(RoomChannel.SCREEN, opening.channel)
                assertEquals("width=1280", opening.metadata.getString("query"))
                first.packet(opening, RoomKind.TEXT, """{"type":"hello","width":1280,"height":720}""")
                first.nextControl("credit")
                first.closeFromPeer()
                assertEquals(1001, withTimeout(5_000) { first.closed.await() })

                val reopened = second.next(RoomKind.OPEN)
                assertEquals(opening.channel, reopened.channel)
                assertEquals(opening.bytes, reopened.bytes)
                second.packet(reopened, RoomKind.TEXT, """{"type":"hello","width":1280,"height":720}""")
                assertEquals(listOf(1280, 1280), greetings.await().map { it.hello.width })
                assertEquals(2, server.upgradeCount)
            } finally {
                socket.close()
            }
        }
    }
}

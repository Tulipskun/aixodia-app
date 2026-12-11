package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.ConnConfig
import com.tulipskun.aixodia.SettingsStore
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Test
import org.mockito.kotlin.mock
import org.mockito.kotlin.whenever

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

    @Test
    fun reconnectDialsTheEngineSelectedNowNotTheOneLastDialled() = runBlocking {
        // Two engines, one phone: the screen is up on the first, the stored
        // address moves to the second, and a reconnect (the foreground
        // return) has to land on the second. Dialling the captured address
        // would put the reader back on the machine they just left.
        RoomTestServer().use { serverA ->
            RoomTestServer().use { serverB ->
                val first = serverA.enqueueRoom()
                val second = serverB.enqueueRoom()
                val settings: SettingsStore = mock()
                whenever(settings.sessionToken()).thenReturn("gh-test-token")
                whenever(settings.current()).thenReturn(
                    ConnConfig("", serverA.base, "", "", "", "s"),
                )
                val socket = ScreenSocket(settings, serverA.client)
                val greetings = async(start = CoroutineStart.UNDISPATCHED) {
                    withTimeout(8_000) { socket.stream.filterIsInstance<ScreenSocket.Event.Ready>().take(2).toList() }
                }
                socket.connect(serverA.base, ScreenSocket.Profile(width = 1280))
                try {
                    val opening = first.next(RoomKind.OPEN)
                    first.packet(opening, RoomKind.TEXT, """{"type":"hello","width":1280,"height":720}""")
                    first.nextControl("credit")

                    whenever(settings.current()).thenReturn(
                        ConnConfig("", serverB.base, "", "", "", "s"),
                    )
                    socket.reconnect()

                    val reopened = second.next(RoomKind.OPEN)
                    assertEquals(RoomChannel.SCREEN, reopened.channel)
                    assertEquals("width=1280", reopened.metadata.getString("query"))
                    second.packet(reopened, RoomKind.TEXT, """{"type":"hello","width":1280,"height":720}""")
                    assertEquals(listOf(1280, 1280), greetings.await().map { it.hello.width })
                } finally {
                    socket.close()
                }
            }
        }
    }
}

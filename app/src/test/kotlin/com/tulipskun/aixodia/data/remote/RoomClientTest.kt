package com.tulipskun.aixodia.data.remote

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import okio.ByteString.Companion.decodeBase64
import okio.ByteString.Companion.encodeUtf8
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class RoomClientTest {
    @Test
    fun theRoomKeepsTheEnginePathPrefix() {
        assertEquals("https://host/engine/room", RoomClient.roomUrl("https://host/engine/").toString())
        assertEquals("https://host/room", RoomClient.roomUrl("https://host").toString())
        assertEquals("http://127.0.0.1:8787/room", RoomClient.roomUrl("http://127.0.0.1:8787").toString())
    }

    @Test
    fun theRoomRefusesInvalidAddresses() {
        for (base in listOf("", "   ", "host.trycloudflare.com", "ftp://host", "https://")) {
            assertNull(RoomClient.roomUrl(base))
        }
    }

    @Test
    fun aDirectFailureReplaysOnlyUnacknowledgedFilesAndRetriesWithoutRedialling() = runBlocking {
        val created = CompletableDeferred<TestRtc>()
        RoomTestServer(RoomRtcFactory { receive -> TestRtc(receive).also { created.complete(it) } }).use { server ->
            val peer = server.enqueueRoom()
            val client = server.client
            val auth = "Bearer test"
            val term = client.open(server.base, auth, RoomChannel.TERM, JSONObject())
            val termOpen = peer.next()
            assertEquals(RoomChannel.TERM, termOpen.channel)
            assertEquals(1L, termOpen.seq)
            val upgrade = server.upgradeRequest()
            assertEquals("/engine/room", upgrade.path)
            assertEquals(auth, upgrade.getHeader("Authorization"))

            val rtc = withTimeout(5_000) { created.await() }
            rtc.event(JSONObject().put("type", "bridge"))
            val attempt = rtc.next("start").getInt("attempt")
            rtc.event(rtc.files("proved", attempt))

            val files = client.open(server.base, auth, RoomChannel.FILES, JSONObject())
            val filesOpen = rtc.packet()
            assertEquals(RoomChannel.FILES, filesOpen.channel)
            assertEquals(1L, filesOpen.seq)
            peer.ack(filesOpen)
            val original = peer.packet(filesOpen, RoomKind.DATA, "one")
            assertEquals(original, files.next()) // The ACK preceded this packet on the WebSocket.

            files.send(RoomKind.DATA, "unacknowledged".encodeUtf8())
            val unacknowledged = rtc.packet()
            rtc.event(rtc.files("down", attempt))
            assertEquals(unacknowledged, peer.next())

            // Replay may arrive on WSS after the original was already applied.
            peer.send(original)
            val next = peer.packet(filesOpen, RoomKind.DATA, "two")
            assertEquals(next, files.next())
            term.send(RoomKind.BINARY, "still open".encodeUtf8())
            assertEquals(RoomPacket(RoomChannel.TERM, 2, term.id, RoomKind.BINARY, "still open".encodeUtf8()), peer.next())

            val retry = rtc.next("start").getInt("attempt")
            // Wire ids are group*8+sub: the retry is the next group's sub 0.
            assertEquals(attempt + 8, retry)
            rtc.event(rtc.files("proved", retry))
            files.send(RoomKind.DATA, "direct again".encodeUtf8())
            assertEquals(unacknowledged.seq + 1, rtc.packet().seq)
            assertEquals(1, server.upgradeCount)
        }
    }

    @Test
    fun aSuspendedDirectPathReplaysOnTheWebSocketAndReprovesWithoutARedial() = runBlocking {
        val created = CompletableDeferred<TestRtc>()
        RoomTestServer(RoomRtcFactory { receive -> TestRtc(receive).also { created.complete(it) } }).use { server ->
            val peer = server.enqueueRoom()
            val client = server.client
            val auth = "Bearer test"
            val files = client.open(server.base, auth, RoomChannel.FILES, JSONObject())
            peer.next()
            val rtc = withTimeout(5_000) { created.await() }
            rtc.event(JSONObject().put("type", "bridge"))
            val attempt = rtc.next("start").getInt("attempt")
            rtc.event(rtc.files("proved", attempt))

            files.send(RoomKind.DATA, "unacknowledged".encodeUtf8())
            val unacknowledged = rtc.packet()

            // A stall suspends the direct path: the unacked packet replays
            // on the WebSocket immediately, but the attempt is kept.
            rtc.event(rtc.files("suspended", attempt))
            assertEquals(unacknowledged, peer.next())

            files.send(RoomKind.DATA, "over the socket".encodeUtf8())
            assertEquals(unacknowledged.seq + 1, peer.next().seq)

            // No redial is started for a suspended attempt, however long
            // the stall lasts; its own probes reprove it instead.
            assertNull(withTimeoutOrNull(700) { rtc.next("start") })

            rtc.event(rtc.files("proved", attempt))
            files.send(RoomKind.DATA, "direct again".encodeUtf8())
            assertEquals(unacknowledged.seq + 2, rtc.packet().seq)
            assertEquals(1, server.upgradeCount)
        }
    }

    private class TestRtc(private val receive: (String) -> Unit) : RoomRtc {
        private val commands = Channel<JSONObject>(Channel.UNLIMITED)

        override fun post(command: JSONObject): Boolean = commands.trySend(command).isSuccess

        override fun close() { commands.close() }

        fun event(message: JSONObject) { receive(message.toString()) }

        fun files(type: String, attempt: Int): JSONObject =
            JSONObject().put("type", type).put("ch", "files").put("attempt", attempt)

        suspend fun next(type: String): JSONObject = withTimeout(5_000) {
            var command = commands.receive()
            while (command.optString("type") != type || command.optString("ch") != "files") {
                command = commands.receive()
            }
            command
        }

        suspend fun packet(): RoomPacket = RoomPacket.decode(checkNotNull(next("packet").getString("bytes").decodeBase64()))
    }
}

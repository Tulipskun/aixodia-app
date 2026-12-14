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
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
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
    fun aDirectFailureReplaysOnlyUnacknowledgedPacketsAndRetriesWithoutRedialling() = runBlocking {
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
            rtc.event(rtc.term("proved", attempt))
            peer.ack(termOpen)
            val original = peer.packet(termOpen, RoomKind.DATA, "one")
            assertEquals(original, term.next()) // The ACK preceded this packet on the WebSocket.

            term.send(RoomKind.DATA, "unacknowledged".encodeUtf8())
            val unacknowledged = rtc.packet()
            rtc.event(rtc.term("down", attempt))
            assertEquals(unacknowledged, peer.next())

            // Replay may arrive on WSS after the original was already applied.
            peer.send(original)
            val next = peer.packet(termOpen, RoomKind.DATA, "two")
            assertEquals(next, term.next())
            term.send(RoomKind.BINARY, "still open".encodeUtf8())
            assertEquals(
                RoomPacket(RoomChannel.TERM, unacknowledged.seq + 1, term.id, RoomKind.BINARY, "still open".encodeUtf8()),
                peer.next(),
            )

            val retry = rtc.next("start").getInt("attempt")
            // Wire ids are group*8+sub: the retry is the next group's sub 0.
            assertEquals(attempt + 8, retry)
            rtc.event(rtc.term("proved", retry))
            term.send(RoomKind.DATA, "direct again".encodeUtf8())
            assertEquals(unacknowledged.seq + 2, rtc.packet().seq)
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
            val term = client.open(server.base, auth, RoomChannel.TERM, JSONObject())
            peer.next()
            val rtc = withTimeout(5_000) { created.await() }
            rtc.event(JSONObject().put("type", "bridge"))
            val attempt = rtc.next("start").getInt("attempt")
            rtc.event(rtc.term("proved", attempt))

            term.send(RoomKind.DATA, "unacknowledged".encodeUtf8())
            val unacknowledged = rtc.packet()

            // A stall suspends the direct path: the unacked packet replays
            // on the WebSocket immediately, but the attempt is kept.
            rtc.event(rtc.term("suspended", attempt))
            assertEquals(unacknowledged, peer.next())

            term.send(RoomKind.DATA, "over the socket".encodeUtf8())
            assertEquals(unacknowledged.seq + 1, peer.next().seq)

            // No redial is started for a suspended attempt, however long
            // the stall lasts; its own probes reprove it instead.
            assertNull(withTimeoutOrNull(700) { rtc.next("start") })

            rtc.event(rtc.term("proved", attempt))
            term.send(RoomKind.DATA, "direct again".encodeUtf8())
            assertEquals(unacknowledged.seq + 2, rtc.packet().seq)
            assertEquals(1, server.upgradeCount)
        }
    }

    @Test
    fun filesAlwaysUseTheWebSocketEvenWhenDirectIsProved() = runBlocking {
        val created = CompletableDeferred<TestRtc>()
        RoomTestServer(RoomRtcFactory { receive -> TestRtc(receive).also { created.complete(it) } }).use { server ->
            val peer = server.enqueueRoom()
            val client = server.client
            val auth = "Bearer test"
            client.open(server.base, auth, RoomChannel.TERM, JSONObject())
            peer.next()
            val rtc = withTimeout(5_000) { created.await() }
            rtc.event(JSONObject().put("type", "bridge"))
            val attempt = rtc.next("start").getInt("attempt")
            rtc.event(rtc.term("proved", attempt))

            val files = client.open(server.base, auth, RoomChannel.FILES, JSONObject())
            val filesOpen = peer.next()
            assertEquals(RoomChannel.FILES, filesOpen.channel)
            files.send(RoomKind.DATA, "bulk".encodeUtf8())
            val overSocket = peer.next()
            assertEquals(RoomChannel.FILES, overSocket.channel)
            assertEquals(filesOpen.seq + 1, overSocket.seq)
            assertEquals(1, server.upgradeCount)
        }
    }

    /**
     * With the switch off there is nothing to dial: no bridge is created, the
     * engine's UDP announcement is dropped, and the room socket carries the
     * traffic on its own. That is the whole of "turn P2P off" — the fallback is
     * not a degraded path here, it is the only path.
     */
    @Test
    fun withDirectOffNoDialIsMadeAndTheSocketCarriesEverything() = runBlocking {
        val created = CompletableDeferred<TestRtc>()
        RoomTestServer(
            RoomRtcFactory { receive -> TestRtc(receive).also { created.complete(it) } },
            directAllowed = { false },
        ).use { server ->
            val peer = server.enqueueRoom()
            val client = server.client
            val term = client.open(server.base, "Bearer test", RoomChannel.TERM, JSONObject())
            peer.next()

            // The engine offers a direct transport anyway; it is read and
            // dropped, so no socket is opened and no attempt is announced.
            peer.control(JSONObject().put("type", "udp_endpoint").put("addr", "127.0.0.1:9"))
            term.send(RoomKind.DATA, "over the socket".encodeUtf8())
            val packet = peer.next()
            assertEquals(RoomKind.DATA, packet.kind)
            assertEquals("over the socket", packet.bytes.utf8())

            // No bridge was ever asked for, so no dial can have been made, and
            // the room reports no direct channel.
            assertNull(withTimeoutOrNull(1_000) { created.await() })
            assertTrue(client.directChannels.value.isEmpty())
        }
    }

    @Test
    fun aGroupSpraysWhileItsExactDialHasNotConnected() = runBlocking {
        val created = CompletableDeferred<TestRtc>()
        RoomTestServer(RoomRtcFactory { receive -> TestRtc(receive).also { created.complete(it) } }).use { server ->
            val peer = server.enqueueRoom()
            val client = server.client
            client.open(server.base, "Bearer test", RoomChannel.TERM, JSONObject())
            peer.next()
            val rtc = withTimeout(5_000) { created.await() }
            rtc.event(JSONObject().put("type", "bridge"))

            val exact = rtc.next("start")
            assertFalse("the first sub checks the exact pair", exact.getBoolean("spray"))

            // The exact pair has not connected, so the same group's next sub
            // carries the spray at once instead of waiting out the whole
            // dial deadline before the first retry.
            val sprayed = rtc.next("start")
            assertEquals(exact.getInt("attempt") + 1, sprayed.getInt("attempt"))
            assertTrue(sprayed.getBoolean("spray"))
            assertEquals(1, server.upgradeCount)
        }
    }

    @Test
    fun aConnectedDialDoesNotRaceASecondSub() = runBlocking {
        val created = CompletableDeferred<TestRtc>()
        RoomTestServer(RoomRtcFactory { receive -> TestRtc(receive).also { created.complete(it) } }).use { server ->
            val peer = server.enqueueRoom()
            val client = server.client
            client.open(server.base, "Bearer test", RoomChannel.TERM, JSONObject())
            peer.next()
            val rtc = withTimeout(5_000) { created.await() }
            rtc.event(JSONObject().put("type", "bridge"))

            val exact = rtc.next("start")
            rtc.event(rtc.term("icestate", exact.getInt("attempt")).put("state", "connected"))
            // A connected handshake is the likely winner: a second sub would
            // only contend with it for the engine's CPU.
            assertNull(withTimeoutOrNull(2_600) { rtc.next("start") })
        }
    }

    private class TestRtc(private val receive: (String) -> Unit) : RoomRtc {
        private val commands = Channel<JSONObject>(Channel.UNLIMITED)

        override fun post(command: JSONObject): Boolean = commands.trySend(command).isSuccess

        override fun close() { commands.close() }

        fun event(message: JSONObject) { receive(message.toString()) }

        fun term(type: String, attempt: Int): JSONObject =
            JSONObject().put("type", type).put("ch", "term").put("attempt", attempt)

        suspend fun next(type: String): JSONObject = withTimeout(5_000) {
            var command = commands.receive()
            while (command.optString("type") != type || command.optString("ch") != "term") {
                command = commands.receive()
            }
            command
        }

        suspend fun packet(): RoomPacket = RoomPacket.decode(checkNotNull(next("packet").getString("bytes").decodeBase64()))
    }
}

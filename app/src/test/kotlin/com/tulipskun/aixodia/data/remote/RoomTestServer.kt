package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.ConnConfig
import com.tulipskun.aixodia.SettingsStore
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.withTimeout
import okhttp3.OkHttpClient
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okio.ByteString
import okio.ByteString.Companion.encodeUtf8
import org.json.JSONArray
import org.json.JSONObject
import org.mockito.kotlin.mock
import org.mockito.kotlin.whenever

/** A loopback peer that speaks the room protocol and leaves each response to the test. */
internal class RoomTestServer(
    rtc: RoomRtcFactory? = null,
    directAllowed: (String) -> Boolean = { true },
) : AutoCloseable {
    private val http = MockWebServer()
    val base = http.url("/engine").toString()
    val client = RoomClient(OkHttpClient(), rtc, directAllowed)
    val upgradeCount: Int get() = http.requestCount

    fun enqueueRoom(): RoomTestPeer = RoomTestPeer().also { peer ->
        http.enqueue(MockResponse().withWebSocketUpgrade(peer))
    }

    fun rejectUpgrade(status: Int) = http.enqueue(MockResponse().setResponseCode(status))

    fun upgradeRequest(): RecordedRequest = checkNotNull(http.takeRequest(5, TimeUnit.SECONDS))

    suspend fun settings(): SettingsStore = mock<SettingsStore>().also {
        whenever(it.current()).thenReturn(ConnConfig("", base, "", "", "", "s"))
        whenever(it.sessionToken()).thenReturn("gh-test-token")
    }

    override fun close() {
        client.close()
        http.close()
    }
}

internal class RoomTestPeer : WebSocketListener() {
    private lateinit var socket: WebSocket
    private val ready = CompletableDeferred<Unit>()
    val closed = CompletableDeferred<Int>()
    private val packets = Channel<RoomPacket>(Channel.UNLIMITED)
    private val controls = Channel<JSONObject>(Channel.UNLIMITED)
    private val sent = LongArray(RoomChannel.entries.size)

    override fun onOpen(webSocket: WebSocket, response: Response) {
        socket = webSocket
        control(JSONObject().put("type", "hello").put("version", 1))
        ready.complete(Unit)
    }

    override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
        val packet = RoomPacket.decode(bytes)
        ack(packet)
        check(packets.trySend(packet).isSuccess)
    }

    override fun onMessage(webSocket: WebSocket, text: String) {
        check(controls.trySend(JSONObject(text)).isSuccess)
    }

    override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
        webSocket.close(code, null)
    }

    override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
        closed.complete(code)
    }

    suspend fun next(kind: RoomKind? = null): RoomPacket = withTimeout(5_000) {
        var packet = packets.receive()
        while (kind != null && packet.kind != kind) packet = packets.receive()
        packet
    }

    suspend fun nextControl(type: String): JSONObject = withTimeout(5_000) {
        var message = controls.receive()
        while (message.getString("type") != type) message = controls.receive()
        message
    }

    fun ack(packet: RoomPacket) {
        control(JSONObject().put("type", "ack").put("ch", packet.channel.label).put("seq", packet.seq))
    }

    fun control(message: JSONObject) {
        check(socket.send(message.toString()))
    }

    fun packet(open: RoomPacket, kind: RoomKind, text: String = ""): RoomPacket =
        RoomPacket(open.channel, ++sent[open.channel.ordinal], open.stream, kind, text.encodeUtf8()).also(::send)

    fun send(packet: RoomPacket) {
        check(socket.send(packet.encode()))
    }

    fun headers(open: RoomPacket, code: Int) {
        packet(open, RoomKind.OPEN, JSONObject().put("status", code).put("headers", JSONArray()).toString())
    }

    fun reply(open: RoomPacket, code: Int, body: String = "") {
        headers(open, code)
        if (body.isNotEmpty()) packet(open, RoomKind.DATA, body)
        packet(open, RoomKind.END)
    }

    suspend fun closeFromPeer() {
        withTimeout(5_000) { ready.await() }
        check(socket.close(1001, "test peer restart"))
    }
}

internal val RoomPacket.metadata: JSONObject get() = JSONObject(bytes.utf8())
internal val RoomPacket.path: String get() = metadata.getString("path")

package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.ConnConfig
import com.tulipskun.aixodia.SettingsStore
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import okhttp3.OkHttpClient
import org.junit.Assert.assertEquals
import org.junit.Test
import org.mockito.kotlin.mock
import org.mockito.kotlin.whenever
import java.io.DataInputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.security.MessageDigest
import java.util.Base64

class ScreenSocketReconnectTest {
    @Test
    fun aCloseFromThePeerIsAcknowledgedAndTheScreenRedials() = runBlocking {
        ServerSocket(0, 2, InetAddress.getByName("127.0.0.1")).use { server ->
            server.soTimeout = 5_000
            val base = "http://127.0.0.1:${server.localPort}"
            val settings: SettingsStore = mock()
            whenever(settings.current()).thenReturn(ConnConfig("", base, "", "", "", "s", sessionToken = "test"))
            val socket = ScreenSocket(settings, client = OkHttpClient())
            socket.connect(base)
            try {
                server.issueTicket("first")
                server.accept().use { peer ->
                    peer.soTimeout = 5_000
                    peer.openScreen("first")
                    peer.getOutputStream().apply {
                        write(byteArrayOf(0x88.toByte(), 2, 3, 0xe9.toByte())) // Going away (1001).
                        flush()
                    }
                    // Keep TCP open until the phone answers. EOF would trigger a
                    // different recovery path and hide an unanswered close frame.
                    peer.awaitCloseReply()
                }
                server.issueTicket("second")
                server.accept().use { peer ->
                    peer.soTimeout = 5_000
                    peer.openScreen("second")
                    val greetings = withTimeout(5_000) {
                        socket.stream.filterIsInstance<ScreenSocket.Event.Ready>().take(2).toList()
                    }
                    assertEquals(listOf(1280, 1280), greetings.map { it.hello.width })
                }
            } finally {
                socket.close()
            }
        }
    }

    private fun Socket.awaitCloseReply() {
        val reply = DataInputStream(getInputStream())
        while (true) {
            val opcode = reply.readUnsignedByte()
            val length = reply.readUnsignedByte() and 0x7f
            // Only short frames are exchanged by this test. Consume the 4-byte mask and payload.
            check(length < 126)
            reply.readFully(ByteArray(4 + length))
            if (opcode == 0x88) return
        }
    }

    private fun ServerSocket.issueTicket(ticket: String) = accept().use { peer ->
        peer.soTimeout = 5_000
        val request = peer.getInputStream().bufferedReader()
        assertEquals("POST /api/screen/ticket HTTP/1.1", request.readLine())
        while (!request.readLine().isNullOrEmpty()) Unit
        val body = """{"ticket":"$ticket"}"""
        peer.getOutputStream().write(
            ("HTTP/1.1 200 OK\r\nContent-Length: ${body.length}\r\nConnection: close\r\n\r\n$body").toByteArray(),
        )
    }

    private fun Socket.openScreen(ticket: String) {
        val request = getInputStream().bufferedReader()
        assertEquals("GET /api/screen?ticket=$ticket HTTP/1.1", request.readLine())
        val key = generateSequence { request.readLine()?.takeIf(String::isNotEmpty) }
            .first { it.startsWith("Sec-WebSocket-Key:", ignoreCase = true) }
            .substringAfter(':').trim()
        while (!request.readLine().isNullOrEmpty()) Unit
        val accept = Base64.getEncoder().encodeToString(
            MessageDigest.getInstance("SHA-1").digest((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").toByteArray()),
        )
        getOutputStream().apply {
            write(("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n" +
                "Sec-WebSocket-Accept: $accept\r\n\r\n").toByteArray())
            val hello = """{"type":"hello","width":1280,"height":720}""".toByteArray()
            write(byteArrayOf(0x81.toByte(), hello.size.toByte()))
            write(hello)
            flush()
        }
    }
}

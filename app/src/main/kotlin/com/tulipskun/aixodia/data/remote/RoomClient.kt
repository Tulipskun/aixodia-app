package com.tulipskun.aixodia.data.remote

import android.content.Context
import java.io.IOException
import java.net.SocketTimeoutException
import java.util.TreeMap
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import okio.ByteString.Companion.decodeBase64
import okio.ByteString.Companion.encodeUtf8
import org.json.JSONObject

private const val CONNECT_TIMEOUT = 20_000L

// A never-proved attempt whose sprayed window missed cannot succeed on
// retry within the same dial — the candidates are fixed — so redial
// sooner (each redial re-gathers and rolls a fresh NAT delta) instead
// of sitting out a minute per attempt.
private const val DIAL_TIMEOUT = 15_000L
private const val PROBE_TIMEOUT = 11_000L
private const val RETRY_MIN = 2_000L
private const val RETRY_MAX = 30_000L
private const val RETRY_REDIAL_MAX = 5_000L

internal fun interface RoomRtcFactory {
    fun create(receive: (String) -> Unit): RoomRtc
}

internal interface RoomRtc {
    fun post(command: JSONObject): Boolean
    fun close()
}

internal class RoomUpgradeException(val status: Int) : IOException("Room upgrade: HTTP $status")

/** One authenticated WebSocket owns the lifetime of every logical stream. */
class RoomClient internal constructor(
    private val client: OkHttpClient,
    private val rtcFactory: RoomRtcFactory? = null,
) {
    constructor(context: Context) : this(
        OkHttpClient.Builder()
            .dns(ReachableDns)
            .connectTimeout(CONNECT_TIMEOUT, TimeUnit.MILLISECONDS)
            .pingInterval(20, TimeUnit.SECONDS)
            .followRedirects(false)
            .build(),
        RoomRtcFactory { WebViewRoomRtc(context.applicationContext, it) },
    )

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val lock = Any()
    private var current: Connection? = null
    private var rejected: Rejected? = null
    private val _state = MutableStateFlow(ConnState.OFFLINE)
    internal val state: StateFlow<ConnState> = _state.asStateFlow()
    private val _directChannels = MutableStateFlow<Set<String>>(emptySet())

    /** Labels of channels whose direct (P2P) attempt is currently proved, for debug display. */
    internal val directChannels: StateFlow<Set<String>> = _directChannels.asStateFlow()
    private val _iceStates = MutableStateFlow<Map<String, String>>(emptyMap())

    /** Last ICE/connection state per channel label as the phone's stack reports it, for debug display. */
    internal val iceStates: StateFlow<Map<String, String>> = _iceStates.asStateFlow()

    internal fun closeUnless(base: String, token: String) {
        val endpoint = roomUrl(base)
        val authorization = "Bearer $token"
        synchronized(lock) {
            current?.takeUnless { it.endpoint == endpoint && it.authorization == authorization }
                ?.stop(IOException("Engine address or session changed"))
            rejected?.takeUnless { it.endpoint == endpoint && it.authorization == authorization }?.let {
                rejected = null
                if (current == null) _state.value = ConnState.OFFLINE
            }
        }
    }

    internal fun close() = synchronized(lock) {
        current?.stop(IOException("Room connection closed"))
    }

    internal fun retryAuthentication() = synchronized(lock) { rejected = null }

    internal suspend fun connect(base: String, token: String) {
        connection(base, "Bearer $token")
    }

    internal suspend fun socket(base: String, token: String, channel: RoomChannel, metadata: JSONObject): RoomSocket =
        RoomSocket(open(base, "Bearer $token", channel, metadata), scope)

    internal suspend fun open(base: String, authorization: String, channel: RoomChannel, metadata: JSONObject): RoomStream {
        val bytes = metadata.toString().encodeUtf8()
        if (bytes.size > ROOM_MAX_PAYLOAD) throw IOException("Room stream metadata is too large")
        return connection(base, authorization).open(channel, bytes)
    }

    private suspend fun connection(base: String, authorization: String): Connection {
        val endpoint = roomUrl(base) ?: throw IOException("Invalid engine address")
        val connection = synchronized(lock) {
            rejected?.let {
                if (it.endpoint == endpoint && it.authorization == authorization) throw it.failure
                rejected = null
            }
            current?.takeIf { it.endpoint == endpoint && it.authorization == authorization }
                ?: Connection(endpoint, authorization).also { next ->
                    current?.stop(IOException("Engine address or session changed"))
                    current = next
                    _state.value = ConnState.CONNECTING
                    next.start()
                }
        }
        connection.hello.await()
        return connection
    }

    private data class Rejected(val endpoint: HttpUrl, val authorization: String, val failure: RoomUpgradeException)

    private class Link(val channel: RoomChannel) {
        var nextStream = 0
        var sent = 0L
        var received = 0L
        val streams = LinkedHashMap<Int, RoomStream>()
        val pending = LinkedHashMap<Long, ByteString>()
        val reorder = TreeMap<Long, RoomPacket>()
        val changed = MutableStateFlow(0L)
        var nextAttempt = 0
        var attempt: Attempt? = null
        var retryAt = 0L
        var retryDelay = RETRY_MIN

        fun wake() { changed.value += 1 }
    }

    private class Attempt(val id: Int, val startedAt: Long) {
        var provedAt: Long? = null

        /** Whether this attempt ever proved. A stalled once-proved attempt is
         * suspended (traffic back on the WebSocket) but kept alive to
         * reprove on its own pair; only a never-proved attempt dials out. */
        var everProved: Boolean = false
    }

    private inner class Connection(val endpoint: HttpUrl, val authorization: String) : WebSocketListener(), RoomStream.Transport {
        val hello = CompletableDeferred<Unit>()
        private val links = RoomChannel.entries.map(::Link)
        private var socket: WebSocket? = null
        private var failure: IOException? = null
        private var peer: RoomRtc? = null
        private var peerReady = false
        private var peerRetryAt = 0L
        private var peerGeneration = 0
        private val startedAt = now()

        fun start() {
            val request = Request.Builder().url(endpoint).header("Authorization", authorization).build()
            socket = client.newWebSocket(request, this)
            publishDirect()
            scope.launch {
                while (synchronized(lock) { failure == null }) {
                    delay(500)
                    handle(::tick)
                }
            }
        }

        fun stop(error: IOException, closeCode: Int? = null) {
            if (failure != null) return
            failure = error
            if (current === this) {
                current = null
                _directChannels.value = emptySet()
                _iceStates.value = emptyMap()
                _state.value = if (error is RoomUpgradeException && isAuthFailure(error.status)) {
                    rejected = Rejected(endpoint, authorization, error)
                    ConnState.AUTH_FAILED
                } else {
                    ConnState.OFFLINE
                }
            }
            hello.completeExceptionally(error)
            peer?.close()
            peer = null
            links.forEach { link ->
                link.streams.values.forEach { it.incoming.close(error) }
                link.streams.clear()
                link.pending.clear()
                link.reorder.clear()
                link.wake()
            }
            val ws = socket
            socket = null
            if (closeCode != null && ws?.close(closeCode, null) == true) return
            ws?.cancel()
        }

        private fun handle(block: () -> Unit) = synchronized(lock) {
            if (failure != null) return@synchronized
            try {
                block()
            } catch (err: Exception) {
                stop(IOException("Room session failed", err))
            }
        }

        override fun onMessage(webSocket: WebSocket, text: String) = handle {
            val control = JSONObject(text)
            if (!hello.isCompleted) {
                if (control.getString("type") != "hello" || control.getInt("version") != 1) {
                    throw IOException("Unsupported room protocol")
                }
                _state.value = ConnState.ONLINE
                hello.complete(Unit)
            } else {
                control(control)
            }
        }

        override fun onMessage(webSocket: WebSocket, bytes: ByteString) = handle {
            if (!hello.isCompleted) throw IOException("Room packet before hello")
            val packet = RoomPacket.decode(bytes)
            receive(links[packet.channel.ordinal], packet)
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) = handle {
            stop(IOException("Room socket closed ($code)"), if (code == 1005) 1000 else code)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = handle {
            stop(response?.let { RoomUpgradeException(it.code) } ?: IOException("Room socket failed", t))
        }

        suspend fun open(channel: RoomChannel, bytes: ByteString): RoomStream {
            val link = links[channel.ordinal]
            while (true) {
                val version = synchronized(lock) {
                    checkOpen()
                    if (link.streams.size < ROOM_WINDOW && link.pending.size < ROOM_WINDOW) {
                        val stream = RoomStream(this, channel, ++link.nextStream)
                        link.streams[stream.id] = stream
                        send(link, stream.id, RoomKind.OPEN, bytes)
                        checkOpen()
                        return stream
                    }
                    link.changed.value
                }
                link.changed.first { it != version }
            }
        }

        override suspend fun send(stream: RoomStream, kind: RoomKind, bytes: ByteString) {
            require(bytes.size <= ROOM_MAX_PAYLOAD)
            val link = links[stream.channel.ordinal]
            while (true) {
                val version = synchronized(lock) {
                    checkOpen()
                    if (link.streams[stream.id] !== stream || stream.closing) throw IOException("Room stream ended")
                    if (link.pending.size < ROOM_WINDOW && (!kind.usesCredit || stream.credit > 0)) {
                        if (kind.usesCredit) stream.credit -= 1
                        send(link, stream.id, kind, bytes)
                        checkOpen()
                        return
                    }
                    link.changed.value
                }
                link.changed.first { it != version }
            }
        }

        override fun consumed(stream: RoomStream) = synchronized(lock) {
            val link = links[stream.channel.ordinal]
            if (link.streams[stream.id] === stream && !stream.closing) {
                control("credit", link).put("stream", stream.id).let(::sendControl)
            }
        }

        override fun cancel(stream: RoomStream, cause: IOException) = synchronized(lock) {
            val link = links[stream.channel.ordinal]
            if (link.streams[stream.id] === stream && !stream.closing) {
                stream.closing = true
                stream.incoming.close(cause)
                flushCancels(link)
                link.wake()
            }
        }

        private fun flushCancels(link: Link) {
            for (stream in link.streams.values.filter { it.closing }) {
                if (failure != null || link.pending.size >= ROOM_WINDOW) break
                link.streams.remove(stream.id)
                send(link, stream.id, RoomKind.CANCEL, ByteString.EMPTY)
            }
        }

        private fun checkOpen() { failure?.let { throw it } }

        private fun receive(link: Link, packet: RoomPacket) {
            if (packet.seq <= link.received) return
            if (packet.seq - link.received > ROOM_WINDOW) throw IOException("Room receive window exceeded")
            link.reorder.putIfAbsent(packet.seq, packet)
            val before = link.received
            while (true) {
                val next = link.reorder.remove(link.received + 1) ?: break
                deliver(link, next)
                link.received += 1
            }
            if (link.received > before) sendControl(control("ack", link).put("seq", link.received))
        }

        private fun deliver(link: Link, packet: RoomPacket) {
            val stream = link.streams[packet.stream] ?: return
            if (packet.kind == RoomKind.END || packet.kind == RoomKind.ERROR) {
                stream.remoteEnded = true
                link.streams.remove(packet.stream)
                stream.incoming.close(if (packet.kind == RoomKind.ERROR) IOException(packet.bytes.utf8()) else null)
                link.wake()
            } else if (!stream.closing && !stream.incoming.trySend(packet).isSuccess) {
                throw IOException("Room stream receive window exceeded")
            }
        }

        private fun control(message: JSONObject) {
            val link = link(message)
            when (message.getString("type")) {
                "ack" -> {
                    val ack = message.getLong("seq")
                    if (ack !in 0..link.sent) throw IOException("Room acknowledged an unsent packet")
                    link.pending.keys.removeAll { it <= ack }
                    flushCancels(link)
                    link.wake()
                }
                "credit" -> link.streams[message.getInt("stream")]?.let { stream ->
                    if (stream.credit >= ROOM_WINDOW) throw IOException("Room stream credit overflow")
                    stream.credit += 1
                    link.wake()
                }
                "answer", "ice", "down" -> if (message.getInt("attempt") == link.attempt?.id) {
                    if (message.getString("type") == "down") fallback(link, notify = false)
                    else if (peer?.post(message) != true) fallback(link)
                }
                else -> throw IOException("Unknown room control")
            }
        }

        private fun send(link: Link, stream: Int, kind: RoomKind, bytes: ByteString) {
            val seq = ++link.sent
            val packet = RoomPacket(link.channel, seq, stream, kind, bytes).encode()
            link.pending[seq] = packet
            val attempt = link.attempt
            if (attempt?.provedAt != null) {
                val direct = control("packet", link).put("attempt", attempt.id).put("bytes", packet.base64())
                if (peer?.post(direct) != true) fallback(link)
            } else {
                sendWebSocket(packet)
            }
        }

        private fun sendWebSocket(packet: ByteString): Boolean {
            if (socket?.send(packet) == true) return true
            stop(IOException("Room WebSocket send failed"))
            return false
        }

        private fun sendControl(message: JSONObject) {
            if (socket?.send(message.toString()) != true) stop(IOException("Room control send failed"))
        }

        private fun fallback(link: Link, notify: Boolean = true) {
            val attempt = link.attempt ?: return
            link.attempt = null
            val down = control("down", link).put("attempt", attempt.id)
            peer?.post(down)
            link.retryAt = now() + link.retryDelay
            link.retryDelay = (link.retryDelay * 2).coerceAtMost(RETRY_REDIAL_MAX)
            if (notify) sendControl(down)
            if (attempt.provedAt != null || attempt.everProved) {
                for (packet in link.pending.values.toList()) {
                    if (!sendWebSocket(packet)) break
                }
            }
            publishDirect()
        }

        /** Stop sending direct without giving up on the attempt: unacked
         * packets go back over the WebSocket and the peer's probes keep
         * trying to reprove, so a hiccup costs seconds, not a redial. */
        private fun suspendDirect(link: Link) {
            val attempt = link.attempt ?: return
            if (attempt.provedAt == null) return
            attempt.provedAt = null
            for (packet in link.pending.values.toList()) {
                if (!sendWebSocket(packet)) break
            }
            publishDirect()
        }

        private fun publishDirect() {
            if (current !== this) return
            _directChannels.value = links
                .filter { it.attempt?.provedAt != null }
                .map { it.channel.label }
                .toSet()
        }

        private fun publishIceState(label: String, value: String) {
            if (current !== this) return
            _iceStates.value = _iceStates.value + (label to value)
        }

        private fun tick() {
            val now = now()
            if (!hello.isCompleted) {
                if (now - startedAt >= CONNECT_TIMEOUT) stop(SocketTimeoutException("Room hello timed out"))
                return
            }
            if (peer == null && rtcFactory != null && now >= peerRetryAt) {
                val generation = ++peerGeneration
                peer = rtcFactory.create { message ->
                    handle {
                        if (generation == peerGeneration) peerEvent(JSONObject(message))
                    }
                }
                peerRetryAt = now + RETRY_MAX
            }
            if (peer != null && !peerReady && now >= peerRetryAt) losePeer()
            if (!peerReady) return
            for (link in links) {
                val attempt = link.attempt
                if (attempt == null && now >= link.retryAt) {
                    val id = ++link.nextAttempt
                    link.attempt = Attempt(id, now)
                    if (peer?.post(control("start", link).put("attempt", id)) != true) fallback(link)
                } else if (attempt != null) {
                    val last = attempt.provedAt
                    if (last == null && !attempt.everProved &&
                        now - attempt.startedAt >= DIAL_TIMEOUT
                    ) {
                        fallback(link)
                    } else if (last != null && now - last >= PROBE_TIMEOUT) {
                        suspendDirect(link)
                    }
                }
            }
        }

        private fun peerEvent(message: JSONObject) {
            when (message.getString("type")) {
                "bridge" -> { peerReady = true; return }
                "unavailable" -> { losePeer(); return }
            }
            val link = link(message)
            if (message.getString("type") == "icestate") {
                publishIceState(
                    link.channel.label,
                    "ice=${message.optString("state")} conn=${message.optString("conn")}",
                )
                return
            }
            val attempt = link.attempt?.takeIf { it.id == message.getInt("attempt") } ?: return
            when (message.getString("type")) {
                "offer", "ice" -> sendControl(message)
                "proved" -> {
                    attempt.provedAt = now()
                    attempt.everProved = true
                    link.retryDelay = RETRY_MIN
                    publishDirect()
                }
                "suspended" -> suspendDirect(link)
                "down" -> fallback(link)
                "packet" -> {
                    val packet = try {
                        message.getString("bytes").decodeBase64()?.let(RoomPacket::decode)
                    } catch (_: IOException) {
                        null
                    }
                    if (packet?.channel == link.channel) receive(link, packet) else fallback(link)
                }
            }
        }

        private fun losePeer() {
            peerGeneration += 1
            peer?.close()
            peer = null
            peerReady = false
            peerRetryAt = now() + RETRY_MAX
            links.forEach { fallback(it) }
        }

        private fun link(message: JSONObject): Link = links.firstOrNull { it.channel.label == message.getString("ch") }
            ?: throw IOException("Unknown room control channel")

        private fun control(type: String, link: Link) = JSONObject().put("type", type).put("ch", link.channel.label)
    }

    companion object {
        internal fun roomUrl(base: String): HttpUrl? {
            val url = base.trim().toHttpUrlOrNull() ?: return null
            return url.newBuilder().encodedPath(url.encodedPath.trimEnd('/') + "/room")
                .query(null).fragment(null).build()
        }
    }

    private fun now(): Long = TimeUnit.NANOSECONDS.toMillis(System.nanoTime())
}

internal class RoomStream(private val transport: Transport, val channel: RoomChannel, val id: Int) {
    interface Transport {
        suspend fun send(stream: RoomStream, kind: RoomKind, bytes: ByteString)
        fun consumed(stream: RoomStream)
        fun cancel(stream: RoomStream, cause: IOException)
    }

    val incoming = Channel<RoomPacket>(ROOM_WINDOW + 1)
    var credit = ROOM_WINDOW
    var closing = false
    @Volatile var remoteEnded = false

    suspend fun send(kind: RoomKind, bytes: ByteString = ByteString.EMPTY) = transport.send(this, kind, bytes)

    suspend fun next(timeoutMs: Long? = null): RoomPacket? {
        val result = if (timeoutMs == null) {
            incoming.receiveCatching()
        } else {
            withTimeoutOrNull(timeoutMs) { incoming.receiveCatching() }
                ?: throw SocketTimeoutException("Room stream stopped sending")
        }
        result.exceptionOrNull()?.let { throw it }
        val packet = result.getOrNull()
        if (packet?.kind?.usesCredit == true) transport.consumed(this)
        return packet
    }

    fun close(cause: IOException = IOException("Room stream cancelled")) = transport.cancel(this, cause)
}

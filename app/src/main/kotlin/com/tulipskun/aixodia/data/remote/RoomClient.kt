package com.tulipskun.aixodia.data.remote

import android.content.Context
import android.util.Log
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
private const val PROBE_TIMEOUT = 7_000L
private const val RETRY_MIN = 2_000L
private const val RETRY_MAX = 30_000L
private const val RETRY_REDIAL_MAX = 5_000L

/** Sub-attempts raced per channel group. Kept at 1: racing three subs
 * per channel put a dozen DTLS handshakes on the engine's ~1.5 cores at
 * once and none finished inside the peer's SCTP patience — ICE connected
 * and then everything aborted before the data channel could open. The
 * group machinery stays so this is a one-line change if engines grow. */
private const val SUBS_PER_GROUP = 1
private const val SUB_STAGGER_MS = 1_200L

/** Wire attempt ids are group*WIRE_STRIDE+sub, keeping them monotonic per
 * link (the engine accepts increasing ids) with room for every sub. */
private const val WIRE_STRIDE = 8

/** How long a freshly created WebView bridge may take to announce ready
 * before it is recreated. The previous 30s deadline let a wedged bridge
 * stall every dial for half a minute per cycle with no recovery. */
private const val PEER_READY_TIMEOUT = 6_000L
private const val PEER_RECREATE_DELAY = 5_000L

/** A winner that proved once but has not echoed for this long is a
 * zombie (its JS peer froze without reporting down): reap it so the
 * group can redial instead of waiting forever on a dead peer. */
private const val WINNER_REAP_MS = 30_000L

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
    private val _bridgeState = MutableStateFlow("starting…")

    /** WebView RTC bridge health for debug display: ready/not-ready plus
     * the last pre-offer start failure, which is how a wedged bridge
     * shows up when no dial ever reaches the engine. */
    internal val bridgeState: StateFlow<String> = _bridgeState.asStateFlow()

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

        /** Live sub-attempts of the current dial group, racing in parallel.
         * The first to prove becomes [winner]; the rest are closed. */
        val subs = mutableListOf<Attempt>()
        var winner: Attempt? = null
        var groupEverProved = false

        /** Sub-attempts launched for the current group (staggered starts). */
        var launched = 0
        var nextLaunchAt = 0L

        /** Whether a dial group is currently constituted. Launching subs
         * requires this: after a group dies, `launched` resets at once
         * but the next group id is only assigned once the retry delay
         * elapses, and launching in between reused the dead group's id. */
        var groupActive = false
        var retryAt = 0L
        var retryDelay = RETRY_MIN

        fun wake() { changed.value += 1 }
    }

    private class Attempt(val id: Int, val wireId: Int, val startedAt: Long) {
        var provedAt: Long? = null
        var lastEchoAt: Long = 0

        /** Whether this sub's offer ever came back from the bridge. A sub
         * that dials out without one means the WebView never executed
         * the start command at all (wedged renderer, ready flag stale). */
        var offerSeen: Boolean = false

        /** When this sub's ICE first connected (0 = not yet). The dial
         * deadline counts from here when present, and no further subs
         * launch while one is connected: its DTLS/probe stage is the
         * likely winner and parallel handshakes only contend for CPU. */
        var iceConnectedAt: Long = 0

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
        private var peerReadyDeadline = 0L
        private var peerGeneration = 0
        private var preOfferFailures = 0
        private var lastStartError: String? = null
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
                _bridgeState.value = "down"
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

        /** Room diagnostics for logcat (`adb logcat -s aixodia-room`):
         * bridge life, launches, offers, proves, ICE states — everything
         * needed to follow a dial without the floating menu. Swallows
         * the not-mocked android Log stub under JVM unit tests. */
        private fun logRoom(message: String) {
            try {
                Log.d("aixodia-room", message)
            } catch (_: Throwable) {
            }
        }

        private fun handle(block: () -> Unit) = synchronized(lock) {
            if (failure != null) return@synchronized
            try {
                block()
            } catch (err: Throwable) {
                logRoom("session failed: $err")
                // Not just Exception: an Error escaping the tick loop used
                // to kill it silently, leaving a zombie connection (open
                // socket, ready bridge, no dials ever again). Tearing the
                // connection down lets the caller reconnect cleanly.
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
            // Channel-less controls first: they have no "ch" field, and
            // resolving a link for them used to throw before the type
            // dispatch could ignore them.
            if (message.getString("type") == "udp_endpoint") {
                logRoom("udp endpoint ${message.optString("addr")}")
                return
            }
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
                "answer", "ice", "down" -> {
                    val sub = link.subs.firstOrNull { it.wireId == message.getInt("attempt") }
                    if (sub != null) {
                        if (message.getString("type") == "down") {
                            removeSub(link, sub, notify = false)
                            endGroupIfDead(link)
                        } else if (peer?.post(message) != true) {
                            removeSub(link, sub, notify = true)
                            endGroupIfDead(link)
                        }
                    }
                }
                // Unknown controls are ignored, not fatal: the engine may
                // announce capabilities this build predates (e.g. the UDP
                // endpoint), and tearing the session down for one used to
                // loop connect/disconnect against newer engines.
                else -> logRoom("unknown control ignored: ${message.getString("type")}")
            }
        }

        private fun send(link: Link, stream: Int, kind: RoomKind, bytes: ByteString) {
            val seq = ++link.sent
            val packet = RoomPacket(link.channel, seq, stream, kind, bytes).encode()
            link.pending[seq] = packet
            val winner = link.winner?.takeIf { it.provedAt != null }
            if (winner != null) {
                val direct = control("packet", link).put("attempt", winner.wireId).put("bytes", packet.base64())
                if (peer?.post(direct) != true) {
                    removeSub(link, winner, notify = true)
                    endGroupIfDead(link)
                }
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

        /** Close one sub-attempt. If it was the winner, unacked packets
         * replay over the WebSocket (they may have been sent direct). */
        private fun removeSub(link: Link, sub: Attempt, notify: Boolean) {
            if (!link.subs.remove(sub)) return
            logRoom("remove sub ch=${link.channel.label} wire=${sub.wireId} notify=$notify winner=${link.winner === sub} everProved=${sub.everProved} offerSeen=${sub.offerSeen}")
            val wasWinner = link.winner === sub
            if (wasWinner) link.winner = null
            val down = control("down", link).put("attempt", sub.wireId)
            peer?.post(down)
            if (notify) sendControl(down)
            if (wasWinner && sub.everProved) {
                for (packet in link.pending.values.toList()) {
                    if (!sendWebSocket(packet)) break
                }
            }
            publishDirect()
        }

        /** A group whose sub-attempts all launched and all died schedules
         * the next group after the backoff; a live winner keeps it going. */
        private fun endGroupIfDead(link: Link) {
            if (link.subs.isNotEmpty() || link.winner != null || link.launched < SUBS_PER_GROUP) return
            link.launched = 0
            link.groupActive = false
            link.groupEverProved = false
            link.retryAt = now() + link.retryDelay
            link.retryDelay = (link.retryDelay * 2).coerceAtMost(RETRY_REDIAL_MAX)
        }

        /** Tear down the whole group (bridge lost): close every sub and
         * schedule the next group. */
        private fun killGroup(link: Link, notify: Boolean = true) {
            for (sub in link.subs.toList()) removeSub(link, sub, notify)
            link.retryAt = now() + link.retryDelay
            link.retryDelay = (link.retryDelay * 2).coerceAtMost(RETRY_REDIAL_MAX)
            link.launched = 0
            link.groupActive = false
            link.groupEverProved = false
            publishDirect()
        }

        /** Stop sending direct without giving up on the winner: unacked
         * packets go back over the WebSocket and the peer's probes keep
         * trying to reprove, so a hiccup costs seconds, not a redial. */
        private fun suspendDirect(link: Link, sub: Attempt) {
            if (link.winner !== sub || sub.provedAt == null) return
            logRoom("suspended ch=${link.channel.label} wire=${sub.wireId}")
            sub.provedAt = null
            for (packet in link.pending.values.toList()) {
                if (!sendWebSocket(packet)) break
            }
            publishDirect()
        }

        private fun publishDirect() {
            if (current !== this) return
            _directChannels.value = links
                .filter { it.winner?.provedAt != null }
                .map { it.channel.label }
                .toSet()
        }

        private fun publishBridge() {
            if (current !== this) return
            val text = buildString {
                append(if (peerReady) "ready" else "not ready")
                append(" · gen $peerGeneration")
                append(" · subs=${links.sumOf { it.subs.size }} launched=${links.sumOf { it.launched }}")
                if (preOfferFailures > 0) append(" · pre-offer fails $preOfferFailures")
                lastStartError?.let { append(" · $it") }
            }
            if (_bridgeState.value != text) {
                _bridgeState.value = text
                logRoom("bridge: $text")
            }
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
                peerReadyDeadline = now + PEER_READY_TIMEOUT
                publishBridge()
            }
            if (peer != null && !peerReady && now >= peerReadyDeadline) losePeer()
            if (!peerReady) return
            for (link in links) {
                // Start a new dial group when the previous one is gone.
                if (!link.groupActive && link.subs.isEmpty() && now >= link.retryAt) {
                    link.nextAttempt += 1
                    link.groupActive = true
                    link.groupEverProved = false
                    link.nextLaunchAt = now
                }
                // Launch staggered cold sub-attempts until one wins. The
                // stagger decorrelates each sub's NAT mapping roll and
                // spreads the transient CPU cost of punching.
                if (link.groupActive && link.winner == null && link.launched < SUBS_PER_GROUP &&
                    link.subs.none { it.iceConnectedAt > 0 } &&
                    now >= link.nextLaunchAt
                ) {
                    val sub = Attempt(
                        link.nextAttempt,
                        link.nextAttempt * WIRE_STRIDE + link.launched,
                        now,
                    )
                    link.subs += sub
                    link.launched += 1
                    link.nextLaunchAt = now + SUB_STAGGER_MS
                    logRoom("launch ch=${link.channel.label} wire=${sub.wireId} group=${link.nextAttempt}")
                    if (peer?.post(control("start", link).put("attempt", sub.wireId)) != true) {
                        removeSub(link, sub, notify = true)
                    }
                }
                for (sub in link.subs.toList()) {
                    val last = sub.provedAt
                    val deadlineStart = if (sub.iceConnectedAt > 0) sub.iceConnectedAt else sub.startedAt
                    if (last == null && !sub.everProved &&
                        now - deadlineStart >= DIAL_TIMEOUT
                    ) {
                        if (!sub.offerSeen) {
                            // The bridge never executed this start (no
                            // offer ever came back): a wedged renderer
                            // that still reports ready. Two in a row
                            // recreates the whole WebView.
                            preOfferFailures += 1
                            publishBridge()
                        }
                        removeSub(link, sub, notify = true)
                        if (preOfferFailures >= 2) {
                            losePeer()
                            return
                        }
                    } else if (last != null && now - last >= PROBE_TIMEOUT) {
                        suspendDirect(link, sub)
                    } else if (sub.everProved && last == null && sub.lastEchoAt > 0 &&
                        now - sub.lastEchoAt >= WINNER_REAP_MS
                    ) {
                        // Winner proved once, then went silent without a
                        // down report (frozen JS peer): reap it so the
                        // group redials instead of stalling forever.
                        removeSub(link, sub, notify = true)
                    }
                }
                endGroupIfDead(link)
            }
            publishBridge()
        }

        private fun peerEvent(message: JSONObject) {
            when (message.getString("type")) {
                "bridge" -> {
                    peerReady = true
                    publishBridge()
                    return
                }
                "unavailable" -> { losePeer(); return }
            }
            val link = link(message)
            if (message.getString("type") == "icestate") {
                logRoom(
                    "ice ch=${link.channel.label} wire=${message.optInt("attempt", -1)} " +
                        "ice=${message.optString("state")} conn=${message.optString("conn")}",
                )
                publishIceState(
                    link.channel.label,
                    "ice=${message.optString("state")} conn=${message.optString("conn")}",
                )
                if (message.optString("conn") == "connected") {
                    link.subs.firstOrNull { it.wireId == message.optInt("attempt", -1) }?.let { sub ->
                        if (sub.iceConnectedAt == 0L) sub.iceConnectedAt = now()
                    }
                }
                return
            }
            if (message.getString("type") == "startfailed") {
                // The bridge could not even create the peer for this
                // sub-attempt. Two in a row means the WebView itself is
                // wedged: recreate it instead of dialing into the void.
                lastStartError = message.optString("error").take(120).ifBlank { "unknown" }
                logRoom("startfailed ch=${link.channel.label} wire=${message.optInt("attempt", -1)} err=$lastStartError")
                preOfferFailures += 1
                link.subs.firstOrNull { it.wireId == message.optInt("attempt", -1) }?.let { sub ->
                    removeSub(link, sub, notify = true)
                    endGroupIfDead(link)
                }
                publishBridge()
                if (preOfferFailures >= 2) losePeer()
                return
            }
            val sub = link.subs.firstOrNull { it.wireId == message.getInt("attempt") } ?: return
            when (message.getString("type")) {
                "offer", "ice" -> {
                    if (message.getString("type") == "offer") {
                        if (!sub.offerSeen) {
                            logRoom("offer ch=${link.channel.label} wire=${sub.wireId}")
                        }
                        sub.offerSeen = true
                        if (preOfferFailures > 0) {
                            preOfferFailures = 0
                            publishBridge()
                        }
                    }
                    sendControl(message)
                }
                "proved" -> {
                    logRoom("proved ch=${link.channel.label} wire=${sub.wireId} (direct data channel echo)")
                    sub.provedAt = now()
                    sub.lastEchoAt = now()
                    sub.everProved = true
                    link.groupEverProved = true
                    link.retryDelay = RETRY_MIN
                    if (link.winner == null) {
                        // First to prove wins the group; close the losers
                        // so only the punched path keeps consuming probes.
                        link.winner = sub
                        for (other in link.subs.filter { it !== sub }) {
                            removeSub(link, other, notify = true)
                        }
                    } else if (link.winner !== sub) {
                        removeSub(link, sub, notify = true)
                    }
                    publishDirect()
                }
                "suspended" -> suspendDirect(link, sub)
                "down" -> {
                    removeSub(link, sub, notify = true)
                    endGroupIfDead(link)
                }
                "packet" -> {
                    val packet = try {
                        message.getString("bytes").decodeBase64()?.let(RoomPacket::decode)
                    } catch (_: IOException) {
                        null
                    }
                    if (packet?.channel == link.channel) receive(link, packet)
                    else {
                        removeSub(link, sub, notify = true)
                        endGroupIfDead(link)
                    }
                }
            }
        }

        private fun losePeer() {
            logRoom("bridge lost, recreating WebView")
            peerGeneration += 1
            peer?.close()
            peer = null
            peerReady = false
            peerRetryAt = now() + PEER_RECREATE_DELAY
            links.forEach { killGroup(it) }
            publishBridge()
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

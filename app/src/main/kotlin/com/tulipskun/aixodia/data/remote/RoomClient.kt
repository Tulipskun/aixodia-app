package com.tulipskun.aixodia.data.remote

import android.content.Context
import android.util.Log
import java.io.IOException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.spec.IvParameterSpec
import javax.crypto.spec.SecretKeySpec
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
import okio.ByteString.Companion.toByteString
import org.json.JSONObject

private const val CONNECT_TIMEOUT = 20_000L

/** The engine closed the room with this when another device holds it. */
private const val CLOSE_OCCUPIED = 4000

/** The engine closed the room with this when a takeover replaced us. */
private const val CLOSE_REPLACED = 4001

// A never-proved attempt whose sprayed window missed cannot succeed on
// retry within the same dial — the candidates are fixed — so redial
// sooner (each redial re-gathers and rolls a fresh NAT delta) instead
// of sitting out a minute per attempt.
private const val DIAL_TIMEOUT = 15_000L
private const val PROBE_TIMEOUT = 7_000L
private const val RETRY_MIN = 2_000L
private const val RETRY_MAX = 30_000L
private const val RETRY_REDIAL_MAX = 5_000L

/** Sub-attempts per transported path: sub 0 is the exact-pair dial, sub 1
 * the same group's sprayed retry. A NAT whose exact pair misses (the
 * provider hands out an endpoint-dependent mapping, so the STUN port is
 * not the port the peer can reach) used to wait out the whole dial
 * deadline before the first spray, which is what made punching take
 * 15s+ per attempt. Sub 1 only launches while sub 0 has not connected,
 * so the two handshakes never race each other on the engine's ~1.5
 * cores — 3 subs per channel was what aborted those handshakes. */
private const val SUBS_PER_GROUP = 2
private const val SUB_STAGGER_MS = 2_000L

/** The paths dialed for the whole room. Slot 0 carries traffic, slot 1 is
 * a punched spare: it proves, then sits idle with only its probes, so a
 * dead path is a switch instead of a redial and a 15s stall. Dialing one
 * path per channel is what made rpc — the busiest channel — the one that
 * had to win its own handshake, and left it alone on the WebSocket while
 * term and screen were direct. Replenishing is automatic: a slot whose
 * winner dies schedules its next group after the backoff. */
private val TRANSPORT_SLOTS = listOf(RoomChannel.RPC, RoomChannel.TERM)

/** Delay between the two paths starting their first dial. Two simultaneous
 * DTLS/SCTP handshakes on the engine's ~1.5 cores contend; staggering keeps
 * both dials real instead of aborting one. */
private const val CHANNEL_STAGGER_MS = 600L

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
private const val UDP_DATA_STALL_MS = 4_000L
private const val UDP_STALL_BACKOFF_MS = 15_000L

internal fun interface RoomRtcFactory {
    fun create(receive: (String) -> Unit): RoomRtc
}

internal interface RoomRtc {
    fun post(command: JSONObject): Boolean
    fun close()
}

internal class RoomUpgradeException(val status: Int) : IOException("Room upgrade: HTTP $status")

/** Another device holds the room session; entering needs a confirmed takeover. */
internal class RoomOccupiedException : IOException("Another device holds the session")

/** One authenticated WebSocket owns the lifetime of every logical stream. */
class RoomClient internal constructor(
    private val client: OkHttpClient,
    private val rtcFactory: RoomRtcFactory? = null,
    /** Whether one engine's address may be dialed directly; asked once per
     * connection, so a change of setting lands on the next dial. */
    private val directAllowed: (String) -> Boolean = { true },
) {
    constructor(
        context: Context,
        directAllowed: (String) -> Boolean = { true },
    ) : this(
        OkHttpClient.Builder()
            .dns(ReachableDns)
            .connectTimeout(CONNECT_TIMEOUT, TimeUnit.MILLISECONDS)
            .pingInterval(20, TimeUnit.SECONDS)
            .followRedirects(false)
            .build(),
        RoomRtcFactory { WebViewRoomRtc(context.applicationContext, it) },
        directAllowed,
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
    private val _punchTimes = MutableStateFlow<Map<String, Long>>(emptyMap())

    /** How long each channel took from dial start to its first direct proof, in ms, for debug display. */
    internal val punchTimes: StateFlow<Map<String, Long>> = _punchTimes.asStateFlow()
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

    /** The user declined the takeover: stay off this engine until they act
     * again, instead of redialing into the occupied answer on a timer. */
    internal fun stayOffline() = synchronized(lock) {
        rejected = null
        current?.stop(IOException("Session belongs to another device"))
        _state.value = ConnState.OFFLINE
    }

    /** The user confirmed taking the session from the other device: redial
     * declaring the takeover, which makes the engine evict the holder. */
    internal suspend fun takeOver(base: String, token: String) {
        connection(base, "Bearer $token", takeover = true, force = true)
    }

    internal suspend fun open(base: String, authorization: String, channel: RoomChannel, metadata: JSONObject): RoomStream {
        val bytes = metadata.toString().encodeUtf8()
        if (bytes.size > ROOM_MAX_PAYLOAD) throw IOException("Room stream metadata is too large")
        return connection(base, authorization).open(channel, bytes)
    }

    private suspend fun connection(
        base: String,
        authorization: String,
        takeover: Boolean = false,
        force: Boolean = false,
    ): Connection {
        val endpoint = roomUrl(base) ?: throw IOException("Invalid engine address")
        val connection = synchronized(lock) {
            rejected?.let {
                if (it.endpoint == endpoint && it.authorization == authorization) throw it.failure
                rejected = null
            }
            // A confirmed takeover replaces whatever holds the session, so a
            // live connection (or the OCCUPIED answer that stopped the last
            // dial) must not short-circuit the redial.
            current?.takeIf {
                !force && it.endpoint == endpoint && it.authorization == authorization
            }
                ?: Connection(endpoint, authorization, takeover, directAllowed(base)).also { next ->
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

        /** When the current group started dialing; provedAt - this is the
         * punch time reported in the log. */
        var groupStartedAt = 0L

        fun wake() { changed.value += 1 }
    }

    private class Attempt(val id: Int, val wireId: Int, val startedAt: Long) {
        var provedAt: Long? = null
        var lastEchoAt: Long = 0

        /** Whether this sub's offer ever came back from the bridge. A sub
         * that dials out without one means the WebView never executed
         * the start command at all (wedged renderer, ready flag stale). */
        var offerSeen: Boolean = false

        /** Local ICE candidates the bridge reported for this sub, so the
         * log can tell "WebView emitted none" from "engine received none". */
        var localCandidates: Int = 0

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

    private inner class Connection(
        val endpoint: HttpUrl,
        val authorization: String,
        private val takeover: Boolean,
        /** Whether this connection may punch a direct path at all. When false
         * no peer bridge is created, no dial group starts and the engine's UDP
         * endpoint is ignored: every channel rides the room WebSocket, which is
         * the path that already carries them when a punch fails. */
        private val direct: Boolean,
    ) : WebSocketListener(), RoomStream.Transport {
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

        // Direct UDP transport (magicsock-lite): one socket for all
        // channels, keyed from the session token. The engine's fixed
        // port is announced over the room socket; we HELLO it, it
        // learns our address from the packet source, and traffic flows
        // there ahead of WebRTC and the WebSocket.
        private var udpSocket: DatagramSocket? = null
        @Volatile private var udpEndpoint: InetSocketAddress? = null
        @Volatile private var udpLastRxAt: Long = 0
        @Volatile private var udpProvedFlag: Boolean = false
    @Volatile private var udpDataPendingSince: Long = 0L
    @Volatile private var udpBackoffUntil: Long = 0L
        private val udpRandom = SecureRandom()
        private val udpSendCounter = java.util.concurrent.atomic.AtomicLong(1)
        private val udpFragSeq = java.util.concurrent.atomic.AtomicInteger(1)
        private val startedAt = now()

        fun start() {
            val request = Request.Builder()
                .url(endpoint)
                .header("Authorization", authorization)
                .apply { if (takeover) header("x-aixodia-takeover", "1") }
                .build()
            socket = client.newWebSocket(request, this)
            publishDirect()
            if (direct) {
                // Stagger each transported path's first dial (see
                // CHANNEL_STAGGER_MS).
                transportSlots().forEachIndexed { index, link ->
                    link.retryAt = now() + index * CHANNEL_STAGGER_MS
                }
                // Load the WebView bridge alongside the WebSocket handshake
                // instead of on the first tick after hello: its cold start was
                // dead time in front of every dial.
                createPeer()
            }
            scope.launch {
                while (synchronized(lock) { failure == null }) {
                    delay(500)
                    handle(::tick)
                }
            }
        }

        private fun createPeer() {
            if (!direct || peer != null || rtcFactory == null || now() < peerRetryAt) return
            val generation = ++peerGeneration
            peer = rtcFactory.create { message ->
                handle {
                    if (generation == peerGeneration) peerEvent(JSONObject(message))
                }
            }
            peerRetryAt = now() + RETRY_MAX
            peerReadyDeadline = now() + PEER_READY_TIMEOUT
            publishBridge()
        }

        fun stop(error: IOException, closeCode: Int? = null) {
            if (failure != null) return
            failure = error
            logRoom("room stop: $error cause=${error.cause}")
            if (current === this) {
                current = null
                _directChannels.value = emptySet()
                _iceStates.value = emptyMap()
                _punchTimes.value = emptyMap()
                _bridgeState.value = "down"
                _state.value = when {
                    error is RoomUpgradeException && isAuthFailure(error.status) -> {
                        rejected = Rejected(endpoint, authorization, error)
                        ConnState.AUTH_FAILED
                    }
                    error is RoomOccupiedException -> ConnState.OCCUPIED
                    else -> ConnState.OFFLINE
                }
            }
            hello.completeExceptionally(error)
            peer?.close()
            peer = null
            udpSocket?.close()
            udpSocket = null
            udpLastRxAt = 0
            udpProvedFlag = false
        udpDataPendingSince = 0L
        udpBackoffUntil = 0L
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
            val error = when (code) {
                CLOSE_OCCUPIED -> RoomOccupiedException()
                CLOSE_REPLACED -> IOException("Another device took the session")
                else -> IOException("Room socket closed ($code)")
            }
            stop(error, if (code == 1005) 1000 else code)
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
                // A direct transport was not asked for: the announcement is
                // read and dropped, so no socket is opened and udpActive()
                // stays false for the life of this connection.
                if (direct) startUdp(message.optString("addr"))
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
            // Files never need low latency: always WebSocket, so bulk
            // transfers cannot head-of-line block interactive channels.
            if (link.channel == RoomChannel.FILES) {
                sendWebSocket(packet)
                return
            }
            if (udpActive() && sendUdpPacket(packet)) {
                return
            }
            // One punched path carries every channel (the frame names its
            // own channel), so a packet rides whichever slot is proved —
            // this channel's own slot first, then any other. Nothing proved
            // means the WebSocket carries it.
            val transport = transportFor(link.channel)
            val winner = transport?.winner?.takeIf { it.provedAt != null }
            if (transport != null && winner != null) {
                val direct = control("packet", transport)
                    .put("attempt", winner.wireId)
                    .put("bytes", packet.base64())
                if (peer?.post(direct) != true) {
                    removeSub(transport, winner, notify = true)
                    endGroupIfDead(transport)
                }
            } else {
                sendWebSocket(packet)
            }
        }

        /** The two paths dialed for the whole room: the first carries
         * traffic, the second is a punched spare kept warm by its own probes
         * so a dead path is a switch, not a redial. */
        private fun transportSlots(): List<Link> = TRANSPORT_SLOTS.map { links[it.ordinal] }

        /** Which punched path a channel should ride. A slot's own path is
         * preferred so a room that still has an engine dialing per channel
         * behaves as before; otherwise any proved path will do. */
        private fun transportFor(channel: RoomChannel): Link? {
            val own = links[channel.ordinal]
            if (own in transportSlots() && own.winner?.provedAt != null) return own
            return transportSlots().firstOrNull { it.winner?.provedAt != null }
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
            if (wasWinner) {
                link.winner = null
                // A group whose winner proved is spent: its redial is a new
                // group (a fresh attempt id and a fresh NAT delta), not
                // another sub of the old one.
                if (sub.everProved) link.launched = SUBS_PER_GROUP
            }
            val down = control("down", link).put("attempt", sub.wireId)
            peer?.post(down)
            if (notify) sendControl(down)
            if (wasWinner && sub.everProved) replayAll()
            publishDirect()
        }

        /** A proved path carried every channel's packets, so one that dies
         * replays every channel's unacknowledged journal — the engine drops
         * whatever it already saw by sequence number. */
        private fun replayAll() {
            for (each in links) {
                for (packet in each.pending.values.toList()) {
                    if (!sendWebSocket(packet)) return
                }
            }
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
            replayAll()
            publishDirect()
        }

        private fun publishDirect() {
            if (current !== this) return
            // A proved slot carries every channel, so one path makes them
            // all direct; the spare keeps that true when the first one dies.
            val udp = udpActive()
            val punched = transportSlots().any { it.winner?.provedAt != null }
            _directChannels.value = links
                .filter { it.channel != RoomChannel.FILES && (udp || punched) }
                .map { it.channel.label }
                .toSet()
        }

        private fun udpActive(): Boolean =
        now() >= udpBackoffUntil && udpLastRxAt > 0 && now() - udpLastRxAt < 15_000

        @Volatile private var cachedUdpKeyPair: Pair<String, ByteArray>? = null

    private fun udpKey(): ByteArray {
            val token = authorization.removePrefix("Bearer ").trim()
        val cached = cachedUdpKeyPair
        if (cached != null && cached.first == token) return cached.second
        val derived = MessageDigest.getInstance("SHA-256")
                .digest(token.toByteArray(Charsets.UTF_8) + "aixodia-udp-v1".toByteArray(Charsets.UTF_8))
        cachedUdpKeyPair = token to derived
        return derived
        }

        private fun startUdp(addrText: String) {
            val parts = addrText.split(":")
            if (parts.size != 2) {
                logRoom("udp endpoint unparsable: $addrText")
                return
            }
            val port = parts[1].toIntOrNull() ?: return
            val endpoint = try {
                InetSocketAddress(InetAddress.getByName(parts[0]), port)
            } catch (err: Exception) {
                logRoom("udp endpoint resolve failed: ${err.message}")
                return
            }
            udpEndpoint = endpoint
            logRoom("udp endpoint $endpoint")
            if (udpSocket == null) {
                try {
                    udpSocket = DatagramSocket().apply {
                    soTimeout = 200
                    runCatching { receiveBufferSize = 256 * 1024 }
                    runCatching { sendBufferSize = 256 * 1024 }
                }
                    udpSendCounter.set((udpRandom.nextLong() and 0x3FFFFFFFFFFFFFFFL) or 1L)
                } catch (err: Exception) {
                    logRoom("udp socket failed: ${err.message}")
                    return
                }
                Thread({ udpLoop() }, "aixodia-udp").apply { isDaemon = true }.start()
            }
        }

        private fun udpSeal(
            kind: Byte,
            payload: ByteArray,
            fragId: Int = 0,
            fragIndex: Int = 0,
            fragCount: Int = 1,
        ): ByteArray? {
            return try {
                val nonce = ByteArray(12).also { udpRandom.nextBytes(it) }
                val cipher = Cipher.getInstance("ChaCha20-Poly1305")
                cipher.init(Cipher.ENCRYPT_MODE, SecretKeySpec(udpKey(), "ChaCha20-Poly1305"), IvParameterSpec(nonce))
                val counter = udpSendCounter.getAndIncrement()
                val plain = ByteArray(18 + payload.size)
                plain[0] = 0xA1.toByte()
                plain[1] = kind
                var o = 2
                for (shift in 56 downTo 0 step 8) { plain[o++] = (counter shr shift).toByte() }
                for (shift in 24 downTo 0 step 8) { plain[o++] = (fragId shr shift).toByte() }
                for (shift in 8 downTo 0 step 8) { plain[o++] = (fragIndex shr shift).toByte() }
                for (shift in 8 downTo 0 step 8) { plain[o++] = (fragCount shr shift).toByte() }
                payload.copyInto(plain, o)
                nonce + cipher.doFinal(plain)
            } catch (err: Exception) {
                logRoom("udp seal failed: ${err.message}")
                null
            }
        }

        private fun udpOpen(data: ByteArray, length: Int): UdpFrame? {
            return try {
                if (length <= 12 + 16) return null
                val nonce = data.copyOfRange(0, 12)
                val cipher = Cipher.getInstance("ChaCha20-Poly1305")
                cipher.init(Cipher.DECRYPT_MODE, SecretKeySpec(udpKey(), "ChaCha20-Poly1305"), IvParameterSpec(nonce))
                val plain = cipher.doFinal(data, 12, length - 12)
                if (plain.size < 18 || plain[0] != 0xA1.toByte()) {
                    null
                } else {
                    var counter = 0L
                    for (i in 2 until 10) counter = (counter shl 8) or (plain[i].toLong() and 0xFF)
                    var fragId = 0
                    for (i in 10 until 14) fragId = (fragId shl 8) or (plain[i].toInt() and 0xFF)
                    val fragIndex = ((plain[14].toInt() and 0xFF) shl 8) or (plain[15].toInt() and 0xFF)
                    val fragCount = ((plain[16].toInt() and 0xFF) shl 8) or (plain[17].toInt() and 0xFF)
                    UdpFrame(plain[1], counter, fragId, fragIndex, fragCount, plain.copyOfRange(18, plain.size))
                }
            } catch (err: Exception) {
                null
            }
        }

        private fun parseXorMapped(data: ByteArray, length: Int): String? {
            var off = 20
            while (off + 4 <= length) {
                val type = ((data[off].toInt() and 0xFF) shl 8) or (data[off + 1].toInt() and 0xFF)
                val len = ((data[off + 2].toInt() and 0xFF) shl 8) or (data[off + 3].toInt() and 0xFF)
                val body = off + 4
                if (type == 0x0020 && len >= 8 && body + 8 <= length && (data[body + 1].toInt() and 0xFF) == 1) {
                    val xport = ((data[body + 2].toInt() and 0xFF) shl 8) or (data[body + 3].toInt() and 0xFF)
                    val port = xport xor 0x2112
                    val ip = ByteArray(4) { i -> (data[body + 4 + i].toInt() xor (0x2112A442 ushr (24 - 8 * i))).toByte() }
                    return "${InetAddress.getByAddress(ip).hostAddress}:$port"
                }
                off += 4 + len + ((4 - len % 4) % 4)
            }
            return null
        }

        private fun udpSendTo(addr: InetSocketAddress, kind: Byte, payload: ByteArray) {
            val datagram = udpSeal(kind, payload) ?: return
            try {
                udpSocket?.send(DatagramPacket(datagram, datagram.size, addr))
            } catch (err: Exception) {
                // Socket closing is normal shutdown; anything else is transient loss.
                if (udpSocket?.isClosed() != true) logRoom("udp send failed: ${err.message}")
            }
        }

        private fun sendUdpPacket(packet: ByteString): Boolean {
        if (packet.size > MAX_UDP_ASSEMBLED) return false
            val endpoint = udpEndpoint ?: return false
            val socket = udpSocket ?: return false
            val bytes = packet.toByteArray()
            return try {
                if (bytes.size <= 1200) {
                    val datagram = udpSeal(3, bytes) ?: return false
                    socket.send(DatagramPacket(datagram, datagram.size, endpoint))
                } else {
                    val fragId = udpFragSeq.getAndIncrement()
                    val count = (bytes.size + 1199) / 1200
                    var offset = 0
                    var index = 0
                    while (offset < bytes.size) {
                        val end = minOf(offset + 1200, bytes.size)
                        val chunk = bytes.copyOfRange(offset, end)
                        val datagram = udpSeal(3, chunk, fragId, index, count) ?: return false
                        socket.send(DatagramPacket(datagram, datagram.size, endpoint))
                        offset = end
                        index++
                    }
                }
            if (udpDataPendingSince == 0L) udpDataPendingSince = now()
                true
            } catch (err: Exception) {
                logRoom("udp data send failed: ${err.message}")
                false
            }
        }

        private fun udpLoop() {
            val socket = udpSocket ?: return
            val buffer = ByteArray(65_536)
            val window = ReplayWindow()
            val frags = HashMap<Int, UdpFrag>()
            var nextHelloAt = 0L
            val helloPayload = ByteArray(8).also { udpRandom.nextBytes(it) }
            // STUN from this very socket: our mapped endpoint is what the
            // engine must prime. Our NAT can hand out a different public
            // port per destination flow, so the report is refreshed until
            // the path proves — a stale report is a missed endpoint.
            var nextReportAt = 0L
        var stunTxn: ByteArray? = null
            while (!socket.isClosed) {
              try {
                val nowMs = now()
                if (!udpProvedFlag && nowMs >= nextReportAt) {
                    nextReportAt = nowMs + 5_000
                    try {
                        val txn = ByteArray(12).also { udpRandom.nextBytes(it) }
                        val request = ByteArray(20)
                        request[1] = 1
                        request[4] = 0x21
                        request[5] = 0x12
                        request[6] = 0xA4.toByte()
                        request[7] = 0x42.toByte()
                        txn.copyInto(request, 8)
                        val server = InetSocketAddress(InetAddress.getByName("stun.l.google.com"), 19302)
                        stunTxn = txn
                        socket.send(DatagramPacket(request, request.size, server))
                    } catch (err: Exception) {
                        if (!socket.isClosed) logRoom("udp peer stun failed: ${err.message}")
                    }
                }
                val endpoint = udpEndpoint
                if (endpoint != null && nowMs >= nextHelloAt) {
                    if (udpLastRxAt == 0L) {
                        udpSendTo(endpoint, 1, helloPayload)
                        nextHelloAt = nowMs + 1_000
                    } else {
                        udpSendTo(endpoint, 4, helloPayload)
                        nextHelloAt = nowMs + 2_000
                    }
                }
                val packet = DatagramPacket(buffer, buffer.size)
                try {
                    socket.receive(packet)
                } catch (_: SocketTimeoutException) {
                    continue
                } catch (err: Exception) {
                    if (socket.isClosed) break
                    logRoom("udp recv failed: ${err.message}")
                    continue
                }
                // Source PORT deliberately not matched to the published
                // endpoint: the engine NAT's mapping for us can differ
                // per destination, so its spray arrives from a different
                // port than the announced one. The IP must match; the
                val activeTxn = stunTxn
                if (activeTxn != null && packet.length >= 20 && buffer[0] == 0x01.toByte() && buffer[1] == 0x01.toByte() && buffer[4] == 0x21.toByte() && buffer[5] == 0x12.toByte() && buffer[6] == 0xA4.toByte() && buffer[7] == 0x42.toByte() && activeTxn.indices.all { buffer[8 + it] == activeTxn[it] }) {
                    stunTxn = null
                    val mapped = parseXorMapped(buffer, packet.length)
                    if (mapped != null && !udpProvedFlag) {
                        logRoom("udp peer srflx $mapped")
                        sendControl(JSONObject().put("type", "udp_peer").put("ch", "rpc").put("addr", mapped))
                    }
                    continue
                }
                // AEAD decryption below is the authentication.
                if (endpoint == null || packet.address != endpoint.address) continue
                val frame = udpOpen(packet.data, packet.length) ?: continue
                if (!window.accept(frame.counter)) {
                    logRoom("udp replay dropped counter=${frame.counter}")
                    continue
                }
                val kind = frame.kind
                val payload = frame.payload
                // Learn the engine endpoint from the authenticated packet
                // source (ICE-style endpoint learning): the port the
                // engine's NAT actually used for this flow can differ
                // from the STUN-published port, and replies/pings must
                // return along the flow that was just primed.
                val source = InetSocketAddress(packet.address, packet.port)
                if (udpEndpoint != source) udpEndpoint = source
                udpLastRxAt = now()
                    if (!udpProvedFlag && now() >= udpBackoffUntil) {
                    udpProvedFlag = true
                    handle {
                        logRoom("udp proved via kind=$kind from ${packet.address}:${packet.port}")
                        links.forEach { killGroup(it) }
                        publishDirect()
                    }
                }
                when (kind.toInt()) {
                    1 -> udpSendTo(source, 2, payload)
                    3 -> {
                        val whole = reassembleUdp(frags, frame, now())
                        if (whole != null) {
                                udpDataPendingSince = 0L
                            handle {
                                val decoded = try {
                                    RoomPacket.decode(whole.toByteString())
                                } catch (_: Exception) {
                                    null
                                }
                                if (decoded != null) receive(links[decoded.channel.ordinal], decoded)
                            }
                        }
                    }
                }
              } catch (err: Exception) {
                if (socket.isClosed) break
                logRoom("udp loop iteration failed: ${err.message}")
              }
            }
        }

        private fun reassembleUdp(
            frags: HashMap<Int, UdpFrag>,
            frame: UdpFrame,
            nowMs: Long,
        ): ByteArray? {
        if (frame.fragCount <= 0 || frame.fragCount > 64 || frame.fragIndex < 0 || frame.fragIndex >= frame.fragCount) return null
        if (frame.fragCount == 1) return if (frame.payload.size <= MAX_UDP_ASSEMBLED) frame.payload else null
            frags.entries.removeIf { it.value.expiresAtMs < nowMs }
            val buf = frags.getOrPut(frame.fragId) {
                UdpFrag(frame.fragCount, expiresAtMs = nowMs + 5_000)
            }
            if (buf.count != frame.fragCount) {
                frags.remove(frame.fragId)
                return null
            }
            buf.expiresAtMs = nowMs + 5_000
            buf.chunks[frame.fragIndex] = frame.payload
        if (buf.chunks.values.sumOf { it.size } > MAX_UDP_ASSEMBLED) {
            frags.remove(frame.fragId)
            return null
        }
            if (buf.chunks.size < frame.fragCount) return null
            frags.remove(frame.fragId)
            val out = java.io.ByteArrayOutputStream()
            for (i in 0 until frame.fragCount) {
                out.write(buf.chunks[i] ?: return null)
            }
            return out.toByteArray()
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
            if (peer == null) createPeer()
            if (peer != null && !peerReady && now >= peerReadyDeadline) losePeer()
            if (!peerReady) return
            for (link in transportSlots()) {
                // Start a new dial group when the previous one is gone.
                if (!link.groupActive && link.subs.isEmpty() && now >= link.retryAt) {
                    link.nextAttempt += 1
                    link.groupActive = true
                    link.groupEverProved = false
                    link.groupStartedAt = now
                    link.nextLaunchAt = now
                }
                // Launch staggered cold sub-attempts until one wins. The
                // stagger decorrelates each sub's NAT mapping roll and
                // spreads the transient CPU cost of punching.
                if (!udpActive() && link.groupActive && link.winner == null && link.launched < SUBS_PER_GROUP &&
                    link.subs.none { it.iceConnectedAt > 0 } &&
                    now >= link.nextLaunchAt
                ) {
                    val index = link.launched
                    val sub = Attempt(
                        link.nextAttempt,
                        link.nextAttempt * WIRE_STRIDE + index,
                        now,
                    )
                    link.subs += sub
                    link.launched += 1
                    link.nextLaunchAt = now + SUB_STAGGER_MS
                    logRoom("launch ch=${link.channel.label} wire=${sub.wireId} group=${link.nextAttempt} sub=$index")
                    // Sub 0 checks the exact candidates — the pair that
                    // matched on a port-preserving NAT. Later subs and later
                    // groups spray the port neighbourhood around them.
                    val start = control("start", link)
                        .put("attempt", sub.wireId)
                        .put("spray", index > 0 || link.nextAttempt > 1)
                    if (peer?.post(start) != true) {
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
        if (udpDataPendingSince > 0L && now() - udpDataPendingSince >= UDP_DATA_STALL_MS) {
            logRoom("udp data stalled, falling back")
            udpDataPendingSince = 0L
            udpProvedFlag = false
            udpLastRxAt = 0L
            udpBackoffUntil = now() + UDP_STALL_BACKOFF_MS
            replayAll()
        } else if (udpProvedFlag && !udpActive()) {
                udpProvedFlag = false
                logRoom("udp lapsed, direct path suspended")
            replayAll()
            }
            publishDirect()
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
                if (message.optString("state") == "connected" || message.optString("conn") == "connected") {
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
                    } else {
                        sub.localCandidates += 1
                    }
                    sendControl(message)
                }
                "proved" -> {
                    sub.provedAt = now()
                    sub.lastEchoAt = now()
                    val punch = if (!sub.everProved) " punch=${sub.provedAt!! - link.groupStartedAt}ms" else ""
                    logRoom("proved ch=${link.channel.label} wire=${sub.wireId} (direct data channel echo)$punch")
                    if (!sub.everProved) {
                        val ms = sub.provedAt!! - link.groupStartedAt
                        _punchTimes.value = _punchTimes.value + (link.channel.label to ms)
                    }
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
                    // The frame names its own channel: a punched path is not
                    // tied to the channel whose slot dialed it.
                    if (packet != null) receive(links[packet.channel.ordinal], packet)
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
        private const val MAX_UDP_ASSEMBLED = 65_536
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


private class UdpFrag(
    val count: Int,
    val chunks: MutableMap<Int, ByteArray> = HashMap(),
    var expiresAtMs: Long,
)

private class UdpFrame(
    val kind: Byte,
    val counter: Long,
    val fragId: Int,
    val fragIndex: Int,
    val fragCount: Int,
    val payload: ByteArray,
)

/** Sliding replay window over sender counters: newest wins, unseen
 * counters within the previous 64 still accept, replays drop. */
private class ReplayWindow {
    private var initialized: Boolean = false
    private var max: Long = 0
    private var seen: Long = 0

    fun accept(counter: Long): Boolean {
        if (!initialized) {
            initialized = true
            max = counter
            seen = 1L
            return true
        }
        if (java.lang.Long.compareUnsigned(counter, max) > 0) {
            val delta = counter - max
            seen = if (java.lang.Long.compareUnsigned(delta, 64L) >= 0) 1L else (seen shl delta.toInt()) or 1L
            max = counter
            return true
        }
        val back = max - counter
        if (java.lang.Long.compareUnsigned(back, 64L) >= 0) return false
        val bit = 1L shl back.toInt()
        if (seen and bit != 0L) return false
        seen = seen or bit
        return true
    }
}

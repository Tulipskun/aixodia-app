package com.tulipskun.aixodia.data.remote

import java.io.IOException
import java.net.SocketTimeoutException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.Headers
import okhttp3.MediaType.Companion.toMediaTypeOrNull
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import okio.Buffer
import okio.ByteString
import okio.ByteString.Companion.encodeUtf8
import okio.Sink
import okio.Timeout
import okio.buffer
import org.json.JSONArray
import org.json.JSONObject

private const val RESPONSE_TIMEOUT = 90_000L
private const val MAX_INPUT_MESSAGE = 1 shl 20
private const val MAX_SCREEN_MESSAGE = 16 shl 20

/** Finite API calls retain their HTTP status, headers and OkHttp request/response types. */
internal fun interface EngineRequests {
    suspend fun execute(base: String, request: Request): Response
}

internal suspend fun RoomClient.execute(base: String, request: Request): Response = exchange(base, request) { reply ->
    val body = Buffer()
    while (true) body.write(reply.next() ?: break)
    Response.Builder().request(request).protocol(Protocol.HTTP_1_1)
        .code(reply.code).message("").headers(reply.headers)
        .body(body.readByteString().toResponseBody(reply.headers["Content-Type"]?.toMediaTypeOrNull()))
        .build()
}

/** A body is read as it arrives; leaving the block cancels just this stream. */
internal suspend fun <T> RoomClient.exchange(
    base: String,
    request: Request,
    read: suspend (RoomResponse) -> T,
): T = coroutineScope {
    val prefix = RoomClient.roomUrl(base)?.encodedPath?.removeSuffix("/room")
        ?: throw IOException("Invalid engine address")
    val relative = request.url.encodedPath.removePrefix(prefix)
    val target = relative + (request.url.encodedQuery?.let { "?$it" } ?: "")
    val channel = if (relative == "/api/files" || relative.startsWith("/api/files/")) RoomChannel.FILES else RoomChannel.RPC
    val body = request.body
    val headers = request.headers.newBuilder().removeAll("Authorization")
    if (body != null) {
        body.contentType()?.let { headers.set("Content-Type", it.toString()) }
        body.contentLength().takeIf { it >= 0 }?.let { headers.set("Content-Length", it.toString()) }
    }
    val pairs = JSONArray()
    for ((key, value) in headers.build()) pairs.put(JSONArray().put(key).put(value))
    val metadata = JSONObject().put("method", request.method).put("path", target)
        .put("headers", pairs).put("body", body != null)
    val stream = open(base, request.header("Authorization").orEmpty(), channel, metadata)
    val upload = body?.let {
        launch(Dispatchers.IO) {
            try {
                stream.writeBody(it)
            } catch (err: IOException) {
                // Rejections can arrive while the origin still has an unread request body.
                if (!stream.remoteEnded) throw err
            }
        }
    }
    try {
        // An upload can take longer than a request for headers. Start the
        // response deadline after its last chunk, but still read early replies.
        val deadline = launch {
            upload?.join()
            delay(RESPONSE_TIMEOUT)
            stream.close(SocketTimeoutException("Engine did not return room response headers"))
        }
        val opening = try {
            stream.next() ?: throw IOException("Engine ended the room stream without response headers")
        } finally {
            deadline.cancel()
        }
        if (opening.kind != RoomKind.OPEN) throw IOException("Expected room response headers")
        val response = JSONObject(opening.bytes.utf8())
        val received = Headers.Builder()
        val values = response.getJSONArray("headers")
        for (i in 0 until values.length()) {
            val pair = values.getJSONArray(i)
            received.addUnsafeNonAscii(pair.getString(0), pair.getString(1))
        }
        read(RoomResponse(response.getInt("status"), received.build(), stream))
    } finally {
        upload?.cancel()
        stream.close()
    }
}

internal class RoomResponse(val code: Int, val headers: Headers, private val stream: RoomStream) {
    val isSuccessful: Boolean get() = code in 200..299
    val contentLength: Long get() = headers["Content-Length"]?.toLongOrNull() ?: -1

    suspend fun next(timeoutMs: Long = RESPONSE_TIMEOUT): ByteString? {
        val packet = stream.next(timeoutMs) ?: return null
        if (packet.kind != RoomKind.DATA) throw IOException("Expected room response body")
        return packet.bytes
    }

    suspend fun text(): String {
        val body = Buffer()
        while (true) body.write(next() ?: break)
        return body.readUtf8()
    }
}

/** RequestBody writes on an IO thread and waits for both room windows before reading more. */
private suspend fun RoomStream.writeBody(body: RequestBody) {
    val job = currentCoroutineContext().job
    val sink = object : Sink {
        override fun write(source: Buffer, byteCount: Long) = runBlocking(job) {
            var remaining = byteCount
            while (remaining > 0) {
                val count = minOf(remaining, ROOM_MAX_PAYLOAD.toLong())
                writePacket(RoomKind.DATA, source.readByteString(count))
                remaining -= count
            }
        }

        override fun timeout(): Timeout = Timeout.NONE
        override fun flush() = Unit
        override fun close() = Unit
    }.buffer()
    body.writeTo(sink)
    sink.flush()
    writePacket(RoomKind.END, ByteString.EMPTY)
}

private suspend fun RoomStream.writePacket(kind: RoomKind, bytes: ByteString) {
    withTimeoutOrNull(RESPONSE_TIMEOUT) { send(kind, bytes) }
        ?: throw SocketTimeoutException("Engine stopped accepting the room request body")
}

internal data class RoomMessage(val kind: RoomKind, val bytes: ByteString)

/** The client closed this stream itself; not a network failure to report. */
internal class RoomClientClosedException : IOException("Room stream closed by client")

/**
 * Terminal and screen keep their text/binary messages on a logical room stream.
 *
 * The outgoing queue is bounded, and a slow network fills it: the writer waits
 * on room credits while input keeps arriving. A full queue must degrade, not
 * kill the stream — it used to close() here, which surfaced as a terminal
 * "Room stream cancelled" black screen from nothing but a slow link and a
 * busy trackpad. Messages carrying a coalesce key (pointer moves: only the
 * latest position matters) replace their queued predecessor and are the first
 * evicted under pressure; anything else that still cannot queue is dropped
 * and reported false to its caller rather than tearing the session down.
 */
internal class RoomSocket(private val stream: RoomStream, scope: CoroutineScope) {
    private data class Queued(val message: RoomMessage, val coalesceKey: String?)

    private val queueLock = Any()
    private val queue = ArrayDeque<Queued>()
    private val wake = Channel<Unit>(Channel.CONFLATED)
    @Volatile private var closed = false

    private val writer = scope.launch {
        try {
            while (true) {
                val next = synchronized(queueLock) {
                    if (queue.isEmpty()) null else queue.removeFirst()
                }
                if (next == null) {
                    if (closed) break
                    wake.receive()
                    continue
                }
                val (kind, bytes) = next.message
                val parts = Buffer().write(bytes)
                while (parts.size > ROOM_MAX_PAYLOAD) {
                    stream.send(RoomKind.DATA, parts.readByteString(ROOM_MAX_PAYLOAD.toLong()))
                }
                stream.send(kind, parts.readByteString())
            }
        } catch (err: CancellationException) {
            throw err
        } catch (err: IOException) {
            stream.close(err)
        }
    }

    fun send(text: String, coalesceKey: String? = null): Boolean =
        send(RoomMessage(RoomKind.TEXT, text.encodeUtf8()), coalesceKey)

    fun send(bytes: ByteString): Boolean = send(RoomMessage(RoomKind.BINARY, bytes), null)

    private fun send(message: RoomMessage, coalesceKey: String?): Boolean {
        if (message.bytes.size > MAX_INPUT_MESSAGE || closed) return false
        synchronized(queueLock) {
            if (coalesceKey != null) queue.removeAll { it.coalesceKey == coalesceKey }
            if (queue.size >= MAX_QUEUED_MESSAGES) {
                val evict = queue.indexOfFirst { it.coalesceKey != null }
                if (evict >= 0) queue.removeAt(evict)
            }
            if (queue.size >= MAX_QUEUED_MESSAGES) return false
            queue.addLast(Queued(message, coalesceKey))
        }
        wake.trySend(Unit)
        return true
    }

    suspend fun receive(): RoomMessage? {
        val parts = Buffer()
        val limit = if (stream.channel == RoomChannel.SCREEN) MAX_SCREEN_MESSAGE else MAX_INPUT_MESSAGE
        while (true) {
            val packet = stream.next() ?: run {
                if (parts.size != 0L) throw IOException("Incomplete room socket message")
                return null
            }
            if (parts.size + packet.bytes.size > limit) throw IOException("Room socket message too large")
            parts.write(packet.bytes)
            when (packet.kind) {
                RoomKind.DATA -> continue
                RoomKind.TEXT, RoomKind.BINARY -> return RoomMessage(packet.kind, parts.readByteString())
                else -> throw IOException("Invalid room socket message")
            }
        }
    }

    fun close() {
        closed = true
        wake.trySend(Unit)
        writer.cancel()
        stream.close(RoomClientClosedException())
    }
}

private const val MAX_QUEUED_MESSAGES = 64

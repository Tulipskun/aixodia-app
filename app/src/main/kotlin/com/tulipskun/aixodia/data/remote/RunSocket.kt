package com.tulipskun.aixodia.data.remote

import android.content.Context
import android.content.SharedPreferences
import com.tulipskun.aixodia.R
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.data.model.AiOutput
import com.tulipskun.aixodia.data.model.AttachmentRef
import com.tulipskun.aixodia.data.runCatchingCancellable
import java.io.IOException
import java.util.logging.Logger
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okio.Buffer
import org.json.JSONObject
import kotlin.random.Random

private val logger = Logger.getLogger("RunSocket")

/** The Engine sends a run-stream keepalive every 15s. */
internal const val STREAM_READ_TIMEOUT_MS = 45_000L

/**
 * Creates runs and reads their live event bodies on the room's RPC channel.
 *
 * A run is created once, then viewed. Closing the app (or this socket) does not
 * stop the agent: the next [open] finds the remembered run id, asks the daemon
 * for its state, and resumes from the last sequence this process applied. The
 * final rows also land in history, so a missed tail is repaired by the
 * repository's history refresh.
 */
class RunSocket internal constructor(
    private val settings: SettingsStore,
    private val room: RoomClient,
    context: Context,
    private val clientToken: ClientToken = ClientToken.passThrough,
    private val streamReadTimeoutMs: Long = STREAM_READ_TIMEOUT_MS,
) : ChatTransport {
    private val app = context.applicationContext
    private val cursor: SharedPreferences =
        app.getSharedPreferences("aixodia_run_cursor", Context.MODE_PRIVATE)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val _state = MutableStateFlow(ConnState.OFFLINE)
    override val state: StateFlow<ConnState> = _state.asStateFlow()
    override val lastError = MutableStateFlow(0)

    private val _frames = MutableSharedFlow<AiOutput>(extraBufferCapacity = 256)
    override val frames: SharedFlow<AiOutput> = _frames.asSharedFlow()

    @Volatile private var session = "default"
    @Volatile private var runSession = ""
    @Volatile private var runId: String? = null
    @Volatile private var lastSeq = 0L
    @Volatile private var terminal = false
    // Whether the rows of the run being followed are already in the store. The
    // engine's final event answers that, and the closing status frame is what
    // the screen settles the turn on, so the answer travels from one to the
    // other instead of being guessed.
    @Volatile private var rowsSynced = true
    @Volatile private var streamJob: Job? = null
    private var probeJob: Job? = null
    // One message that means "dial again now". Conflated, because three signals
    // arriving before a waiting stream wakes up are the same instruction.
    private val wakeSignal = Channel<Unit>(Channel.CONFLATED)

    init {
        scope.launch {
            room.state.collect { state ->
                if (state == ConnState.OFFLINE) synchronized(this@RunSocket) {
                    if (room.state.value == state && _state.compareAndSet(ConnState.ONLINE, state) &&
                        streamJob?.isActive != true
                    ) {
                        follow(session)
                    }
                }
            }
        }
    }

    override fun open(sessionId: String, fromSeq: Long) {
        session = sessionId
        follow(sessionId)
    }

    /** Keeps probing while the engine is unreachable, then resumes this chat. */
    @Synchronized
    private fun follow(sessionId: String) {
        probeJob?.cancel()
        probeJob = scope.launch {
            // A live connection serves every chat. Probing again on each switch
            // only flashed CONNECTING on every tap for a link that was already
            // up; the new chat's run is attached below, and a link that really
            // dropped is found by the next call, whose failure re-probes.
            if (_state.value != ConnState.ONLINE) {
                probeUntilUsable()
                if (!scope.isActive || _state.value != ConnState.ONLINE) return@launch
            }
            if (session != sessionId) return@launch
            val current = runId
            if (current != null && runSession == sessionId) {
                // This process already owns the stream; reconnecting it
                // from zero here would replay deltas into a live turn
                // that already has them.
                if (streamJob?.isActive != true) {
                    startStream(current)
                }
            } else {
                resumeRemembered(sessionId)
                pump()
            }
        }
    }

    @Synchronized
    override fun switchSession(sessionId: String) {
        if (sessionId == session) return
        session = sessionId
        // A stream belongs to one chat. Switching views must not turn its
        // frames into deltas for the chat that just opened.
        probeJob?.cancel()
        streamJob?.cancel()
        streamJob = null
        runId = null
        runSession = ""
        lastSeq = 0
        terminal = false
    }

    override fun cancel(sessionId: String): Boolean {
        synchronized(queueLock) {
            queue.removeAll { it.sessionId == sessionId }
        }
        // Stop owns only the chat on screen. A stale stop from the chat just
        // left must not cancel the turn that replaced it.
        if (sessionId != runSession) return false
        val id = runId ?: return false
        scope.launch {
            val cfg = config() ?: return@launch
            runCatching {
                val req = Request.Builder()
                    .url("${cfg.base}/api/runs/$id/cancel")
                    .header("Authorization", "Bearer " + cfg.token)
                    .header("Content-Type", "application/json")
                    .post("{}".toRequestBody(JSON))
                    .build()
                room.execute(cfg.base, req).close()
            }.onFailure { logger.warning("cancel: ${it.message}") }
        }
        return true
    }

    @Synchronized
    override fun close() {
        // Do not cancel the server run: the app is a viewer. Only stop the
        // local stream; the room may still have terminals or file transfers.
        streamJob?.cancel()
        probeJob?.cancel()
        streamJob = null
        _state.value = ConnState.OFFLINE
    }

    @Synchronized
    override fun reconnect() {
        probeJob?.cancel()
        probeJob = scope.launch {
            room.retryAuthentication()
            _state.value = ConnState.CONNECTING
            probeUntilUsable()
            if (!scope.isActive || _state.value != ConnState.ONLINE) return@launch
            val id = runId
            if (id == null) {
                resumeRemembered(session)
                pump()
                return@launch
            }
            // A stream that is already running is woken rather than joined by a
            // second one, whose deltas would land in a turn that has them; it
            // re-reads the address on its next dial, which is the point.
            if (streamJob?.isActive == true) wakeSignal.trySend(Unit)
            else startStream(id)
        }
    }

    override fun retry(sessionId: String, clientMsgId: String): Boolean {
        start(sessionId, "", clientMsgId, retry = true, attachments = emptyList())
        return true
    }

    override fun send(
        sessionId: String,
        text: String,
        clientMsgId: String,
        attachments: List<AttachmentRef>,
    ): Boolean {
        start(sessionId, text, clientMsgId, retry = false, attachments = attachments)
        return true
    }

    // ---- run creation ----

    /**
     * One start at a time. The daemon allows one live turn per chat, so a
     * second question typed while the first is running has to wait here
     * instead of racing a POST and being rejected.
     */
    private val queue = mutableListOf<PendingStart>()
    private val queueLock = Any()
    @Volatile private var starting = false

    private data class PendingStart(
        val sessionId: String,
        val text: String,
        val clientMsgId: String,
        val retry: Boolean,
        val attachments: List<AttachmentRef>,
    )

    private fun start(
        sessionId: String,
        text: String,
        clientMsgId: String,
        retry: Boolean,
        attachments: List<AttachmentRef>,
    ) {
        synchronized(queueLock) {
            if (queue.none { it.clientMsgId == clientMsgId }) {
                queue.add(PendingStart(sessionId, text, clientMsgId, retry, attachments))
            }
        }
        pump()
    }

    private fun pump() {
        val req: PendingStart
        synchronized(queueLock) {
            if (starting || runId != null || queue.isEmpty()) return
            req = queue.removeAt(0)
            starting = true
        }
        scope.launch {
            var retry = false
            try {
                retry = !post(req)
            } finally {
                starting = false
            }
            if (runId == null) {
                if (retry) {
                    // The request is back at the front of the queue. Let the
                    // probe decide when the tunnel is usable; it pumps after a
                    // successful probe.
                    follow(req.sessionId)
                    return@launch
                }
                delay(700)
                pump()
            }
        }
    }

    /** Returns true when the run was accepted, false when it is queued again. */
    private suspend fun post(req: PendingStart): Boolean {
        val cfg = config()
        if (cfg == null) {
            requeue(req)
            _state.value = ConnState.OFFLINE
            return false
        }
        val body = JSONObject()
            .put("session_id", req.sessionId)
            .put("message", req.text)
            .put("client_run_id", req.clientMsgId)
            .put("retry", req.retry)
        if (req.attachments.isNotEmpty()) {
            val array = org.json.JSONArray()
            for (attachment in req.attachments) {
                array.put(
                    JSONObject()
                        .put("path", attachment.path)
                        .put("name", attachment.name)
                        .put("mime", attachment.mime)
                )
            }
            body.put("attachments", array)
        }

        val request = Request.Builder()
            .url("${cfg.base}/api/runs")
            .header("Authorization", "Bearer " + cfg.token)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .post(body.toString().toRequestBody(JSON))
            .build()
        return try {
            room.execute(cfg.base, request).use { response ->
                val raw = response.body?.string().orEmpty()
                if (!response.isSuccessful) {
                    if (isAuthFailure(response.code)) {
                        authFailed()
                    } else {
                        _state.value = if (response.code >= 500) ConnState.OFFLINE else ConnState.ONLINE
                    }
                    val message = runCatching {
                        JSONObject(raw).optJSONObject("error")?.optString("message")
                    }.getOrNull().orEmpty().ifBlank { "run failed: HTTP ${response.code}" }
                    if (response.code >= 500) {
                        requeue(req)
                        return@use false
                    }
                    emitError(req.sessionId, message)
                    return@use true
                }
                val env = runCatching { JSONObject(raw) }.getOrNull()
                val run = env?.optJSONObject("run")
                val id = run?.optString("id").orEmpty()
                if (id.isBlank()) {
                    emitError(req.sessionId, "the daemon did not return a run id")
                    return@use true
                }
                _state.value = ConnState.ONLINE
                lastError.value = 0
                // The create response is the acknowledgement: the daemon has
                // stored the question and owns the turn now.
                if (!req.retry) {
                    _frames.tryEmit(
                        AiOutput(
                            sessionId = req.sessionId,
                            kind = "ack",
                            clientMsgId = req.clientMsgId,
                        )
                    )
                }
                synchronized(this) {
                    remember(req.sessionId, id)
                    if (session == req.sessionId) attachRun(req.sessionId, id)
                }
                true
            }
        } catch (e: CancellationException) {
            requeue(req)
            throw e
        } catch (e: Exception) {
            if (e is RoomUpgradeException && isAuthFailure(e.status)) {
                authFailed()
                emitError(req.sessionId, "run failed: HTTP ${e.status}")
                return true
            }
            // Offline is a normal state: keep the work queued and let the
            // probe send it when the tunnel is back.
            _state.value = ConnState.OFFLINE
            logger.warning("start: ${e.message}")
            requeue(req)
            false
        }
    }

    private fun requeue(req: PendingStart) {
        synchronized(queueLock) {
            queue.add(0, req)
        }
    }

    private fun attachRun(sessionId: String, id: String) {
        runId = id
        runSession = sessionId
        lastSeq = 0
        terminal = false
        rowsSynced = true
        startStream(id)
    }

    @Synchronized
    private fun startStream(id: String) {
        if (id != runId || runSession != session) return
        streamJob?.cancel()
        streamJob = scope.launch { stream(id) }
    }

    // ---- events ----

    private suspend fun stream(id: String) {
        var backoff = 1_000L
        while (currentCoroutineContext().isActive && runId == id && !terminal) {
            val cfg = config() ?: run {
                _state.value = ConnState.OFFLINE
                return
            }
            val request = Request.Builder()
                .url("${cfg.base}/api/runs/$id/events?after=$lastSeq")
                .header("Authorization", "Bearer " + cfg.token)
                .header("Accept", "text/event-stream")
                .get()
                .build()
            try {
                val finished = room.exchange(cfg.base, request) { response ->
                    if (isAuthFailure(response.code)) {
                        authFailed()
                        return@exchange true
                    }
                    if (response.code == 404) {
                        val context = currentCoroutineContext()
                        synchronized(this) {
                            context.ensureActive()
                            if (id == runId && runSession == session) {
                                emitError(runSession, "this run is no longer available")
                                clearRun()
                            }
                        }
                        return@exchange true
                    }
                    if (!response.isSuccessful) throw IOException("Run events: HTTP ${response.code}")
                    _state.value = ConnState.ONLINE
                    lastError.value = 0
                    backoff = 1_000L
                    readEvents(id, response)
                    terminal || runId != id
                }
                if (finished) return
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                if (e is RoomUpgradeException && isAuthFailure(e.status)) {
                    authFailed()
                    return
                }
                _state.value = ConnState.OFFLINE
                logger.warning("stream: ${e.message}")
            }
            val wait = jitteredBackoff(backoff, Random.nextDouble())
            val woken = withTimeoutOrNull(wait) { wakeSignal.receive() } != null
            backoff = if (woken) 1_000L else (backoff * 2).coerceAtMost(15_000L)
        }
    }

    private suspend fun readEvents(id: String, response: RoomResponse) {
        val buffer = Buffer()
        val data = StringBuilder()
        var event = ""
        while (!terminal && runId == id) {
            buffer.write(response.next(streamReadTimeoutMs) ?: return)
            while (buffer.indexOf('\n'.code.toByte()) >= 0) {
                val line = buffer.readUtf8LineStrict()
                when {
                    line.isEmpty() -> {
                        if (data.isNotEmpty()) handle(id, event, data.toString())
                        event = ""
                        data.setLength(0)
                        if (terminal || runId != id) return
                    }
                    line.startsWith("event:") -> event = line.removePrefix("event:").trim()
                    line.startsWith("data:") -> {
                        if (data.isNotEmpty()) data.append('\n')
                        data.append(line.removePrefix("data:").removePrefix(" "))
                    }
                }
            }
        }
    }

    internal suspend fun handle(run: String, event: String, raw: String) {
        val env = runCatching { JSONObject(raw) }.getOrNull() ?: return
        val seq = env.optLong("seq")
        val kind = env.optString("kind").ifBlank { event }
        val data = env.opt("data")
        val owner = synchronized(this) {
            if (run != runId || runSession.isBlank() || runSession != session) return
            if (seq > 0 && seq <= lastSeq) return
            runSession
        }
        val frame = RunFrames.map(kind, data, owner)
        if (frame != null) _frames.emit(if (frame.kind == "done") frame.copy(turnsSynced = rowsSynced) else frame)
        val context = currentCoroutineContext()
        synchronized(this) {
            context.ensureActive()
            if (run != runId || owner != runSession || owner != session) return
            if (seq > lastSeq) lastSeq = seq
            if (kind == "final" && frame != null) rowsSynced = frame.turnsSynced
            if (kind == "status" && RunFrames.terminal((data as? JSONObject)?.optString("status").orEmpty())) {
                clearRun()
            }
        }
    }

    // ---- cursor / probing ----

    private fun authFailed() {
        _state.value = ConnState.AUTH_FAILED
        lastError.value = R.string.offline_auth
    }

    /**
     * Probes until the daemon answers, waiting five seconds between tries, and
     * gives up on a refused credential. A 401 says the same thing every time it
     * is asked, so dialing again on a timer is not a retry: it spends the
     * battery and the tunnel and leaves the reader staring at CONNECTING for as
     * long as the app is open. Only the token being fixed changes the answer.
     */
    private suspend fun probeUntilUsable() {
        var wait = 0L
        while (currentCoroutineContext().isActive && _state.value != ConnState.AUTH_FAILED) {
            if (wait > 0) delay(wait)
            _state.value = ConnState.CONNECTING
            try {
                val cfg = config() ?: run {
                    _state.value = ConnState.OFFLINE
                    return
                }
                room.connect(cfg.base, cfg.token)
                _state.value = ConnState.ONLINE
                lastError.value = 0
                return
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                if (e is RoomUpgradeException && isAuthFailure(e.status)) {
                    authFailed()
                    return
                }
                _state.value = ConnState.OFFLINE
                logger.warning("room: ${e.message}")
            }
            wait = 5_000L
        }
    }

    private suspend fun resumeRemembered(sessionId: String) {
        val id = cursor.getString(keyRun(sessionId), null) ?: return
        val cfg = config() ?: return
        val request = Request.Builder()
            .url("${cfg.base}/api/runs/$id")
            .header("Authorization", "Bearer " + cfg.token)
            .header("Accept", "application/json")
            .get()
            .build()
        val status = try {
            room.execute(cfg.base, request).use { response ->
                if (response.code == 404) return@use "missing"
                if (!response.isSuccessful) return
                val raw = response.body?.string().orEmpty()
                runCatching { JSONObject(raw).optJSONObject("run")?.optString("status") }.getOrNull().orEmpty()
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            if (e is RoomUpgradeException && isAuthFailure(e.status)) authFailed()
            else logger.warning("resume run: ${e.message}")
            return
        }
        if (status == "missing" || RunFrames.terminal(status)) {
            forget(sessionId)
        } else if (status == "running") {
            synchronized(this) {
                if (session == sessionId && runId == null) attachRun(sessionId, id)
            }
        }
    }

    private fun remember(sessionId: String, id: String) {
        cursor.edit().putString(keyRun(sessionId), id).apply()
    }

    private fun clearRun() {
        terminal = true
        runId = null
        forget(runSession.ifBlank { session })
        // The daemon removes a finished run from its active set just after the
        // terminal event. A short pause avoids racing that cleanup with the
        // next queued question.
        scope.launch {
            delay(500)
            pump()
        }
    }

    private fun forget(sessionId: String) {
        cursor.edit().remove(keyRun(sessionId)).apply()
    }

    private fun keyRun(sessionId: String): String = "run:$sessionId"

    private fun emitError(sessionId: String, message: String) {
        _frames.tryEmit(
            AiOutput(
                sessionId = sessionId,
                kind = "error",
                text = message,
                agent = "system",
            )
        )
    }

    private suspend fun config(): Config? {
        val current = settings.current()
        val base = current.daemonUrl.trim().trimEnd('/')
        if (!base.startsWith("http://") && !base.startsWith("https://")) return null
        // No credential at all — neither the GitHub token presented directly
        // nor a traded session — means there is nothing to dial with. A
        // blank stored session alone no longer proves that.
        val token = runCatchingCancellable { clientToken.get(settings) }
            .getOrNull()?.takeIf { it.isNotBlank() } ?: return null
        return Config(base, token)
    }

    private data class Config(val base: String, val token: String)

    private companion object {
        val JSON = "application/json".toMediaType()
    }
}

package com.tulipskun.aixodia.data.remote

import com.squareup.moshi.Json
import com.squareup.moshi.JsonClass
import org.json.JSONArray
import org.json.JSONObject
import com.squareup.moshi.Moshi
import com.squareup.moshi.Types
import com.squareup.moshi.kotlin.reflect.KotlinJsonAdapterFactory
import com.tulipskun.aixodia.ConnConfig
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.data.runCatchingCancellable
import com.tulipskun.aixodia.data.model.GenerationSettings
import com.tulipskun.aixodia.data.model.ModelsPage
import com.tulipskun.aixodia.data.model.ProvidersPage
import com.tulipskun.aixodia.data.model.ProviderStatus
import com.tulipskun.aixodia.data.model.ProviderView
import com.tulipskun.aixodia.data.model.StoredTotals
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.MediaType
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.MediaType.Companion.toMediaTypeOrNull
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.RequestBody.Companion.toRequestBody
import okio.BufferedSink
import okio.source
import java.io.InputStream
import java.net.URLEncoder

/**
 * The app's two back ends in one place.
 *
 *  - **the daemon over its tunnel** first, for everything it serves: the
 *    provider catalogue, provider health, per-chat model pins, session
 *    writes and the agent settings, because validating and writing those
 *    needs the running router rather than the database;
 *  - **Room** for offline history already synchronized to this device. All
 *    remote reads and writes go through the Engine's authenticated API; the
 *    Android client never accesses Cloudflare D1 or Workers KV directly.
 */
@JsonClass(generateAdapter = true)
data class TurnRow(
    /** The engine's sequential message id; 0 only on older engines. */
    @Json(name = "id") val messageId: Long = 0,
    @Json(name = "seq") val seq: Long = 0,
    @Json(name = "role") val role: String = "",
    @Json(name = "agent") val agent: String = "",
    @Json(name = "job_id") val jobId: String = "",
    @Json(name = "text") val text: String = "",
    @Json(name = "created_at") val createdAt: Long = 0,
    @Json(name = "model") val model: String = "",
    @Json(name = "input_tokens") val inputTokens: Int = 0,
    @Json(name = "output_tokens") val outputTokens: Int = 0,
    @Json(name = "cache_read_tokens") val cacheRead: Int = 0,
    @Json(name = "cache_write_tokens") val cacheWrite: Int = 0,
    @Json(name = "reasoning_tokens") val reasoningTokens: Int = 0,
    @Json(name = "reasoning_content") val reasoningContent: String = "",
    @Json(name = "input_includes_cache") val inputIncludesCache: Boolean = false,
    @Json(name = "duration_ms") val durationMs: Long = 0,
    @Json(name = "generation_ms") val generationMs: Long = 0,
    @Json(name = "block") val block: String = "",
)


@JsonClass(generateAdapter = true)
data class NodeInfo(
    @Json(name = "tunnel_url") val tunnelUrl: String = "",
    @Json(name = "version") val version: String = "",
    @Json(name = "online") val online: Boolean = false,
    /** Unix second the daemon process started; 0 when unknown. */
    @Json(name = "started") val startedAt: Long = 0,
    /**
     * Unix second the *machine* started, which is the uptime the corner counter
     * shows: an engine update restarts the process, and the box has been up the
     * whole time. 0 on an engine too old to publish it.
     */
    @Json(name = "boot") val bootAt: Long = 0,
)

@JsonClass(generateAdapter = true)
data class SessionRow(
    @Json(name = "id") val id: String = "",
    @Json(name = "title") val title: String = "",
    @Json(name = "model") val model: String = "",
    @Json(name = "provider") val provider: String = "",
    @Json(name = "updated_at") val updatedAt: Long = 0,
    // The engine sums the whole chat's cost over its own turns and sends it
    // with the session, so the phone draws the strip from metadata instead of
    // adding up whichever rows it happens to have loaded. Null means the engine
    // predates this field; the last cached metadata, if any, stays in place.
    @Json(name = "usage") val usage: SessionUsageRow? = null,
)

/** A chat's goal and plan lists as the engine's objectives endpoint serves them. */
data class ObjectiveRow(
    val id: String = "",
    val content: String = "",
    /** open, done, or dropped. */
    val status: String = "open",
)

data class ObjectivesPage(
    val goals: List<ObjectiveRow> = emptyList(),
    val plans: List<ObjectiveRow> = emptyList(),
)

/** A chat's cost as the engine summed it. Mirrors session.SessionUsage. */
data class SessionUsageRow(
    @Json(name = "prompt_tokens") val promptTokens: Int = 0,
    @Json(name = "cache_read") val cacheRead: Int = 0,
    @Json(name = "fresh_input") val freshInput: Int = 0,
    @Json(name = "output_tokens") val outTokens: Int = 0,
    @Json(name = "total_ms") val totalMs: Long = 0,
    @Json(name = "last_turn_ms") val lastTurnMs: Long = 0,
)

/** Reads the optional usage object without inventing zeroes for an old engine. */
private fun sessionUsageRow(o: JSONObject?): SessionUsageRow? {
    if (o == null) return null
    return SessionUsageRow(
        promptTokens = o.optInt("prompt_tokens"),
        cacheRead = o.optInt("cache_read"),
        freshInput = o.optInt("fresh_input"),
        outTokens = o.optInt("output_tokens"),
        totalMs = o.optLong("total_ms"),
        lastTurnMs = o.optLong("last_turn_ms"),
    )
}

/**
 * D1 answers every cell through JSON: numbers arrive as numbers, but a number
 * the database went through a text column reads back as a string. These three
 * readers accept both, and read SQL NULL as the column's default instead of
 * optString's literal "null".
 */
internal fun d1Text(o: JSONObject, key: String): String {
    val v = o.opt(key)
    if (v == null || v === JSONObject.NULL) return ""
    return v.toString()
}

internal fun d1Long(o: JSONObject, key: String): Long = when (val v = o.opt(key)) {
    null, JSONObject.NULL -> 0L
    is Number -> v.toLong()
    else -> v.toString().toLongOrNull() ?: 0L
}

internal fun d1Int(o: JSONObject, key: String): Int = d1Long(o, key).toInt()

/** A D1 `chat_sessions` row — usage columns included — as the merge uses it. */
internal fun d1SessionRow(o: JSONObject): SessionRow = SessionRow(
    id = d1Text(o, "id"),
    title = d1Text(o, "title"),
    model = d1Text(o, "model"),
    provider = d1Text(o, "provider"),
    updatedAt = d1Long(o, "updated_at"),
    usage = SessionUsageRow(
        promptTokens = d1Int(o, "usage_prompt_tokens"),
        cacheRead = d1Int(o, "usage_cache_read"),
        freshInput = d1Int(o, "usage_fresh_input"),
        outTokens = d1Int(o, "usage_output_tokens"),
        totalMs = d1Long(o, "usage_total_ms"),
        lastTurnMs = d1Long(o, "usage_last_turn_ms"),
    ),
)

/** A D1 `chat_turns` row as the thread maps it. */
internal fun d1TurnRow(o: JSONObject): TurnRow = TurnRow(
    messageId = d1Long(o, "id"),
    seq = d1Long(o, "seq"),
    role = d1Text(o, "role"),
    agent = d1Text(o, "agent"),
    jobId = d1Text(o, "job_id"),
    text = d1Text(o, "text"),
    createdAt = d1Long(o, "created_at"),
    model = d1Text(o, "model"),
    inputTokens = d1Int(o, "input_tokens"),
    outputTokens = d1Int(o, "output_tokens"),
    cacheRead = d1Int(o, "cache_read_tokens"),
    cacheWrite = d1Int(o, "cache_write_tokens"),
    reasoningTokens = d1Int(o, "reasoning_tokens"),
    reasoningContent = d1Text(o, "reasoning_content"),
    inputIncludesCache = d1Int(o, "input_includes_cache") != 0,
    durationMs = d1Long(o, "duration_ms"),
    generationMs = d1Long(o, "generation_ms"),
    block = d1Text(o, "block"),
)

/** The engine's session metadata in the shape the room cache and strip use. */
fun SessionUsageRow.toStoredTotals(): StoredTotals = StoredTotals(
    promptTokens = promptTokens,
    cacheRead = cacheRead,
    freshInput = freshInput,
    outTokens = outTokens,
    lastTurnMs = lastTurnMs,
    totalMs = totalMs,
)

/**
 * The result of reading the engine's live shells, keeping the outcomes the
 * terminal must not confuse: what it holds, an engine with no list to give,
 * an engine that was not there to ask, and an engine that answered by
 * refusing this phone's sign-in.
 */
sealed interface TerminalShells {
    /** The engine answered. This is every shell it holds, possibly none. */
    data class Listed(val rows: List<JSONObject>) : TerminalShells

    /** The engine has no `/api/terminals`: a build too old to list its shells. */
    data object Unlisted : TerminalShells

    /** Nothing was answered: the daemon, its tunnel, or the network is down. */
    data object Unreachable : TerminalShells

    /**
     * The engine answered, and refused the credential: the session stored
     * for it is another engine's, expired, or revoked. Waiting alone does
     * not fix this one — discovery has to trade a fresh session — and
     * telling the reader the engine "has not answered" would send them
     * looking at the wrong machine.
     */
    data object AuthFailed : TerminalShells
}

/**
 * Picks one page out of an oldest-first transcript.
 *
 * beforeSeq <= 0 means "the newest page", which is what opening a long chat
 * needs: the first page used to be the oldest rows, so a phone that had no
 * cache showed the start of the thread and numbered the next send from there,
 * colliding with turns it had never downloaded.
 */
/**
 * One `turns` array from the Engine, in the order a thread reads it.
 *
 * Both the paged read and undo convert the same rows, and a second copy of the
 * field list is how the two drift apart — a field added to one and forgotten in
 * the other shows as a blank column only on whichever path was missed.
 */
internal fun turnsFromArray(arr: JSONArray): List<TurnRow> {
    val out = ArrayList<TurnRow>(arr.length())
    for (i in 0 until arr.length()) arr.optJSONObject(i)?.let { o ->
        out.add(
            TurnRow(
                messageId = o.optLong("id"),
                seq = o.optLong("seq"),
                role = o.optString("role"),
                agent = o.optString("agent"),
                jobId = o.optString("job_id"),
                text = o.optString("text"),
                createdAt = o.optLong("created_at"),
                model = o.optString("model"),
                inputTokens = o.optInt("input_tokens"),
                outputTokens = o.optInt("output_tokens"),
                cacheRead = o.optInt("cache_read_tokens"),
                cacheWrite = o.optInt("cache_write_tokens"),
                reasoningTokens = o.optInt("reasoning_tokens"),
                reasoningContent = o.optString("reasoning_content"),
                inputIncludesCache = o.optInt("input_includes_cache") != 0,
                durationMs = o.optLong("duration_ms"),
                generationMs = o.optLong("generation_ms"),
                block = o.optString("block"),
            )
        )
    }
    return out.sortedBy { it.seq }
}

internal fun pageTurns(rows: List<TurnRow>, beforeSeq: Long, limit: Int): List<TurnRow> {
    val before = if (beforeSeq <= 0L) rows else rows.filter { it.seq < beforeSeq }
    // Zero means "no page bound", which the incremental tail read uses: it
    // needs everything after a seq, and limiting that to the newest page would
    // silently skip turns when more than one page landed while offline.
    return if (limit <= 0) before else before.takeLast(limit)
}

class HistoryApi internal constructor(
    private val settings: SettingsStore,
    private val requests: EngineRequests,
    private val clientToken: ClientToken = ClientToken.shared,
    private val healthClient: OkHttpClient = EngineDirectory.client(),
) {
    private val moshi = Moshi.Builder().add(KotlinJsonAdapterFactory()).build()
    private val modelsAdapter = moshi.adapter(ModelsPage::class.java)
    private val providersAdapter = moshi.adapter(ProvidersPage::class.java)
    private val providerListAdapter = moshi.adapter<List<ProviderStatus>>(Types.newParameterizedType(List::class.java, ProviderStatus::class.java))
    private val providerAdapter = moshi.adapter(ProviderStatus::class.java)

    /**
     * A config snapshot whose [ConnConfig.token] is the already-issued Engine
     * session. GitHub OAuth is used only during sign-in; no Cloudflare
     * credential is used by this app.
     */
    private suspend fun engineConfig(): ConnConfig {
        val raw = settings.current()
        // A blank token must not throw here: the caller turns a 401 into "sign in"
        // and a 200 into data, while an exception here made every screen report
        // "Failed to load providers: Sign in to AIxodia to continue" as if the
        // engine were broken.
        val token = runCatching { clientToken.get(settings) }.getOrDefault("")
        return raw.copy(token = token)
    }

    /**
     * Builds an absolute URL, or null when the app has no endpoint configured
     * yet. A fresh install has empty settings by design, and that must look
     * like "not configured", never like a crash: okhttp throws on a relative
     * URL, and that exception used to escape into the ViewModel scope.
     */
    /** Asks the running daemon to end this session and start the next one. */
    suspend fun triggerPushNow(): Boolean = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext false
        runCatchingCancellable {
            val req = Request.Builder().url("$base/restart")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .post("{}".toRequestBody("application/json".toMediaType()))
                .build()
            requests.execute(base, req).use { it.isSuccessful }
        }.getOrDefault(false)
    }

    /** Ends this session: the engine writes ~/.exit and the notebook restarts itself. */
    suspend fun pushNow(): Boolean = triggerPushNow()

    /**
     * Asks the engine to install the published build.
     *
     * `aixodia update` reaches an engine as `kill -USR1`; a phone is not on the
     * machine and cannot send a signal, so the same request travels as a POST.
     * The engine answers before it swaps — the swap is an `execve` under the
     * same pid — so `Queued` is the expected reply on a machine that is behind.
     */
    suspend fun requestUpdate(): EngineUpdateAnswer = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl)
            ?: return@withContext EngineUpdateAnswer.Failed("this phone has no engine address")
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/update")
                .header("Authorization", "Bearer " + c.token)
                .header("Accept", "application/json")
                .header("Content-Type", "application/json")
                .post("{}".toRequestBody("application/json".toMediaType()))
                .build()
            withTimeoutOrNull(15_000L) {
                requests.execute(base, req).use { r ->
                    val body = r.body?.string().orEmpty()
                    if (r.code == 401) {
                        EngineUpdateAnswer.Failed("sign in to AIxodia first")
                    } else {
                        EngineUpdateAnswer.parse(body, r.code)
                    }
                }
            } ?: return@withContext EngineUpdateAnswer.Failed("update check timed out")
        }.getOrElse {
            if (it is RoomUpgradeException && isAuthFailure(it.status)) {
                return@withContext EngineUpdateAnswer.Failed("sign in to AIxodia first")
            }
            android.util.Log.w("Engine", "update: $it")
            EngineUpdateAnswer.Failed("couldn't reach the engine")
        }
    }

    /** Recent engine log entries (newest first), for debugging. */
    suspend fun fetchLogs(limit: Int = 200): List<JSONObject> = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext emptyList()
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/logs?limit=$limit")
                .header("Authorization", "Bearer " + c.token)
                .header("Accept", "application/json")
                .get()
                .build()
            requests.execute(base, req).use { r ->
                val text = r.body?.string().orEmpty()
                val env = runCatching { JSONObject(text) }.getOrNull() ?: return@use emptyList()
                val arr = env.optJSONArray("logs") ?: return@use emptyList()
                val out = ArrayList<JSONObject>()
                for (i in 0 until arr.length()) arr.optJSONObject(i)?.let { out.add(it) }
                out
            }
        }.getOrDefault(emptyList())
    }

    private fun absoluteUrl(raw: String): String? {
        val base = raw.trim().trimEnd('/')
        if (base.isEmpty()) return null
        if (!base.startsWith("http://") && !base.startsWith("https://")) return null
        return base
    }

    /**
     * Every chat the engine knows, newest first. When the Engine is offline,
     * the repository keeps showing the already synchronized Room cache.
     */
    suspend fun sessions(): List<SessionRow> = sessionsOrNull().orEmpty()

    /**
     * Null when neither the tunnel nor D1 could be read; an empty list only
     * when the store that answered truly has no chats. The daemon read and
     * the D1 read are separate functions instead of one swallowed catch
     * because the difference feeds syncSessions: a half-read must prune
     * nothing, a truthful empty list is the authority to prune with.
     */
    suspend fun sessionsOrNull(): List<SessionRow>? = withContext(Dispatchers.IO) {
        daemonSessions()
    }

    /** The tunnel read of the chat list. Null when it cannot be dialled. */
    private suspend fun daemonSessions(): List<SessionRow>? = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext null
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/sessions")
                .header("Authorization", "Bearer " + c.token)
                .header("Accept", "application/json")
                .get().build()
            requests.execute(base, req).use { r ->
                if (!r.isSuccessful) return@use null
                val text = r.body?.string().orEmpty()
                val env = runCatching { JSONObject(text) }.getOrNull() ?: return@use null
                // A reply without the field is not "the engine has no chats".
                // Treat it as unreachable so syncSessions never prunes the
                // phone's history over a half-read response.
                val arr = env.optJSONArray("sessions") ?: return@use null
                val out = ArrayList<SessionRow>()
                for (i in 0 until arr.length()) arr.optJSONObject(i)?.let { o ->
                    out.add(SessionRow(
                        id = o.optString("id"),
                        title = o.optString("title"),
                        provider = o.optString("provider"),
                        model = o.optString("model"),
                        updatedAt = o.optLong("updated_at"),
                        usage = sessionUsageRow(o.optJSONObject("usage")),
                    ))
                }
                out
            }
        }.getOrNull()
    }

    /**
     * Creates the chat on the daemon and returns its id, or "" on failure.
     * [id] is a locally-created draft id when the phone is promoting a New
     * chat on its first send; the daemon keeps that id so no local rows have
     * to move. Blank asks the daemon to generate one.
     */
    suspend fun createSession(id: String, title: String): String = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext ""
        runCatchingCancellable {
            val body = JSONObject().put("title", title)
            if (id.isNotBlank()) body.put("id", id)
            val request = body.toString()
            val req = Request.Builder().url("$base/api/sessions")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .post(request.toRequestBody("application/json".toMediaType()))
                .build()
            requests.execute(base, req).use { r ->
                val text = r.body?.string().orEmpty()
                val env = runCatching { JSONObject(text) }.getOrNull() ?: return@use ""
                env.optString("id").ifBlank { "" }
            }
        }.getOrDefault("")
    }

    /** Renames a chat on the daemon. */
    suspend fun renameSession(sessionId: String, title: String): Boolean = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext false
        runCatchingCancellable {
            val body = JSONObject().put("title", title).toString()
            val req = Request.Builder().url("$base/api/sessions/$sessionId")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .patch(body.toRequestBody("application/json".toMediaType()))
                .build()
            requests.execute(base, req).use { r -> r.isSuccessful }
        }.getOrDefault(false)
    }

    /** Deletes a chat with its history, on the daemon. */
    suspend fun deleteSession(sessionId: String): Boolean = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext false
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/sessions/$sessionId")
                .header("Authorization", "Bearer " + c.token)
                .delete()
                .build()
            requests.execute(base, req).use { r -> r.isSuccessful }
        }.getOrDefault(false)
    }

    /**
     * Takes back the newest question and everything it produced.
     *
     * The daemon decides what belonged to the exchange — the answer, the tool
     * calls and their results — because only it knows how a turn was written.
     * The rows that remain come back so the thread can be redrawn without a
     * second round trip over the tunnel.
     */
    suspend fun undo(sessionId: String): List<TurnRow>? = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext null
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/sessions/$sessionId/undo")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .post(ByteArray(0).toRequestBody("application/json".toMediaType()))
                .build()
            requests.execute(base, req).use { r ->
                if (!r.isSuccessful) return@use null
                val text = r.body?.string().orEmpty()
                turnsFromArray(JSONObject(text).optJSONArray("turns") ?: JSONArray())
            }
        }.getOrNull()
    }

    /** Newest page for a session; the app calls this on open and on reconnect. */
    suspend fun latest(sessionId: String, limit: Int = 200): List<TurnRow> = turns(sessionId, 0, limit)
    suspend fun turnsAfter(sessionId: String, afterSeq: Long, limit: Int = 200): List<TurnRow> {
        // The catch-up read is unbounded on purpose: a reconnect can be days
        // behind, and a page-sized tail would look synced while turns in the
        // middle were still missing. limit = 0 omits the bound.
        val rows = turns(sessionId, 0, 0)
        return if (afterSeq <= 0L) rows else rows.filter { it.seq > afterSeq }
    }

    /**
     * One page of history, oldest-first, read from the Engine. Offline pages
     * remain available from the local Room cache.
     */
    suspend fun turns(sessionId: String, beforeSeq: Long, limit: Int = 50): List<TurnRow> =
        withContext(Dispatchers.IO) {
            // A failed fallback is not an authoritative empty page. Let paging
            // retain its older-history marker and offer another attempt.
            val rows = daemonTurns(sessionId, beforeSeq, limit).orEmpty()
            pageTurns(rows, beforeSeq, limit)
        }

    /**
     * The Engine read of one page. Null when the daemon is not configured or
     * the request failed. An older engine that ignores the page parameters
     * still sends everything; pageTurns cuts that down.
     */
    private suspend fun daemonTurns(sessionId: String, beforeSeq: Long, limit: Int): List<TurnRow>? =
        withContext(Dispatchers.IO) {
            val c = engineConfig()
            val base = absoluteUrl(c.daemonUrl) ?: return@withContext null
            val query = buildString {
                if (limit > 0) append("limit=").append(limit)
                if (beforeSeq > 0L) {
                    if (isNotEmpty()) append('&')
                    append("before_seq=").append(beforeSeq)
                }
            }
            val url = "$base/api/sessions/$sessionId/turns" + if (query.isEmpty()) "" else "?$query"
            runCatchingCancellable {
                val req = Request.Builder().url(url)
                    .header("Authorization", "Bearer " + c.token)
                    .header("Accept", "application/json")
                    .get().build()
                requests.execute(base, req).use { r ->
                    if (!r.isSuccessful) return@use null
                    val text = r.body?.string().orEmpty()
                    val env = runCatching { JSONObject(text) }.getOrNull() ?: return@use null
                    val arr = env.optJSONArray("turns") ?: return@use null
                    // oldest-first ordering
                    turnsFromArray(arr)
                }
            }.getOrNull()
        }

    /**
     * The providers and models the daemon can route to right now, so the app
     * never has to hardcode a model list or a provider name.
     *
     * The whole page and not only its providers: a provider the daemon could not
     * ask comes back in `errors` with the reason it gave, and a picker that drops
     * that shows a provider with no models and no word about why.
     */
    suspend fun models(): ModelsPage = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext ModelsPage()
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/models")
                .header("Authorization", "Bearer " + c.token).get().build()
            requests.execute(base, req).use { r ->
                if (!r.isSuccessful) return@use ModelsPage()
                modelsAdapter.fromJson(r.body!!.source()) ?: ModelsPage()
            }
        }.getOrDefault(ModelsPage())
    }

    /** Pins the provider and model for one chat; the daemon keeps it for good. */
    suspend fun setSessionModel(sessionId: String, provider: String, model: String): Boolean = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext false
        val body = JSONObject().put("provider", provider).put("model", model).toString()
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/sessions/$sessionId")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .patch(body.toString().toRequestBody("application/json".toMediaType()))
                .build()
            requests.execute(base, req).use { it.isSuccessful }
        }.getOrDefault(false)
    }

    /**
     * Removes the pin and returns the chat to the global agent defaults. This is
     * a separate explicit request because an empty provider/model PATCH also
     * means "only rename this chat", never "unpin it".
     */
    suspend fun clearSessionModel(sessionId: String): Boolean = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext false
        val body = JSONObject().put("clear_model", true).toString()
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/sessions/$sessionId")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .patch(body.toString().toRequestBody("application/json".toMediaType()))
                .build()
            requests.execute(base, req).use { it.isSuccessful }
        }.getOrDefault(false)
    }

    /**
     * Saves one chat's own knobs. A null field is left alone rather than cleared,
     * so a sheet that only changed the temperature does not silently drop the rest.
     */
    suspend fun setSessionGeneration(
        sessionId: String,
        generation: GenerationSettings,
        clear: Boolean = false,
        clearKnobs: List<String> = emptyList(),
    ): Boolean = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext false
        val g = JSONObject()
        if (clear) {
            val body = JSONObject().put("clear_generation", true).toString()
            return@withContext patchSession(base, c.token, sessionId, body)
        }
        if (clearKnobs.isNotEmpty()) {
            val body = JSONObject().put("clear_knobs", JSONArray(clearKnobs)).toString()
            if (!patchSession(base, c.token, sessionId, body)) return@withContext false
        }
        generation.thinkingLevel.takeIf { it.isNotBlank() }?.let { g.put("thinking_level", it) }
        generation.temperature?.let { g.put("temperature", it) }
        generation.topP?.let { g.put("top_p", it) }
        generation.topK?.let { g.put("top_k", it) }
        if (!generation.stopSequences.isNullOrEmpty()) {
            g.put("stop_sequences", JSONArray(generation.stopSequences))
        }
        generation.presencePenalty?.let { g.put("presence_penalty", it) }
        generation.frequencyPenalty?.let { g.put("frequency_penalty", it) }
        generation.seed?.let { g.put("seed", it) }
        if (generation.maxOutputTokens != 0) g.put("max_output_tokens", generation.maxOutputTokens)
        val body = JSONObject().put("generation", g).toString()
        patchSession(base, c.token, sessionId, body)
    }

    private suspend fun patchSession(base: String, token: String, sessionId: String, body: String): Boolean {
        return runCatching {
            val req = Request.Builder().url("$base/api/sessions/$sessionId")
                .header("Authorization", "Bearer " + token)
                .header("Content-Type", "application/json")
                .patch(body.toString().toRequestBody("application/json".toMediaType()))
                .build()
            requests.execute(base, req).use { it.isSuccessful }
        }.getOrDefault(false)
    }

    /** Every configured provider with its reachability and last error. */
    suspend fun providers(): List<ProviderStatus> = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext cachedProviders()
        val list = runCatching {
            val req = Request.Builder().url("$base/api/providers")
                .header("Authorization", "Bearer " + c.token).get().build()
            requests.execute(base, req).use { r ->
                if (!r.isSuccessful) return@use emptyList()
                providersAdapter.fromJson(r.body!!.source())?.providers ?: emptyList()
            }
        }.getOrDefault(emptyList())
        if (list.isNotEmpty()) runCatching {
            settings.saveProvidersCache(base, providerListAdapter.toJson(list))
        }
        if (list.isNotEmpty()) list else cachedProviders()
    }

    /** Last providers list cached locally, so the screen is not empty offline. */
    suspend fun cachedProviders(): List<ProviderStatus> = withContext(Dispatchers.IO) {
        runCatching {
            val current = settings.current().daemonUrl.trim().trimEnd('/')
            val (raw, cachedFor) = settings.providersCacheSnapshot()
            // A cache from another tunnel describes another engine. Showing it
            // here would claim providers and reachability the current daemon
            // never reported.
            if (raw.isBlank() || cachedFor.isBlank() || cachedFor != current) emptyList()
            else providerListAdapter.fromJson(raw) ?: emptyList()
        }.getOrDefault(emptyList())
    }

    /** Asks the daemon to re-run model discovery and report what is reachable. */
    suspend fun refreshProviders(): List<ProviderStatus> = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext emptyList()
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/providers/refresh")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .post("{}".toRequestBody("application/json".toMediaType()))
                .build()
            requests.execute(base, req).use { r ->
                if (!r.isSuccessful) return@use emptyList()
                providersAdapter.fromJson(r.body!!.source())?.providers ?: emptyList()
            }
        }.getOrDefault(emptyList())
    }

    /** Tests one provider only, so a dead key does not wait behind five others. */
    suspend fun refreshProvider(providerId: String): ProviderStatus? = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext null
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/providers/$providerId/refresh")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .post("{}".toRequestBody("application/json".toMediaType()))
                .build()
            requests.execute(base, req).use { r ->
                if (!r.isSuccessful) null else providerAdapter.fromJson(r.body!!.source())
            }
        }.getOrDefault(null)
    }

    /**
     * The daemon's own reason for a rejected write. "HTTP 400" on its own tells
     * the operator nothing, and the reason is already in the body.
     */
    private fun failure(ok: String, r: okhttp3.Response): String {
        if (r.isSuccessful) return ok
        val reason = runCatching {
            r.body?.string()?.takeIf { it.isNotBlank() }?.let { body ->
                Regex("\"error\"\\s*:\\s*\"([^\"]+)\"").find(body)?.groupValues?.get(1)
            }
        }.getOrNull()
        return if (reason.isNullOrBlank()) "HTTP ${r.code}" else "HTTP ${r.code}: $reason"
    }

    /** Adds a provider. The key travels once, in this request, and is never read back. */
    suspend fun addProvider(
        id: String, adapter: String, endpoint: String, keys: List<String>,
    ): String = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext "Daemon URL not configured"
        val body = JSONObject()
            .put("id", id)
            .put("adapter", adapter)
            .put("endpoint", endpoint)
            .put("keys", JSONArray(keys))
            .toString()
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/providers")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .post(body.toString().toRequestBody("application/json".toMediaType()))
                .build()
            requests.execute(base, req).use { r ->
                failure("Added $id", r).let { if (r.isSuccessful) it else "Add failed: $it" }
            }
        }.getOrDefault("Add failed")
    }

    /** Edits one provider's keys: add, remove by position, or replace wholesale. */
    suspend fun changeKeys(
        providerId: String, add: List<String> = emptyList(), remove: List<Int> = emptyList(), replace: List<String> = emptyList(),
    ): String = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext "Daemon URL not configured"
        // Written by a JSON writer, never by string interpolation: a key with a
        // quote, a backslash or a newline must not corrupt the request.
        val body = JSONObject().apply {
            if (add.isNotEmpty()) put("add", JSONArray(add))
            if (remove.isNotEmpty()) put("remove", JSONArray(remove))
            if (replace.isNotEmpty()) put("replace", JSONArray(replace))
        }.toString()
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/providers/$providerId/keys")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .post(body.toString().toRequestBody("application/json".toMediaType()))
                .build()
            requests.execute(base, req).use { r ->
                failure("Updated keys for $providerId", r).let { if (r.isSuccessful) it else "Update failed: $it" }
            }
        }.getOrDefault("Update failed")
    }

    suspend fun removeProvider(providerId: String): String = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext "Daemon URL not configured"
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/providers/$providerId")
                .header("Authorization", "Bearer " + c.token).delete().build()
            requests.execute(base, req).use { r ->
                failure("Removed $providerId", r).let { if (r.isSuccessful) it else "Remove failed: $it" }
            }
        }.getOrDefault("Remove failed")
    }

    /** Ends a shell the phone closed, even when another tab is attached. */
    suspend fun closeTerminal(id: String): Boolean = withContext(Dispatchers.IO) {
        if (id.isBlank()) return@withContext false
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext false
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/terminals/${URLEncoder.encode(id, "UTF-8")}")
                .header("Authorization", "Bearer " + c.token)
                .delete().build()
            requests.execute(base, req).use { it.isSuccessful }
        }.getOrDefault(false)
    }

    /**
     * Sessions the engine still holds, including shells that outlived an engine
     * restart in their holders — and the reason the list is not available when it
     * is not.
     *
     * The terminal has to tell [TerminalShells.Unreachable] apart from an empty
     * list. An engine that is stopped or restarting answers nothing, and opening
     * the saved tabs against that silence would start brand-new shells under the
     * ids of shells that are gone.
     */
    suspend fun terminalShells(): TerminalShells = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext TerminalShells.Unreachable
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/terminals")
                .header("Authorization", "Bearer " + c.token)
                .header("Accept", "application/json")
                .get().build()
            requests.execute(base, req).use { r ->
                // 404/405 is the engine answering that it has no such route (an
                // older build), which is information; 502/503 from the tunnel is
                // the engine not being there.
                if (r.code == 404 || r.code == 405) return@use TerminalShells.Unlisted
                if (isAuthFailure(r.code)) return@use TerminalShells.AuthFailed
                if (!r.isSuccessful) return@use TerminalShells.Unreachable
                val array = runCatching {
                    JSONObject(r.body?.string().orEmpty()).optJSONArray("terminals")
                }.getOrNull() ?: return@use TerminalShells.Unlisted
                val rows = ArrayList<JSONObject>(array.length())
                for (i in 0 until array.length()) {
                    array.optJSONObject(i)?.let(rows::add)
                }
                TerminalShells.Listed(rows)
            }
        }.getOrElse { failure ->
            if (failure is RoomUpgradeException && isAuthFailure(failure.status)) {
                TerminalShells.AuthFailed
            } else {
                TerminalShells.Unreachable
            }
        }
    }

    /**
     * One chat's goals and plans with their statuses, for the goals card.
     * Null when the engine cannot be reached or predates the endpoint.
     */
    suspend fun objectives(sessionId: String): ObjectivesPage? = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext null
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/sessions/$sessionId/objectives")
                .header("Authorization", "Bearer " + c.token)
                .header("Accept", "application/json")
                .get().build()
            requests.execute(base, req).use { r ->
                if (!r.isSuccessful) return@use null
                val env = runCatching { JSONObject(r.body!!.string()) }.getOrNull() ?: return@use null
                ObjectivesPage(
                    goals = objectiveRows(env.optJSONArray("goals")),
                    plans = objectiveRows(env.optJSONArray("plans")),
                )
            }
        }.getOrDefault(null)
    }

    private fun objectiveRows(arr: JSONArray?): List<ObjectiveRow> {
        if (arr == null) return emptyList()
        val out = ArrayList<ObjectiveRow>(arr.length())
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            out.add(
                ObjectiveRow(
                    id = o.optString("id"),
                    content = o.optString("content"),
                    status = o.optString("status").ifBlank { "open" },
                )
            )
        }
        return out
    }

    /** Connectivity check for the Settings screen: session count, or throw. */
    suspend fun ping(): Int = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext 0
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/sessions")
                .header("Authorization", "Bearer " + c.token)
                .header("Accept", "application/json")
                .get().build()
            requests.execute(base, req).use { r ->
                val text = r.body?.string().orEmpty()
                if (!r.isSuccessful) throw IllegalStateException("Engine HTTP ${r.code}: $text")
                val env = runCatching { JSONObject(text) }.getOrNull()
                    ?: throw IllegalStateException("Engine returned an invalid response")
                env.optJSONArray("sessions")?.length()
                    ?: throw IllegalStateException("Engine response has no sessions list")
            }
        }.getOrElse { throw it }
    }

    /**
     * Uploads one attachment and returns where the daemon stored it. The bytes
     * are streamed, never held in memory whole, so a large file does not have to
     * fit in RAM. Null means the upload failed.
     */
    suspend fun uploadAttachment(
        sessionId: String,
        name: String,
        mime: String,
        open: () -> InputStream?,
    ): com.tulipskun.aixodia.data.model.AttachmentRef? = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext null
        runCatchingCancellable {
            val query = "session_id=" + URLEncoder.encode(sessionId, "UTF-8") +
                "&name=" + URLEncoder.encode(name, "UTF-8")
            val body = object : RequestBody() {
                override fun contentType(): MediaType? = mime.toMediaTypeOrNull()
                override fun writeTo(sink: BufferedSink) {
                    val input = open() ?: throw java.io.IOException("Cannot open file")
                    input.source().use { sink.writeAll(it) }
                }
            }
            val req = Request.Builder().url("$base/api/attachments?$query")
                .header("Authorization", "Bearer " + c.token)
                .post(body)
                .build()
            requests.execute(base, req).use { r ->
                if (!r.isSuccessful) return@use null
                val o = JSONObject(r.body!!.string())
                com.tulipskun.aixodia.data.model.AttachmentRef(
                    name = o.optString("name"),
                    path = o.optString("path"),
                    mime = o.optString("mime"),
                    size = o.optLong("size"),
                )
            }
        }.getOrNull()
    }

    /** Checks the configured Engine directly; no Cloudflare API or KV access. */
    suspend fun node(): NodeInfo? = withContext(Dispatchers.IO) {
        val base = absoluteUrl(settings.current().daemonUrl) ?: return@withContext null
        runCatchingCancellable {
            val req = Request.Builder().url("$base/healthz")
                .header("Accept", "application/json")
                .get().build()
            healthClient.newCall(req).execute().use { response ->
                if (!response.isSuccessful) return@use null
                val body = JSONObject(response.body?.string().orEmpty())
                // `ok` must be there, not defaulted: a dashboard host answers
                // /healthz with 200 and a page, and defaulting ok to true made
                // that page look like a healthy engine. A wrong address then
                // never healed, because discovery believed it had one.
                if (!body.has("ok")) return@use null
                NodeInfo(
                    tunnelUrl = base,
                    version = body.optString("version"),
                    online = body.optBoolean("ok", false),
                    startedAt = body.optLong("started"),
                    bootAt = body.optLong("boot"),
                )
            }
        }.getOrNull()
    }



    private val screenDepsInstallClient: OkHttpClient by lazy {
        healthClient.newBuilder()
            .readTimeout(120, java.util.concurrent.TimeUnit.SECONDS)
            .callTimeout(130, java.util.concurrent.TimeUnit.SECONDS)
            .build()
    }

    private fun parseScreenDeps(o: JSONObject): ScreenDeps {
        val arr = o.optJSONArray("missing")
        val missing = buildList {
            if (arr != null) {
                for (i in 0 until arr.length()) {
                    val item = arr.optString(i).trim()
                    if (item.isNotEmpty()) add(item)
                }
            }
        }
        return ScreenDeps(
            backend = o.optString("backend", ""),
            hasXvnc = o.optBoolean("hasXvnc", false),
            hasOpenbox = o.optBoolean("hasOpenbox", false),
            missing = missing,
        )
    }

    suspend fun screenDeps(baseUrl: String? = null): ScreenDeps? = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = (baseUrl?.let(::absoluteUrl) ?: absoluteUrl(c.daemonUrl)) ?: return@withContext null
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/screen/deps")
                .header("Authorization", "Bearer " + c.token)
                .get().build()
            requests.execute(base, req).use { response ->
                if (!response.isSuccessful) return@use null
                val body = response.body?.string().orEmpty()
                if (body.isBlank()) return@use null
                parseScreenDeps(JSONObject(body))
            }
        }.getOrNull()
    }

    suspend fun installScreenDeps(baseUrl: String? = null): Result<ScreenDeps> = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = (baseUrl?.let(::absoluteUrl) ?: absoluteUrl(c.daemonUrl))
            ?: return@withContext Result.failure(Exception("Engine URL not configured"))
        runCatchingCancellable {
            val mediaType = "application/json".toMediaType()
            val req = Request.Builder().url("$base/api/screen/deps/install")
                .header("Authorization", "Bearer " + c.token)
                .post("{}".toRequestBody(mediaType))
                .build()
            screenDepsInstallClient.newCall(req).execute().use { response ->
                val body = response.body?.string().orEmpty()
                if (!response.isSuccessful) {
                    val msg = runCatching { JSONObject(body).optString("error").ifBlank { body } }.getOrDefault(body).ifBlank { "HTTP ${response.code}" }
                    throw Exception(msg)
                }
                val json = if (body.isBlank()) JSONObject() else JSONObject(body)
                if (json.has("ok") && !json.optBoolean("ok", true)) {
                    throw Exception(json.optString("error", "Install failed"))
                }
                parseScreenDeps(json)
            }
        }.fold(
            onSuccess = { Result.success(it) },
            onFailure = { Result.failure(if (it is Exception) it else Exception(it.message ?: "Install failed")) },
        )
    }
}

data class ScreenDeps(
    val backend: String,
    val hasXvnc: Boolean,
    val hasOpenbox: Boolean,
    val missing: List<String>,
)

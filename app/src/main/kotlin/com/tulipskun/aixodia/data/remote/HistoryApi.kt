package com.tulipskun.aixodia.data.remote

import com.squareup.moshi.Json
import com.squareup.moshi.JsonClass
import org.json.JSONArray
import org.json.JSONObject
import com.tulipskun.aixodia.ConnConfig
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.data.runCatchingCancellable
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.util.concurrent.TimeUnit
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import java.net.URLEncoder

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

sealed interface TerminalShells {
    /** The engine answered. This is every shell it holds, possibly none. */
    data class Listed(val rows: List<JSONObject>) : TerminalShells

    /** The engine has no `/api/terminals`: a build too old to list its shells. */
    data object Unlisted : TerminalShells

    /** Nothing was answered: the daemon, its tunnel, or the network is down. */
    data object Unreachable : TerminalShells
}

/**
 * How the last run to finish ended, read out of the engine's `finished` slot.
 *
 * The engine keeps exactly one such answer and forgets it when it restarts, so
 * this is shown as soon as it is read and never assumed to still be there later.
 */
data class BackupRun(
    val operation: String = "",
    val ok: Boolean = false,
    val startedAt: Long = 0,
    val finishedAt: Long = 0,
    /** What the engine said when [ok] is false; blank on a run that worked. */
    val error: String = "",
    val report: BackupRunReport? = null,
)

/**
 * The counts one completed run reported. Every field is read if present and
 * left at zero if not, so a phone newer than its engine still shows what the
 * engine did say rather than nothing at all.
 */
data class BackupRunReport(
    val name: String = "",
    val root: String = "",
    val bucket: String = "",
    val files: Int = 0,
    val dirs: Int = 0,
    val symlinks: Int = 0,
    val bytes: Long = 0,
    /** Bytes this run actually put on the wire; the rest were already there. */
    val uploadedBytes: Long = 0,
    val filesReused: Int = 0,
    val objectsReused: Int = 0,
    /** Restore only: files already on disk with the right contents. */
    val unchanged: Int = 0,
    /** The manifest this run replaced; the bucket holds only one. */
    val deletedManifests: Int = 0,
    /** Paths the run could not read, named so a silent omission stays visible. */
    val skipped: List<String> = emptyList(),
    /** Restore only: what the run could not write, named with its reason. */
    val failed: List<String> = emptyList(),
    val durationMs: Long = 0,
)

/**
 * One read of `/api/backup`: what the engine is configured to back up, what it
 * is doing right now, and how the last run ended.
 *
 * The hub token is not in here and never will be — the engine reports only its
 * last four characters, which is enough to tell two keys apart.
 */
data class BackupStatus(
    val configured: Boolean = false,
    /** Field names the engine still needs before a run can start. */
    val needs: List<String> = emptyList(),
    /**
     * Whether a restore could start. It differs from [configured] on a machine
     * whose tree is gone: a backup has to read the root, a restore is the answer
     * to the root not being there, so it creates it.
     */
    val restorable: Boolean = false,
    /** Field names a restore still needs — usually token and bucket only. */
    val needsRestore: List<String> = emptyList(),
    val bucket: String = "",
    val prefix: String = "",
    val root: String = "",
    val tokenTail: String = "",
    /** "backup" or "restore" while a job runs, "" when the engine is idle. */
    val operation: String = "",
    /** When the run in flight began, in engine unix seconds. 0 when idle. */
    val startedAt: Long = 0,
    val phase: String = "",
    val message: String = "",
    val done: Int = 0,
    val total: Int = 0,
    val bytesDone: Long = 0,
    val bytesTotal: Long = 0,
    /** One line on the last run to finish, "" until this engine has done one. */
    val lastRun: String = "",
    /** The same answer as [lastRun], with every count the engine reported. */
    val run: BackupRun? = null,
    /**
     * The glob patterns this engine leaves out of a backup, or null when it does
     * not say. A backup scope is not something to guess at: an engine older than
     * the field is reported as unknown rather than as an empty list, which would
     * read as "nothing is excluded" on a machine that excludes a dozen things.
     */
    val excludes: List<String>? = null,
    /** Auto-backup configuration and live state, null when engine predates it. */
    val auto: AutoBackupStatus? = null,
    /**
     * The folders this backup is narrowed to, or null when the engine does not
     * say. An empty list is a real answer — the whole tree — while a missing
     * field means an engine older than the allowlist, whose scope the phone
     * cannot show and must not pretend to edit. It is also the capability gate
     * for the picker: an engine that reports no allowlist has no browse or
     * preview route either.
     */
    val includes: List<String>? = null,
    /** Last successful backup, persisted by the engine across restarts. */
    val lastBackup: BackupRun? = null,
) {
    val running: Boolean get() = operation.isNotBlank()

    /** Whether this engine will answer what it excludes. */
    val reportsExcludes: Boolean get() = excludes != null

    /** Whether this engine reports auto-backup status. */
    val reportsAuto: Boolean get() = auto != null

    /** Whether this engine can be asked to browse and preview a scope. */
    val reportsScope: Boolean get() = includes != null
}

/** One directory as the engine's picker sees it. */
data class BrowseEntry(
    val name: String,
    val path: String,
    val isDir: Boolean,
)

/** The answer to "what is in this folder on the engine". */
data class BackupBrowse(
    val path: String,
    /** Empty at the top of the tree — there is nowhere above `/` to show. */
    val parent: String = "",
    val entries: List<BrowseEntry> = emptyList(),
    val truncated: Boolean = false,
)

/** One top-level folder's share of a scope. */
data class FolderBytes(
    val name: String,
    val files: Int,
    val bytes: Long,
)

/** What a scope would cover, counted before any of it is uploaded. */
data class BackupPreview(
    val root: String = "",
    val files: Int = 0,
    val dirs: Int = 0,
    val symlinks: Int = 0,
    val bytes: Long = 0,
    val skipped: Int = 0,
    val skippedExamples: List<String> = emptyList(),
    val folders: List<FolderBytes> = emptyList(),
)

/**
 * A scope read that either came back with an answer or with the engine's own
 * reason for not having one. Both are shown: "this folder is engine plumbing" is
 * the reply a tapped row deserves, and a silent empty sheet reads as an empty
 * folder.
 */
data class ScopeRead<out T>(val value: T? = null, val error: String = "") {
    val ok: Boolean get() = value != null
}

/** Reads one `/api/backup/browse` answer. Unreadable rows are left out. */
internal fun parseBackupBrowse(o: JSONObject): BackupBrowse {
    val rows = o.optJSONArray("entries")
    val entries = ArrayList<BrowseEntry>(rows?.length() ?: 0)
    if (rows != null) {
        for (i in 0 until rows.length()) {
            val row = rows.optJSONObject(i) ?: continue
            entries.add(
                BrowseEntry(
                    name = row.optString("name"),
                    path = row.optString("path"),
                    isDir = row.optBoolean("is_dir"),
                ),
            )
        }
    }
    return BackupBrowse(
        path = o.optString("path"),
        parent = if (o.isNull("parent")) "" else o.optString("parent"),
        entries = entries,
        truncated = o.optBoolean("truncated"),
    )
}

/** Reads one `/api/backup/preview` answer, heaviest folder first. */
internal fun parseBackupPreview(o: JSONObject): BackupPreview {
    val rows = o.optJSONArray("folders")
    val folders = ArrayList<FolderBytes>(rows?.length() ?: 0)
    if (rows != null) {
        for (i in 0 until rows.length()) {
            val row = rows.optJSONObject(i) ?: continue
            folders.add(
                FolderBytes(
                    name = row.optString("name"),
                    files = row.optInt("files"),
                    bytes = row.optLong("bytes"),
                ),
            )
        }
    }
    return BackupPreview(
        root = o.optString("root"),
        files = o.optInt("files"),
        dirs = o.optInt("dirs"),
        symlinks = o.optInt("symlinks"),
        bytes = o.optLong("bytes"),
        skipped = o.optInt("skipped"),
        skippedExamples = stringList(o.optJSONArray("skipped_examples")),
        folders = folders,
    )
}

/**
 * The automatic backup: when the engine runs one on its own, and what it can
 * see right now. The thresholds are the operator's settings; the streak, the CPU
 * reading and the last run are the engine's live answer, which is why they come
 * in one object rather than as a second request.
 */
data class AutoBackupStatus(
    val enabled: Boolean = false,
    val idleStreakSecs: Long = 0,
    val cpuCurrent: Double = 0.0,
    val lastAutoBackupAt: Long = 0,
    val idleSecs: Long = 300,
    val cpuThreshold: Double = 10.0,
    val cooldownSecs: Long = 1800,
    val restoreReady: Boolean = false,
    val cpuHistory: List<Double> = emptyList(),
)

/** Reads one `/api/backup` answer. Only the fields that are there are read. */
internal fun parseBackupStatus(o: JSONObject): BackupStatus {
    val active = o.optJSONObject("active")
    val progress = active?.optJSONObject("progress")
    // An engine older than the split answers only "configured", and on those
    // builds a restore really did require the root to exist.
    val restorable =
        if (o.has("restorable")) o.optBoolean("restorable") else o.optBoolean("configured")
    return BackupStatus(
        configured = o.optBoolean("configured"),
        needs = stringList(o.optJSONArray("needs")),
        restorable = restorable,
        needsRestore = stringList(o.optJSONArray("needs_restore")),
        bucket = o.optString("bucket"),
        prefix = o.optString("prefix"),
        root = o.optString("root"),
        tokenTail = o.optJSONObject("token")?.optString("tail").orEmpty(),
        operation = active?.optString("operation").orEmpty(),
        startedAt = active?.optLong("started_at") ?: 0,
        phase = progress?.optString("phase").orEmpty(),
        message = progress?.optString("message").orEmpty(),
        done = progress?.optInt("done") ?: 0,
        total = progress?.optInt("total") ?: 0,
        bytesDone = progress?.optLong("bytes_done") ?: 0L,
        bytesTotal = progress?.optLong("bytes_total") ?: 0L,
        lastRun = backupLastRun(o.optJSONObject("finished")),
        run = parseBackupRun(o.optJSONObject("finished")),
        lastBackup = parseBackupRun(o.optJSONObject("last_backup")),
        excludes = if (o.has("excludes")) stringList(o.optJSONArray("excludes")) else null,
        includes = if (o.has("includes")) stringList(o.optJSONArray("includes")) else null,
        auto = parseAutoBackup(o.optJSONObject("auto")),
    )
}

/** The `auto{}` block. Absent means an engine that does not run backups itself. */
private fun parseAutoBackup(o: JSONObject?): AutoBackupStatus? {
    if (o == null) return null
    return AutoBackupStatus(
        enabled = o.optBoolean("enabled"),
        idleStreakSecs = o.optLong("idle_streak_secs"),
        cpuCurrent = o.optDouble("cpu_current", 0.0),
        lastAutoBackupAt = o.optLong("last_auto_backup_at"),
        idleSecs = o.optLong("idle_secs", 300),
        cpuThreshold = o.optDouble("cpu_threshold", 10.0),
        cooldownSecs = o.optLong("cooldown_secs", 1800),
        restoreReady = o.optBoolean("restore_ready", false),
        cpuHistory = o.optJSONArray("cpu_history")?.let { values ->
            (0 until values.length()).map { index -> values.optDouble(index).coerceIn(0.0, 100.0) }
        }.orEmpty(),
    )
}

/**
 * How the last run ended, in one line the phone can show as it is. The engine
 * keeps the slot's result until it is restarted, so this survives closing the
 * chat — the answer to "did it work?" after the progress line has gone.
 */
private fun backupLastRun(finished: JSONObject?): String {
    val summary = finished?.optJSONObject("summary") ?: return ""
    val operation = finished.optString("operation")
    if (!summary.optBoolean("ok")) {
        return "$operation failed: " + summary.optString("error").ifBlank { "unknown reason" }
    }
    val report = summary.optJSONObject("report") ?: return "$operation finished"
    val seconds = report.optLong("duration_ms") / 1000.0
    return if (operation == "restore") {
        // The run went through the whole manifest, so a short tree is not a
        // stopped run: it is the files named here that the bucket could not
        // supply. Say how many, or the line reads as a complete restore.
        val failed = report.optJSONArray("failed")?.length() ?: 0
        "$operation ${report.optString("name")} — ${report.optInt("files")} files written, " +
            "${report.optInt("unchanged")} already correct, %.1fs".format(seconds) +
            if (failed > 0) ", $failed could not be written" else ""
    } else {
        "$operation ${report.optString("name")} — ${report.optInt("files")} files, " +
            "${com.tulipskun.aixodia.data.model.AttachmentRef.humanSize(report.optLong("uploaded_bytes"))}" +
            " uploaded, ${report.optInt("files_reused")} files reused, %.1fs".format(seconds)
    }
}

/**
 * Reads the engine's `finished` slot into the counts a screen can lay out.
 * A slot holding nothing is no run yet; a slot holding an answer with no report
 * is a run that failed, and the reason is all there is.
 */
internal fun parseBackupRun(finished: JSONObject?): BackupRun? {
    if (finished == null) return null
    val summary = finished.optJSONObject("summary")
    val report = summary?.optJSONObject("report")
    return BackupRun(
        operation = finished.optString("operation"),
        ok = summary?.optBoolean("ok") ?: false,
        startedAt = finished.optLong("started_at"),
        finishedAt = finished.optLong("finished_at"),
        error = summary?.optString("error").orEmpty(),
        report = report?.let {
            BackupRunReport(
                name = it.optString("name"),
                root = it.optString("root"),
                bucket = it.optString("bucket"),
                files = it.optInt("files"),
                dirs = it.optInt("dirs"),
                symlinks = it.optInt("symlinks"),
                bytes = it.optLong("bytes"),
                uploadedBytes = it.optLong("uploaded_bytes"),
                filesReused = it.optInt("files_reused"),
                objectsReused = it.optInt("objects_reused"),
                unchanged = it.optInt("unchanged"),
                deletedManifests = it.optInt("deleted_manifests"),
                skipped = stringList(it.optJSONArray("skipped")),
                failed = stringList(it.optJSONArray("failed")),
                durationMs = it.optLong("duration_ms"),
            )
        },
    )
}

private fun stringList(arr: JSONArray?): List<String> {
    if (arr == null) return emptyList()
    val out = ArrayList<String>(arr.length())
    for (i in 0 until arr.length()) {
        val s = arr.optString(i)
        if (s.isNotBlank()) out.add(s)
    }
    return out
}

class HistoryApi(
    private val settings: SettingsStore,
    private val client: OkHttpClient = OkHttpClient.Builder()
        .dns(ReachableDns)
        .connectTimeout(20, TimeUnit.SECONDS)
        .readTimeout(90, TimeUnit.SECONDS)
        .writeTimeout(30, TimeUnit.SECONDS)
        .callTimeout(150, TimeUnit.SECONDS)
        .build(),
    private val clientToken: ClientToken = ClientToken.passThrough,
) {
    // Every call goes through the Engine API over the stable Named Tunnel;
    // Android never calls Cloudflare D1 directly.
    /**
     * A config snapshot whose [ConnConfig.token] is the already-issued Engine
     * session. GitHub OAuth is used only during sign-in; no Cloudflare
     * credential is used by this app.
     */
    private suspend fun engineConfig(): ConnConfig {
        val raw = settings.current()
        // A blank token must not throw here: the caller turns a 401 into "sign in"
        // and a 200 into data, while an exception here made every screen report
        // a sign-in failure as if the engine were broken.
        val token = runCatching { clientToken.get(raw, settings) }.getOrDefault("")
        return raw.copy(token = token)
    }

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
            client.newCall(req).execute().use { r ->
                val body = r.body?.string().orEmpty()
                if (r.code == 401) {
                    EngineUpdateAnswer.Failed("sign in to AIxodia first")
                } else {
                    EngineUpdateAnswer.parse(body, r.code)
                }
            }
        }.getOrElse {
            android.util.Log.w("Engine", "update: $it")
            EngineUpdateAnswer.Failed("couldn't reach the engine")
        }
    }

    /** Recent engine log entries (newest first), for debugging. */
    suspend fun fetchLogs(limit: Int = 200): List<JSONObject> = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext emptyList()
        runCatching {
            val req = Request.Builder().url("$base/api/logs?limit=$limit")
                .header("Authorization", "Bearer " + c.token)
                .header("Accept", "application/json")
                .get()
                .build()
            client.newCall(req).execute().use { r ->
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

    private fun failure(ok: String, r: okhttp3.Response): String {
        if (r.isSuccessful) return ok
        val reason = runCatching {
            r.body?.string()?.takeIf { it.isNotBlank() }?.let { body ->
                Regex("\"error\"\\s*:\\s*\"([^\"]+)\"").find(body)?.groupValues?.get(1)
            }
        }.getOrNull()
        return if (reason.isNullOrBlank()) "HTTP ${r.code}" else "HTTP ${r.code}: $reason"
    }

    suspend fun terminalTicket(authToken: String? = null): String? = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext null
        runCatching {
            val req = Request.Builder().url("$base/api/terminals/ticket")
                .header("Authorization", "Bearer " + (authToken ?: c.token))
                .post("{}".toRequestBody("application/json".toMediaType()))
                .build()
            client.newCall(req).execute().use { r ->
                val text = r.body?.string().orEmpty()
                runCatching { JSONObject(text).optString("ticket") }.getOrNull().orEmpty().ifBlank { null }
            }
        }.getOrNull()
    }

    /** Ends a shell the phone closed, even when another tab is attached. */
    suspend fun closeTerminal(id: String): Boolean = withContext(Dispatchers.IO) {
        if (id.isBlank()) return@withContext false
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext false
        runCatching {
            val req = Request.Builder().url("$base/api/terminals/${URLEncoder.encode(id, "UTF-8")}")
                .header("Authorization", "Bearer " + c.token)
                .delete().build()
            client.newCall(req).execute().use { it.isSuccessful }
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
        runCatching {
            val req = Request.Builder().url("$base/api/terminals")
                .header("Authorization", "Bearer " + c.token)
                .header("Accept", "application/json")
                .get().build()
            client.newCall(req).execute().use { r ->
                // 404/405 is the engine answering that it has no such route (an
                // older build), which is information; 502/503 from the tunnel is
                // the engine not being there.
                if (r.code == 404 || r.code == 405) return@use TerminalShells.Unlisted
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
        }.getOrDefault(TerminalShells.Unreachable)
    }

    /** Connectivity check for the Settings screen: the engine answers
     *  `/healthz` with `ok`, or this throws with the engine's own answer. */
    suspend fun ping(): Boolean = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext false
        runCatching {
            val req = Request.Builder().url("$base/healthz")
                .header("Authorization", "Bearer " + c.token)
                .header("Accept", "application/json")
                .get().build()
            client.newCall(req).execute().use { r ->
                val text = r.body?.string().orEmpty()
                if (!r.isSuccessful) throw IllegalStateException("Engine HTTP ${r.code}: $text")
                val env = runCatching { JSONObject(text) }.getOrNull()
                    ?: throw IllegalStateException("Engine returned an invalid response")
                if (!env.has("ok") || !env.optBoolean("ok")) {
                    throw IllegalStateException("Engine is not answering health checks")
                }
                true
            }
        }.getOrElse { throw it }
    }

    suspend fun backupStatus(): BackupStatus? = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext null
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/backup")
                .header("Authorization", "Bearer " + c.token)
                .header("Accept", "application/json")
                .get().build()
            client.newCall(req).execute().use { r ->
                if (!r.isSuccessful) return@use null
                parseBackupStatus(JSONObject(r.body!!.string()))
            }
        }.getOrNull()
    }

    /**
     * Starts a backup. The engine answers 202 and keeps working on its own
     * thread, so this returns at once and progress is read from [backupStatus].
     * A busy engine answers 409 with its own reason, which is what shows here.
     */
    suspend fun backupStart(): String = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext "Daemon URL not configured"
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/backup")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .post("{}".toRequestBody("application/json".toMediaType()))
                .build()
            client.newCall(req).execute().use { r ->
                failure("Backup started", r).let { if (r.isSuccessful) it else "Backup failed: $it" }
            }
        }.getOrDefault("Backup failed")
    }

    /**
     * Restores the bucket's backup — the engine keeps one current tree, not a
     * history. The engine refuses anything that does not say `confirm: true`,
     * because a restore overwrites files under its root — the caller has
     * already asked the reader, so this always says yes.
     */
    suspend fun backupRestore(): String = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext "Daemon URL not configured"
        val body = JSONObject().put("confirm", true).toString()
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/backup/restore")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .post(body.toRequestBody("application/json".toMediaType()))
                .build()
            client.newCall(req).execute().use { r ->
                failure("Restore started", r).let { if (r.isSuccessful) it else "Restore failed: $it" }
            }
        }.getOrDefault("Restore failed")
    }

    /**
     * Saves the backup configuration on the engine, which keeps it in D1.
     * A blank [token] is not sent at all: the stored one stays, so changing the
     * bucket never means retyping the key, and a key the phone no longer shows
     * cannot be wiped by accident. A null [excludes] is likewise not sent, and
     * an empty list is — the two mean "leave it alone" and "exclude nothing".
     */
    suspend fun saveBackupConfig(
        token: String,
        bucket: String,
        prefix: String,
        excludes: List<String>? = null,
        includes: List<String>? = null,
        root: String? = null,
    ): String = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext "Daemon URL not configured"
        val body = JSONObject().apply {
            if (token.isNotBlank()) put("token", token.trim())
            if (bucket.isNotBlank()) put("bucket", bucket.trim())
            if (prefix.isNotBlank()) put("prefix", prefix.trim())
            root?.takeIf { it.isNotBlank() }?.let { put("root", it.trim()) }
            excludes?.let { put("excludes", JSONArray(it)) }
            includes?.let { put("includes", JSONArray(it)) }
        }.toString()
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/backup/config")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .put(body.toRequestBody("application/json".toMediaType()))
                .build()
            client.newCall(req).execute().use { r ->
                failure("Backup settings saved", r).let { if (r.isSuccessful) it else "Save failed: $it" }
            }
        }.getOrDefault("Save failed")
    }

    /**
     * Saves the automatic backup's thresholds. Sent apart from the rest of the
     * config because the engine merges a write field by field: a tap on a chip
     * changes the idle window and nothing else, and cannot reach the hub token or
     * the scope by accident.
     */
    suspend fun saveBackupAuto(
        enabled: Boolean,
        idleSecs: Long,
        cpuThreshold: Double,
        cooldownSecs: Long,
    ): String = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext "Daemon URL not configured"
        val body = JSONObject()
            .put("auto_enabled", enabled)
            .put("auto_idle_secs", idleSecs)
            .put("auto_cpu_threshold", cpuThreshold)
            .put("auto_cooldown_secs", cooldownSecs)
            .toString()
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/backup/config")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .put(body.toRequestBody("application/json".toMediaType()))
                .build()
            client.newCall(req).execute().use { r ->
                failure("Auto-backup saved", r).let { if (r.isSuccessful) it else "Save failed: $it" }
            }
        }.getOrDefault("Save failed")
    }

    /**
     * Lists one folder on the engine, for the picker. Read-only and stateless —
     * it stores nothing and takes no job slot, so it answers while a run is
     * configured but idle and while one is in flight.
     */
    suspend fun backupBrowse(path: String): ScopeRead<BackupBrowse> = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext ScopeRead(error = "Daemon URL not configured")
        val url = "$base/api/backup/browse?path=" + URLEncoder.encode(path, "UTF-8")
        runCatchingCancellable {
            val req = Request.Builder().url(url)
                .header("Authorization", "Bearer " + c.token)
                .header("Accept", "application/json")
                .get().build()
            client.newCall(req).execute().use { r ->
                if (!r.isSuccessful) return@use ScopeRead(error = failure("browse", r))
                val body = runCatching { JSONObject(r.body!!.string()) }.getOrNull()
                    ?: return@use ScopeRead(error = "the engine sent an unreadable listing")
                ScopeRead(value = parseBackupBrowse(body))
            }
        }.getOrDefault(ScopeRead(error = "The engine did not answer"))
    }

    /**
     * Asks what a scope would cover, before it is saved or run. The draft fields
     * are what is on screen, not what is in D1: null means "use what the engine
     * already stores", so the preview answers the question the picker is asking
     * without making it true first.
     */
    suspend fun backupPreview(
        root: String? = null,
        includes: List<String>? = null,
        excludes: List<String>? = null,
    ): ScopeRead<BackupPreview> = withContext(Dispatchers.IO) {
        val c = engineConfig()
        val base = absoluteUrl(c.daemonUrl) ?: return@withContext ScopeRead(error = "Daemon URL not configured")
        val body = JSONObject().apply {
            root?.takeIf { it.isNotBlank() }?.let { put("root", it.trim()) }
            includes?.let { put("includes", JSONArray(it)) }
            excludes?.let { put("excludes", JSONArray(it)) }
        }.toString()
        runCatchingCancellable {
            val req = Request.Builder().url("$base/api/backup/preview")
                .header("Authorization", "Bearer " + c.token)
                .header("Content-Type", "application/json")
                .post(body.toRequestBody("application/json".toMediaType()))
                .build()
            client.newCall(req).execute().use { r ->
                if (!r.isSuccessful) return@use ScopeRead(error = failure("preview", r))
                val parsed = runCatching { JSONObject(r.body!!.string()) }.getOrNull()
                    ?: return@use ScopeRead(error = "the engine sent an unreadable preview")
                ScopeRead(value = parseBackupPreview(parsed))
            }
        }.getOrDefault(ScopeRead(error = "The engine did not answer"))
    }

    suspend fun node(): NodeInfo? = withContext(Dispatchers.IO) {
        val base = absoluteUrl(settings.current().daemonUrl) ?: return@withContext null
        runCatchingCancellable {
            val req = Request.Builder().url("$base/healthz")
                .header("Accept", "application/json")
                .get().build()
            client.newCall(req).execute().use { response ->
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


}

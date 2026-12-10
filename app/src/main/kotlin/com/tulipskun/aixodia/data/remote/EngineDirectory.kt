package com.tulipskun.aixodia.data.remote

import android.util.Log
import com.tulipskun.aixodia.EngineCatalog
import com.tulipskun.aixodia.EngineEntry
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.data.runCatchingCancellable
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.withContext
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import java.util.concurrent.TimeUnit

/**
 * Which engines exist, and which one this phone is on.
 *
 * The list is what discovery and sign-in stored from the account's GitHub
 * rendezvous announcement. A list that cannot be refreshed right now is not
 * a failure: the phone keeps the one it stored, because a switcher that
 * empties itself when the network is down is worse than a stale list.
 */
class EngineDirectory(
    private val settings: SettingsStore,
    private val client: OkHttpClient = client(),
    private val clientToken: ClientToken = ClientToken.shared,
    private val engineSession: suspend (base: String, githubToken: String) -> GitHubLogin.Session =
        { base, token -> GitHubLogin.engineSession(base, token) },
) {
    /** The engines as last stored, without asking anyone. */
    suspend fun catalog(): List<EngineEntry> =
        EngineCatalog.parse(settings.engineSnapshot().json)

    /** The engine the pick names, or the first one listed. */
    suspend fun active(): EngineEntry? {
        val snapshot = settings.engineSnapshot()
        return EngineCatalog.select(EngineCatalog.parse(snapshot.json), snapshot.activeId)
    }

    /** What to show: the stored list, and its age in seconds. */
    suspend fun snapshot(): Snapshot = settings.engineSnapshot().toSnapshot()

    internal fun observeSnapshot(): Flow<Snapshot> = settings.engineSnapshotFlow.map { it.toSnapshot() }

    private fun SettingsStore.EngineSnapshot.toSnapshot() = Snapshot(
        engines = EngineCatalog.parse(json),
        activeId = activeId,
        fetchedAt = fetchedAt,
    )

    /**
     * Re-reads the stored catalog. The list itself is maintained by discovery
     * from the rendezvous announcement; there is no registry request to make.
     */
    suspend fun refresh(): Snapshot = snapshot()

    /**
     * Moves the phone to one engine: the selection, the address it names and
     * that engine's own session are written together, so no reader ever sees
     * a new address carrying the previous engine's credential — the room key
     * is the (address, token) pair, and the pair has to move as one.
     *
     * The session is traded with the signed-in GitHub token first. Without a
     * GitHub token there is nothing to trade, so the pick alone is written
     * and discovery exchanges a session for it in the background. A refused
     * exchange likewise still writes the pick: silently staying on the
     * previous engine is worse than landing on the machine the user picked
     * and showing its refusal.
     */
    suspend fun select(id: String): EngineEntry? {
        val entries = catalog()
        val entry = entries.firstOrNull { it.id == id.trim() } ?: return null
        val githubToken = settings.githubToken()
        if (githubToken.isBlank()) {
            settings.selectEngine(entry.id, entry.url)
            return entry
        }
        try {
            val session = engineSession(entry.url, githubToken)
            val published = entries.map { GitHubLogin.Rendezvous(it.url, it.name) }
            val selected = published.firstOrNull { it.base == entry.url }
                ?: GitHubLogin.Rendezvous(entry.url, entry.name)
            settings.saveEngineSession(published, selected, session, githubToken)
        } catch (e: GitHubLogin.Refused) {
            settings.selectEngine(entry.id, entry.url)
        }
        return entry
    }

    /**
     * Asks one address whether it is an engine, without changing the current
     * one. A switch reads this before writing anything: an engine that does not
     * answer /healthz must not become the phone's new address.
     */
    suspend fun probe(url: String): Probe = withContext(Dispatchers.IO) {
        val base = url.trim().trimEnd('/')
        if (!(base.startsWith("https://") || base.startsWith("http://"))) {
            return@withContext Probe(false, "", "not an http(s) address")
        }
        val request = Request.Builder().url("$base/healthz")
            .header("Accept", "application/json")
            .get().build()
        try {
            client.newCall(request).execute().use { response ->
                val body = response.body?.string().orEmpty()
                if (!response.isSuccessful) {
                    return@withContext Probe(false, "", "HTTP ${response.code}")
                }
                val json = runCatching { org.json.JSONObject(body) }.getOrNull()
                    ?: return@withContext Probe(false, "", "not an engine")
                // A dashboard host also answers /healthz with 200 — but with a
                // page, not the engine's `ok` field. Require the field so a
                // wrong address can never be mistaken for a healthy engine.
                if (!json.has("ok")) return@withContext Probe(false, "", "not an engine")
                Probe(
                    ok = json.optBoolean("ok", false),
                    version = json.optString("version"),
                    error = "",
                )
            }
        } catch (e: CancellationException) {
            // The card was taken off screen. That is not an unreachable engine.
            throw e
        } catch (e: Exception) {
            Probe(false, "", e.message ?: "unreachable")
        }
    }

    data class Probe(val ok: Boolean, val version: String, val error: String)

    /**
     * The readings behind one engine's card, or null when it does not answer.
     *
     * It is `/healthz` again — the same request the probe makes — because that is
     * where an engine already publishes its CPU, memory and disk. Nothing new is
     * asked of it, and an engine that is not reachable simply has no reading.
     */
    suspend fun health(url: String): Health? = check(url).health

    /**
     * The readings behind one engine's card, and the reason there are none.
     *
     * null readings alone said "offline" and nothing else: a card with a dead
     * machine, a wrong address and a wall in front of it all drew the same word, so
     * a reader had no way to tell a machine that had stopped from a name that had
     * never been right. The reason is the probe's own error, carried beside the
     * silence.
     */
    suspend fun check(url: String): Check = withContext(Dispatchers.IO) {
        val base = url.trim().trimEnd('/')
        if (!(base.startsWith("https://") || base.startsWith("http://"))) {
            return@withContext Check(null, "not an http(s) address")
        }
        val request = Request.Builder().url("$base/healthz")
            .header("Accept", "application/json")
            .get().build()
        try {
            client.newCall(request).execute().use { response ->
                if (!response.isSuccessful) return@withContext Check(null, "HTTP ${response.code}")
                val health = Health.parse(response.body?.string().orEmpty())
                    ?: return@withContext Check(null, "not an engine")
                Check(health, "")
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            Check(null, e.message ?: "unreachable")
        }
    }

    /** A card's readings, or the sentence that stands where they would be. */
    data class Check(val health: Health?, val error: String)

    data class Snapshot(
        val engines: List<EngineEntry>,
        val activeId: String,
        val fetchedAt: Long,
    ) {
        val active: EngineEntry? get() = EngineCatalog.select(engines, activeId)
    }

    /**
     * Asks the gateway to forget an engine.
     *
     * The registry is written by exactly one Worker, and that is the whole point
     * of asking it: the row is the one place every client reads, so a delete here
     * is a delete in the console's switcher and on the sign-in Worker's revocation
     * list as well. The phone deletes nothing locally — the next [refresh] simply
     * answers without the row.
     *
     * The request carries this phone's session, because a write to the registry is
     * not something an anonymous caller may do. A gateway that says the engine is
     * still beating is reported as exactly that: the machine would rewrite its own
     * row within twenty seconds.
     */
    suspend fun delete(id: String): EngineDeleteAnswer = withContext(Dispatchers.IO) {
        val (base, token) = writeTarget()
            ?: return@withContext EngineDeleteAnswer.Failed("this phone has no gateway address")
        if (token.isBlank()) return@withContext EngineDeleteAnswer.Failed("sign in to AIxodia first")
        val url = "$base/api/engines/$id"
        val answer = runCatchingCancellable {
            val request = Request.Builder().url(url)
                .header("Authorization", "Bearer $token")
                .header("Accept", "application/json")
                .delete()
                .build()
            client.newCall(request).execute().use { response ->
                EngineDeleteAnswer.parse(response.body?.string().orEmpty(), response.code)
            }
        }.getOrElse {
            Log.w("Engines", "delete $id: $it")
            EngineDeleteAnswer.Failed("couldn't reach the gateway")
        }
        if (answer is EngineDeleteAnswer.Deleted) settings.removeEngine(answer.id)
        answer
    }

    /**
     * Gives an engine a name, without moving its id.
     *
     * The id is the machine's own address, so a rename is a caption written into
     * one column the engine never touches. An empty name clears it, and the card
     * goes back to drawing the machine's own name.
     */
    suspend fun rename(id: String, alias: String): EngineRenameAnswer = withContext(Dispatchers.IO) {
        val (base, token) = writeTarget()
            ?: return@withContext EngineRenameAnswer.Failed("this phone has no gateway address")
        if (token.isBlank()) return@withContext EngineRenameAnswer.Failed("sign in to AIxodia first")
        val body = org.json.JSONObject().put("alias", alias).toString()
        val answer = runCatchingCancellable {
            val request = Request.Builder().url("$base/api/engines/$id")
                .header("Authorization", "Bearer $token")
                .header("Content-Type", "application/json")
                .header("Accept", "application/json")
                .patch(body.toRequestBody("application/json".toMediaType()))
                .build()
            client.newCall(request).execute().use { response ->
                EngineRenameAnswer.parse(response.body?.string().orEmpty(), response.code)
            }
        }.getOrElse {
            Log.w("Engines", "rename $id: $it")
            EngineRenameAnswer.Failed("couldn't reach the gateway")
        }
        if (answer is EngineRenameAnswer.Saved) settings.setEngineAlias(answer.id, answer.alias)
        answer
    }

    /**
     * The gateway's address and this phone's session, or null when the phone has
     * no address yet.
     *
     * A registry write goes to the host part of the address the phone already
     * has, exactly like the list read: one address, one Worker, one table.
     */
    companion object {
        /**
         * The one HTTP client the gateway's lists are read with.
         *
         * Shared with the device list rather than built twice: both ask the same
         * host, and a dialler that resolved one name differently from the other
         * would be two opinions about one address.
         */
        fun client(): OkHttpClient = OkHttpClient.Builder()
            .dns(ReachableDns)
            .connectTimeout(10, TimeUnit.SECONDS)
            .readTimeout(10, TimeUnit.SECONDS)
            .callTimeout(15, TimeUnit.SECONDS)
            .build()
    }

    private suspend fun writeTarget(): Pair<String, String>? {
        val base = EngineCatalog.registryUrl(settings.current().daemonUrl) ?: return null
        val token = runCatching { clientToken.get(settings.current(), settings) }.getOrDefault("")
        return base to token
    }
}

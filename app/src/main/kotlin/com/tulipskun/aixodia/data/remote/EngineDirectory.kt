package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.EngineCatalog
import com.tulipskun.aixodia.EngineEntry
import com.tulipskun.aixodia.SettingsStore
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.withContext
import okhttp3.OkHttpClient
import okhttp3.Request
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
    private val unpublish: suspend (token: String, base: String) -> Boolean =
        { token, base -> GitHubLogin.unpublishEngine(token, base) },
) {
    private val _healthRttMs = MutableStateFlow<Map<String, Long>>(emptyMap())

    /** Last successful health round-trip per engine base URL, for debug display. */
    val healthRttMs: StateFlow<Map<String, Long>> = _healthRttMs.asStateFlow()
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
     * Moves the phone to one engine: the selection and the address it names
     * are written together, so no reader ever sees a new id with the old
     * address.
     *
     * No session is traded here any more. The phone presents the GitHub
     * token it signed in with to whichever engine it dials, and every engine
     * the account owns accepts that same token, so a pick is a change of
     * address only. An engine that predates accepting the token refuses it,
     * discovery trades a session for that one engine, and the pick after
     * that clears the preference again.
     */
    suspend fun select(id: String): EngineEntry? {
        val entry = catalog().firstOrNull { it.id == id.trim() } ?: return null
        settings.selectEngine(entry.id, entry.url)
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
        val startedNs = System.nanoTime()
        try {
            client.newCall(request).execute().use { response ->
                if (!response.isSuccessful) return@withContext Check(null, "HTTP ${response.code}")
                val health = Health.parse(response.body?.string().orEmpty())
                    ?: return@withContext Check(null, "not an engine")
                val rttMs = (System.nanoTime() - startedNs) / 1_000_000
                _healthRttMs.value = _healthRttMs.value + (base to rttMs)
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
     * Deletes one engine: takes its entry out of the published rendezvous,
     * then forgets it on this phone.
     *
     * The unpublish comes first and must succeed. A machine that is gone
     * for good otherwise stays in the variable forever — every engine's
     * publish is a read-modify-write that keeps the other entries, and
     * nobody is left to remove a destroyed machine's own. If the entry
     * cannot be taken out (no sign-in, GitHub refuses, the network is
     * down) the delete fails and nothing is forgotten locally either: the
     * card stays and the reason is shown, rather than a delete that only
     * looks done. A machine that is still running publishes itself again
     * at its next start or address change, so it returns to the list on
     * the next refresh; a destroyed one never announces again and stays
     * deleted. Nothing is merely hidden on this phone. When the deleted
     * engine was the active one, the phone moves to the next remaining
     * engine through the same pick a card tap makes.
     */
    suspend fun delete(id: String): EngineDeleteAnswer {
        val entry = catalog().firstOrNull { it.id == id.trim() }
            ?: return EngineDeleteAnswer.Failed("no such engine on this phone")
        val wasActive = settings.currentEngineId() == entry.id
        val token = settings.githubToken()
        if (token.isBlank()) {
            return EngineDeleteAnswer.Failed("sign in with GitHub before deleting an engine")
        }
        val unpublished = try {
            unpublish(token, entry.url)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (e: Exception) {
            return EngineDeleteAnswer.Failed(e.message ?: "could not reach GitHub to delete this engine")
        }
        if (!unpublished) {
            return EngineDeleteAnswer.Failed("could not delete ${entry.id} from the published engines")
        }
        settings.removeEngine(entry.id)
        if (wasActive) {
            catalog().firstOrNull { it.id != entry.id }?.let { select(it.id) }
        }
        return EngineDeleteAnswer.Deleted(entry.id)
    }

    /**
     * Gives an engine a name, without moving its id.
     *
     * The alias is a caption on this phone only — the rendezvous carries
     * addresses, not names a person chose — so this writes the stored
     * catalog and nothing else. An empty name clears it, and the card goes
     * back to drawing the machine's own name.
     */
    suspend fun rename(id: String, alias: String): EngineRenameAnswer {
        val entry = catalog().firstOrNull { it.id == id.trim() }
            ?: return EngineRenameAnswer.Failed("no engine named ${id.trim()} on this phone")
        val clean = alias.trim()
        settings.setEngineAlias(entry.id, clean)
        return EngineRenameAnswer.Saved(entry.id, clean)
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
         * The one HTTP client the engine probes are read with.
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
}

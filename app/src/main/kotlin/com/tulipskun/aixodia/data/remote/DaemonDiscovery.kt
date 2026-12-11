package com.tulipskun.aixodia.data.remote

import android.util.Log
import com.tulipskun.aixodia.ConnConfig
import com.tulipskun.aixodia.EngineCatalog
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.data.model.AiOutput
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

private const val TAG = "DaemonDiscovery"

/** First twelve hex of the SHA-256 of [value] — an identifier, not a secret. */
private fun sha256Prefix12(value: String): String {
    val digest = java.security.MessageDigest.getInstance("SHA-256")
        .digest(value.toByteArray(Charsets.UTF_8))
    return digest.joinToString("") { "%02x".format(it.toInt() and 0xFF) }.take(12)
}

/**
 * What discovery decided to do about the address it just read.
 *
 * The app checks the Engine health endpoint directly; the live socket, not a
 * heartbeat, determines whether the engine is currently connected.
 */
sealed interface Discovery {
    /** The Engine has not announced a different usable address. */
    data object Wait : Discovery

    /** The Engine announced the address already in use. Nothing to write. */
    data object Keep : Discovery

    /** A different configured daemon endpoint was found. Use its URL. */
    data class Adopt(val url: String) : Discovery
}

/**
 * Keeps the daemon address pointing at whatever kernel is currently serving.
 *
 * Discovery checks the saved address first. If it stops working, the GitHub
 * account's repository can tell us where the Engine moved while we were offline.
 *
 * Deliberately not a background service: it runs for as long as the app does,
 * which is the only time a phone can be talked to anyway.
 */
class DaemonDiscovery(
    private val settings: SettingsStore,
    private val history: HistoryApi,
    private val socket: ChatTransport,
    private val scope: CoroutineScope,
    private val findEngines: suspend (String) -> GitHubLogin.Published =
        { GitHubLogin.announcementForToken(it) },
) {
    private val _state = MutableStateFlow(DiscoveryState())
    private val _fetchReport = MutableStateFlow<FetchReport?>(null)

    /** The last announcement read's outcome, for the debug dialog. */
    val fetchReport: StateFlow<FetchReport?> = _fetchReport
    private val checkRequests = Channel<Boolean>(Channel.CONFLATED)

    /** What discovery last saw, for the settings screen to show. */
    val state: StateFlow<DiscoveryState> = _state

    /**
     * The engine instance whose start time was last seen. A different started
     * time means the daemon was replaced: every terminal stream the phone had
     * died with the old process, even though the address did not change.
     */
    private var lastStartedAt = 0L

    fun checkNow() {
        checkRequests.trySend(false)
    }

    /**
     * A check the user asked for: reads the rendezvous announcement even when
     * the current engine is answering and its session is still good, which is
     * the case the routine poll skips — so a second engine published since
     * the last visit appears on this tap instead of on some later failure.
     */
    fun refreshNow() {
        checkRequests.trySend(true)
    }

    fun start() {
        scope.launch {
            socket.frames.collect { frame ->
                if (frame.kind == "daemon") handleFrame(frame)
            }
        }
        scope.launch {
            // Update the label without kicking off more network requests on
            // every socket transition.
            socket.state.collect { lastRow?.let { _state.value = shownFor(it) } }
        }
        scope.launch {
            var forceNext = false
            while (isActive) {
                try {
                    checkEngine(forceNext)
                } catch (cancelled: CancellationException) {
                    throw cancelled
                } catch (e: Exception) {
                    _fetchReport.value = FetchReport(
                        atEpochSec = System.currentTimeMillis() / 1000,
                        ok = false,
                        error = e.message?.take(200).orEmpty(),
                    )
                    Log.w(TAG, "Engine discovery failed: ${e.message}")
                    if (e is GitHubLogin.Refused && e.githubTokenRejected) {
                        // GitHub itself refused the held token outright. A
                        // grant saved before refresh tokens were kept has
                        // nothing that can renew it, so waiting here only
                        // loops: clear it and let the sign-in gate offer a
                        // fresh device flow instead.
                        settings.signOut()
                    }
                    report(DiscoveryPhase.UNREACHABLE, error = e.message?.take(120).orEmpty())
                }
                forceNext = withTimeoutOrNull(30_000L) { checkRequests.receive() } ?: false
            }
        }
    }

    private suspend fun checkEngine(force: Boolean) {
        val current = settings.current()
        if (!settings.isConfigured()) {
            _fetchReport.value = FetchReport(
                atEpochSec = System.currentTimeMillis() / 1000,
                ok = false,
                error = "Not signed in",
            )
            report(DiscoveryPhase.NO_TOKEN)
            return
        }

        val node = history.node()
        if ((force || node?.online != true) && settings.isConfigured()) {
            val githubToken = settings.githubToken()
            if (githubToken.isNotBlank()) {
                val published = findEngines(githubToken)
                val visible = published.engines
                if (visible.isEmpty()) {
                    _fetchReport.value = FetchReport(
                        atEpochSec = System.currentTimeMillis() / 1000,
                        ok = false,
                        sessionTokenPresent = published.sessionToken.isNotBlank(),
                        sessionTokenHash12 = if (published.sessionToken.isBlank()) {
                            ""
                        } else {
                            sha256Prefix12(published.sessionToken)
                        },
                        httpStatus = published.httpStatus,
                        variablePresent = published.variablePresent,
                        error = "Announcement carried no engines",
                    )
                    report(DiscoveryPhase.IDLE, tunnelUrl = current.daemonUrl)
                    return
                }
                val snapshot = settings.engineSnapshot()
                val activeEntry = EngineCatalog.select(
                    EngineCatalog.parse(snapshot.json),
                    snapshot.activeId,
                )
                val target = visible.firstOrNull { it.engine == activeEntry?.name }
                    ?: visible.firstOrNull { normalise(it.base) == normalise(current.daemonUrl) }
                    ?: visible.first()
                val moved = normalise(target.base) != normalise(current.daemonUrl)
                val saved = settings.saveEngineCatalog(
                    visible,
                    target.base,
                    githubToken,
                    current.daemonUrl,
                    published.sessionToken,
                )
                _fetchReport.value = FetchReport(
                    atEpochSec = System.currentTimeMillis() / 1000,
                    ok = true,
                    engines = visible.map { entry -> "${entry.engine} -> ${entry.base}" },
                    sessionTokenPresent = published.sessionToken.isNotBlank(),
                    sessionTokenHash12 = if (published.sessionToken.isBlank()) {
                        ""
                    } else {
                        sha256Prefix12(published.sessionToken)
                    },
                    savedToCatalog = saved,
                    movedTo = if (moved) target.base else "",
                    httpStatus = published.httpStatus,
                    variablePresent = published.variablePresent,
                    error = if (saved) "" else "Read OK, but the catalog was not saved",
                )
                if (moved) {
                    // The address moved: point at the new one. No session is
                    // traded for it — the GitHub token presented directly is
                    // the credential on every engine the account owns.
                    settings.saveDaemon(target.base)
                    lastStartedAt = 0L
                    socket.reconnect()
                    report(DiscoveryPhase.CONNECTED, tunnelUrl = target.base)
                    return
                }
                report(DiscoveryPhase.IDLE, tunnelUrl = current.daemonUrl)
                return
            }
        }

        val latest = settings.current()
        if (latest.daemonUrl == current.daemonUrl) handleNode(node, latest)
    }

    private suspend fun handleFrame(frame: AiOutput) {
        if (!frame.daemonOnline) return
        val current = try {
            settings.current()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (e: Exception) {
            Log.w(TAG, "settings read failed: ${e.message}")
            report(DiscoveryPhase.UNREACHABLE, error = e.message?.take(120).orEmpty())
            return
        }
        handleNode(
            NodeInfo(
                tunnelUrl = frame.daemonUrl,
                version = frame.daemonVersion,
                online = frame.daemonUrl.isNotBlank(),
                startedAt = frame.daemonStarted,
            ),
            current,
        )
    }

    private suspend fun handleNode(node: NodeInfo?, current: ConnConfig) {
        if (settings.githubToken().isBlank()) {
            report(DiscoveryPhase.NO_TOKEN)
            return
        }
        if (node == null) {
            // A manually selected address with no GitHub discovery can still
            // reset to the saved catalog entry.
            if (!settings.isConfigured() && settings.healDaemon()) {
                Log.i(TAG, "daemon address was not an engine; using the saved selection")
                socket.reconnect()
            }
            report(DiscoveryPhase.IDLE, tunnelUrl = current.daemonUrl)
            return
        }

        val started = node.startedAt
        val replaced = started > 0L && lastStartedAt > 0L && started != lastStartedAt
        if (started > 0L) lastStartedAt = started
        when (val action = decide(current.daemonUrl, node)) {
            is Discovery.Adopt -> {
                Log.i(TAG, "daemon endpoint changed: adopting ${action.url}")
                settings.saveDaemon(action.url)
                socket.reconnect()
                report(DiscoveryPhase.CONNECTED, tunnelUrl = action.url, version = node.version)
            }

            Discovery.Keep -> {
                if (replaced) {
                    Log.i(TAG, "engine restarted at $started; redialing socket and terminal")
                    socket.reconnect()
                }
                report(DiscoveryPhase.CONNECTED, tunnelUrl = node.tunnelUrl, version = node.version)
            }

            Discovery.Wait -> report(DiscoveryPhase.IDLE, tunnelUrl = current.daemonUrl)
        }
    }

    /**
     * Records what the row said and publishes it through the socket's answer.
     * The row is only remembered so a later socket transition can be reported
     * without another health request.
     */
    private fun report(
        phase: DiscoveryPhase,
        tunnelUrl: String = "",
        version: String = "",
        error: String = "",
    ) {
        val row = Row(phase, tunnelUrl, version, error)
        lastRow = row
        _state.value = shownFor(row)
    }

    private fun shownFor(row: Row): DiscoveryState {
        val shown = phaseFor(row.phase, socket.state.value)
        return DiscoveryState(
            phase = shown,
            tunnelUrl = row.tunnelUrl,
            version = row.version,
            online = shown == DiscoveryPhase.CONNECTED,
            error = row.error,
        )
    }

    /** The last Engine health result, kept for the socket's side of the label. */
    private data class Row(
        val phase: DiscoveryPhase,
        val tunnelUrl: String,
        val version: String,
        val error: String,
    )

    private var lastRow: Row? = null

    companion object {
        /** Reads a push into a decision. Separate from the frame handling so it can be tested. */
        fun decide(currentUrl: String, node: NodeInfo?): Discovery {
            val url = node?.tunnelUrl?.trim().orEmpty()
            // No endpoint has been configured yet.
            if (url.isEmpty()) return Discovery.Wait
            // A missing endpoint must never erase a working address.
            if (node?.online != true) return Discovery.Wait
            if (normalise(url) == normalise(currentUrl)) return Discovery.Keep
            // Only the engine this phone is on may move it. Every engine
            // announces its own address on its own socket, so adopting whatever
            // was heard last would drag the user back to the machine they just
            // switched away from — and with one hostname serving all of them,
            // the name in the path is what tells them apart.
            if (EngineCatalog.engineIdOf(url) != EngineCatalog.engineIdOf(currentUrl)) {
                return Discovery.Wait
            }
            return Discovery.Adopt(url)
        }

        /**
         * Reads the row and the live socket into what the settings screen may
         * claim. Separate from the publishing so it can be tested: the row names
         * an engine, and only the transport says whether this phone has it.
         */
        fun phaseFor(row: DiscoveryPhase, transport: ConnState): DiscoveryPhase =
            if (row == DiscoveryPhase.CONNECTED && transport != ConnState.ONLINE) {
                DiscoveryPhase.ANNOUNCED
            } else {
                row
            }

        /** A trailing slash is not a different daemon, and would rewrite settings. */
        private fun normalise(url: String): String = url.trim().trimEnd('/')
    }
}

enum class DiscoveryPhase {
    /** No GitHub session yet. */
    NO_TOKEN,

    /** Engine is not reachable at the configured address. */
    IDLE,

    /**
     * The Engine announced its URL, but the transport is not connected.
     */
    ANNOUNCED,

    /** The Engine is reachable and the transport is connected. */
    CONNECTED,

    /** The Engine health endpoint could not be reached. */
    UNREACHABLE,
}

data class DiscoveryState(
    val phase: DiscoveryPhase = DiscoveryPhase.IDLE,
    val tunnelUrl: String = "",
    val version: String = "",
    val online: Boolean = false,
    val error: String = "",
)

/**
 * What the last announcement read actually did, for the debug dialog.
 * The token itself is never carried here — only that one was present and
 * the first twelve hex of its SHA-256, enough to tell whether the phone
 * and the engines are looking at the same credential.
 */
data class FetchReport(
    val atEpochSec: Long = 0,
    val ok: Boolean = false,
    val engines: List<String> = emptyList(),
    val sessionTokenPresent: Boolean = false,
    val sessionTokenHash12: String = "",
    val savedToCatalog: Boolean = false,
    val movedTo: String = "",
    val httpStatus: Int = 0,
    val variablePresent: Boolean = false,
    val error: String = "",
)

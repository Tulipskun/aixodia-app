package com.tulipskun.aixodia

import android.content.Context
import androidx.datastore.core.handlers.ReplaceFileCorruptionHandler
import androidx.datastore.preferences.core.MutablePreferences
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.emptyPreferences
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.intPreferencesKey
import androidx.datastore.preferences.core.longPreferencesKey
import androidx.datastore.preferences.core.stringPreferencesKey
import androidx.datastore.preferences.preferencesDataStore
import com.tulipskun.aixodia.data.remote.GitHubLogin
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.json.JSONArray
import org.json.JSONObject

/**
 * The app's settings, on disk.
 *
 * A settings file can be left half written — a process killed in the middle of a
 * save, a phone that died with the write in its buffer — and DataStore cannot
 * read it: it threw "Protocol message contained an invalid tag (zero)" during
 * startup and the app died before drawing anything. Measured on a phone that had
 * been force-stopped during a save, twice, with the app unable to open at all.
 *
 * A file that cannot be read is replaced by an empty one, so a corrupt save costs
 * the settings and not the app. Nothing here is worth a phone that cannot open
 * the program that would let someone set it right.
 */
private val Context.ds by preferencesDataStore(
    name = "aixodia",
    corruptionHandler = ReplaceFileCorruptionHandler { emptyPreferences() },
)

/**
 * Android Keystore protects the GitHub credential used for discovery and the
 * Engine session used for app requests.
 */
class SettingsStore(private val ctx: Context) {
    // The store is an app-lifetime singleton, so its hot flows live as long
    // as it does. Keeping the last real value in a StateFlow is what stops
    // a revisited screen from painting guessed defaults — a switch thumb at
    // the wrong edge, a chip selected that is not — for the frames before
    // DataStore answers, and distinctUntilChanged stops every unrelated
    // write (engine readings, statuses, clocks) from re-emitting into
    // screens that never changed, which read as buttons flickering.
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private fun <T> Flow<T>.hot(initial: T): StateFlow<T> =
        distinctUntilChanged().stateIn(scope, SharingStarted.Eagerly, initial)

    private val endpoint = stringPreferencesKey("endpoint")
    private val daemonUrl = stringPreferencesKey("daemon_url")
    // The GitHub token the account signed in with, sealed by the Android
    // Keystore. It is what finds the engine (reading the rendezvous variable)
    // and what proves the owner to it on the next launch, so it has to outlive
    // the process; it is never logged and never leaves the phone except in the
    // two calls that need it.
    private val githubAccess = stringPreferencesKey("github_token_sealed")
    // The refresh token issued beside the access token, sealed the same
    // way, and when the access token runs out (epoch seconds; absent
    // means a sign-in from before either was kept, which cannot renew).
    // GitHub App user tokens expire after eight hours; without renewing
    // from this, the sign-in silently died every day.
    private val githubRefresh = stringPreferencesKey("github_refresh_sealed")
    private val githubTokenExpiresAt = longPreferencesKey("github_token_expires_at")
    // The one session token every engine of this account shares, as last
    // announced in the rendezvous variable. This — never the GitHub
    // token — is what the phone presents to an engine, so an engine
    // expiry of the GitHub token can no longer lock the phone out.
    private val sessionTokenKey = stringPreferencesKey("session_token_sealed")
    // Whether pressing Refresh on the Engines page opens the discovery
    // debug dialog. On until turned off: the fetch outcome is otherwise
    // invisible, and a silent failure looks like a working refresh.
    private val debugMode = booleanPreferencesKey("debug_mode")
    // The settled keyboard height in px, last learned by the terminal
    // view. A keyboard's height rarely changes, so the view resizes to
    // the remembered height the moment an animation lands on it.
    private val keyboardHeightPx = intPreferencesKey("keyboard_height_px")
    private val sessionId = stringPreferencesKey("session_id")
    // The live shells of one engine, under keys suffixed with that engine's
    // scope (EngineCatalog.engineScopeOf): ids are only meaningful on the
    // machine that issued them, so one engine's tabs must never be dialled on
    // another, and switching back finds them where they were left. The scope
    // is part of the key name, which keeps every value in the plain format it
    // already had.
    private fun terminalSessionIdKey(engine: String) =
        stringPreferencesKey("terminal_session_id@$engine")
    private fun terminalSessionIdsKey(engine: String) =
        stringPreferencesKey("terminal_session_ids@$engine")
    // id -> pid of each live shell, so a tab can say which process it is and a
    // reconnect can show the same identity before the engine's ready frame.
    private fun terminalSessionPidsKey(engine: String) =
        stringPreferencesKey("terminal_session_pids@$engine")
    // Tabs the user closed that the engine still lists. A close is a DELETE the
    // engine may not hear (it is exactly when it is restarting), and the shell
    // survives that in its holder; this is what makes the retry — and the fact
    // that the tab must stay gone — outlive the process.
    private fun terminalClosedIdsKey(engine: String) =
        stringPreferencesKey("terminal_closed_ids@$engine")
    // The daemon's start time, kept so the header's uptime counter has a number
    // the moment the app opens — before the Engine health check confirms it.
    private val daemonStartedAt = stringPreferencesKey("daemon_started_at")
    // When the machine the daemon runs on booted. The counter shows this rather
    // than the process start, because an engine update restarts the process and
    // the box has stayed up through it.
    private val daemonBootAt = stringPreferencesKey("daemon_boot_at")
    // Which counts the footer shows, in order. A stored comma-separated list of
    // TokenField names, because providers differ: Anthropic reports no
    // reasoning count, so a reasoning field there would print a zero that means
    // "this provider does not say" rather than "the model did not think".
    private val tokenFields = stringPreferencesKey("token_fields")
    private val tokenFieldsByProvider =
        stringPreferencesKey("token_fields_by_provider")
    private val providersCache = stringPreferencesKey("providers_cache")
    // The tunnel that produced providers_cache. A new engine (or a different
    // account behind the same app) must not inherit the old provider list.
    private val providersCacheUrl = stringPreferencesKey("providers_cache_url")
    // The engines the gateway last listed, the one the user picked, and when that
    // list was read. Kept so a phone that opens without a network still has a
    // switcher, and so the pick survives a restart.
    private val enginesJson = stringPreferencesKey("engines_json")
    private val activeEngineId = stringPreferencesKey("active_engine_id")
    private val enginesFetchedAt = stringPreferencesKey("engines_fetched_at")
    // Whether the app may punch a direct path to an engine at all: WebRTC data
    // channels and the UDP transport both count as one. Off unless asked for —
    // a direct path is only ever faster on a network that lets it through, and
    // every attempt that does not lands as a stalled dial in front of a
    // WebSocket that worked. Per-engine exceptions live in p2pOverrides.
    private val p2pDirect = booleanPreferencesKey("p2p_direct")
    // Engine id -> whether that one engine may be dialed directly, as JSON. An
    // id that is absent follows p2pDirect: a phone that has never expressed an
    // opinion about an engine must not have one stored for it, or turning the
    // default on later would silently skip the machines nobody chose for.
    private val p2pOverrides = stringPreferencesKey("p2p_overrides")
    // The folder the file manager was last looking at. It is the machine's path,
    // not the phone's, and the reader expects to come back to where they were.
    private val filesPath = stringPreferencesKey("files_path")
    // Which column the file manager sorts by, and which way. The two choices
    // are one value so a redraw can never see a new column with the old direction.
    private val filesSort = stringPreferencesKey("files_sort")
    // The windows behind the engine cards' charts, as JSON keyed by engine id. A
    // graph is a history this phone collected, so it outlives both the screen and
    // the process: reopening the app must not start the strip over.
    private val engineReadingsJson = stringPreferencesKey("engine_readings_json")
    private val ENGINE_STATUSES = stringPreferencesKey("engine_statuses_json")
    // How sharp the reader wants the machine's screen. The engine reports its own
    // quality on connect, so this only records what this phone chose; without it
    // every revisit opened at whatever the engine's last default was.
    private val screenQuality = intPreferencesKey("screen_quality")
    // The frame rate this phone asks for, in frames per second. Kept beside the
    // quality for the same reason: a redial repeats it, and without the store a
    // revisit would open at the engine's default again.
    private val screenFps = intPreferencesKey("screen_fps")
    // Whether a finger pushes the pointer around or is the pointer, and which
    // codec the picture uses. Both are choices about this phone's link, so both
    // are kept here rather than on the engine.
    private val screenInputMode = stringPreferencesKey("screen_input_mode")
    private val screenCodec = stringPreferencesKey("screen_codec")
    // How hard a key press or a long-press kicks back, as a HapticStrength
    // name. Kept here beside the other screen choices; unrecognised or
    // absent reads back as the light default.
    private val hapticStrength = stringPreferencesKey("haptic_strength")
    private val terminalFontSize = intPreferencesKey("terminal_font_size")
    private val terminalCursorStyle = intPreferencesKey("terminal_cursor_style")

    /** The footer format for a provider, falling back to the shared default. */
    fun tokenFieldsFlow(provider: String) = ctx.ds.data.map { prefs ->
        val byProvider = prefs[tokenFieldsByProvider].orEmpty()
            .split(';')
            .firstOrNull { it.substringBefore('=') == provider }
            ?.substringAfter('=')
        val spec = byProvider?.takeIf { it.isNotBlank() } ?: prefs[tokenFields]
        com.tulipskun.aixodia.ui.display.TokenField.parse(spec.orEmpty())
    }

    suspend fun setTokenFields(spec: String) {
        ctx.ds.edit { it[tokenFields] = spec }
    }

    /** Pins a field list to one provider, leaving the shared one untouched. */
    suspend fun setTokenFieldsForProvider(provider: String, spec: String) {
        ctx.ds.edit { prefs ->
            val kept = prefs[tokenFieldsByProvider].orEmpty()
                .split(';')
                .filter { it.isNotBlank() && it.substringBefore('=') != provider }
            val entry = "$provider=$spec"
            prefs[tokenFieldsByProvider] = (kept + entry).joinToString(";")
        }
    }

    // No engine address ships with the app. Until one is saved — typed in
    // Settings, adopted from a selection, or discovered from the signed-in
    // account — the empty string is the honest answer, and every caller treats
    // it as "no engine yet" instead of dialling a host nobody chose.
    val endpointFlow: StateFlow<String> = ctx.ds.data.map { it[endpoint]?.takeIf(String::isNotBlank).orEmpty() }.hot("")
    val daemonUrlFlow: StateFlow<String> = ctx.ds.data.map { it[daemonUrl]?.takeIf(String::isNotBlank).orEmpty() }.hot("")
    internal val roomSessionFlow = ctx.ds.data
        .map { it[daemonUrl].orEmpty() to it[githubAccess].orEmpty() }
        .distinctUntilChanged()
        .map { (base, sealed) -> base to TokenCipher.open(sealed) }
    val sessionFlow: StateFlow<String> = ctx.ds.data.map { it[sessionId] ?: "" }.hot("")
    /** The folder the file manager opens on: where the reader last was. */
    val filesPathFlow: Flow<String> = ctx.ds.data.map { it[filesPath]?.takeIf(String::isNotBlank) ?: "/" }

    /** The column and direction the file manager last used, as `"name:asc"`. */
    val filesSortFlow: Flow<String> = ctx.ds.data.map { it[filesSort]?.takeIf(String::isNotBlank) ?: "name:asc" }

    /** The quality this phone asked for last, or null when it never chose. */
    suspend fun screenQuality(): Int? = ctx.ds.data.first()[screenQuality]

    suspend fun saveScreenQuality(value: Int) {
        ctx.ds.edit { it[screenQuality] = value }
    }

    /** The frame rate this phone asked for last, or null when it never chose. */
    suspend fun screenFps(): Int? = ctx.ds.data.first()[screenFps]

    suspend fun saveScreenFps(value: Int) {
        ctx.ds.edit { it[screenFps] = value }
    }

    /** How a finger becomes the pointer: "trackpad" or "direct". */
    suspend fun screenInputMode(): String? = ctx.ds.data.first()[screenInputMode]

    suspend fun saveScreenInputMode(value: String) {
        ctx.ds.edit { it[screenInputMode] = value }
    }

    /** How hard key presses and long-presses kick back; light until chosen. */
    val hapticStrengthFlow: StateFlow<HapticStrength> =
        ctx.ds.data.map { HapticStrength.parse(it[hapticStrength]) }.hot(HapticStrength.LIGHT)

    suspend fun hapticStrength(): HapticStrength = hapticStrengthFlow.first()

    suspend fun saveHapticStrength(value: HapticStrength) {
        ctx.ds.edit { it[hapticStrength] = value.name }
    }

    /** Terminal cell text size in sp; 13 until the reader picks another. */
    val terminalFontSizeFlow: StateFlow<Float> = ctx.ds.data.map {
        (it[terminalFontSize] ?: 13).coerceIn(10, 24).toFloat()
    }.hot(13f)

    suspend fun saveTerminalFontSize(sizeSp: Int) {
        ctx.ds.edit { it[terminalFontSize] = sizeSp.coerceIn(10, 24) }
    }

    /** 0 block, 1 underline, 2 bar. */
    val terminalCursorStyleFlow: StateFlow<Int> = ctx.ds.data.map {
        (it[terminalCursorStyle] ?: 0).coerceIn(0, 2)
    }.hot(0)

    suspend fun saveTerminalCursorStyle(style: Int) {
        ctx.ds.edit { it[terminalCursorStyle] = style.coerceIn(0, 2) }
    }

    /** "jpeg" or "h264"; null leaves the engine's own default alone. */
    suspend fun screenCodec(): String? = ctx.ds.data.first()[screenCodec]

    suspend fun saveScreenCodec(value: String) {
        ctx.ds.edit { it[screenCodec] = value }
    }

    suspend fun saveFilesPath(path: String) {
        val clean = path.trim().ifBlank { "/" }
        ctx.ds.edit { it[filesPath] = clean }
    }

    suspend fun saveFilesSort(value: String) {
        ctx.ds.edit { it[filesSort] = value.trim().ifBlank { "name:asc" } }
    }

    val daemonStartedAtFlow: Flow<Long> =
        ctx.ds.data.map { it[daemonStartedAt]?.toLongOrNull() ?: 0L }
    val daemonBootAtFlow: Flow<Long> =
        ctx.ds.data.map { it[daemonBootAt]?.toLongOrNull() ?: 0L }

    /** The engine catalog as last read: JSON, selected id, and when it was read. */
    data class EngineSnapshot(
        val json: String,
        val activeId: String,
        val fetchedAt: Long,
    )

    val activeEngineIdFlow: Flow<String> = ctx.ds.data.map { it[activeEngineId].orEmpty() }

    internal val engineSnapshotFlow: Flow<EngineSnapshot> = ctx.ds.data.map { prefs ->
        EngineSnapshot(
            json = prefs[enginesJson].orEmpty(),
            activeId = prefs[activeEngineId].orEmpty(),
            fetchedAt = prefs[enginesFetchedAt]?.toLongOrNull() ?: 0L,
        )
    }.distinctUntilChanged()

    suspend fun engineSnapshot(): EngineSnapshot = engineSnapshotFlow.first()

    /**
     * Reads the window [saveEngineReadings] wrote, or the empty string.
     */
    /** Last known online/offline state per engine.id persisted as JSON. */
    suspend fun engineStatuses(): Map<String, Boolean> {
        val raw = ctx.ds.data.first()[ENGINE_STATUSES].orEmpty()
        if (raw.isBlank()) return emptyMap()
        return runCatching {
            val obj = JSONObject(raw)
            buildMap {
                val keys = obj.keys()
                while (keys.hasNext()) {
                    val k = keys.next()
                    put(k, obj.optBoolean(k, false))
                }
            }
        }.getOrDefault(emptyMap())
    }

    /** Persist the latest probed online/offline state for a single engine. */
    suspend fun saveEngineStatus(engineId: String, online: Boolean) {
        if (engineId.isBlank()) return
        ctx.ds.edit { prefs ->
            val current = prefs[ENGINE_STATUSES].orEmpty()
            val obj = runCatching {
                if (current.isBlank()) JSONObject() else JSONObject(current)
            }.getOrDefault(JSONObject())
            obj.put(engineId, online)
            prefs[ENGINE_STATUSES] = obj.toString()
        }
    }



    suspend fun engineReadings(): String = ctx.ds.data.first()[engineReadingsJson].orEmpty()

    /** Replaces the stored windows. Throttled by its caller, not here. */
    suspend fun saveEngineReadings(json: String) {
        ctx.ds.edit { it[engineReadingsJson] = json }
    }

    /**
     * The address selection, written together with the address it names.
     *
     * Both keys land in one `edit`: a reader must never see a new id next to
     * the old address (or the reverse). `writeDaemon` also clears the provider
     * cache when the address changes, so fold its work into this same edit
     * instead of calling it and writing the id in a second transaction.
     */
    suspend fun selectEngine(id: String, url: String) {
        val cleanId = id.trim()
        if (cleanId.isEmpty()) return
        val clean = url.trim().trimEnd('/')
        ctx.ds.edit {
            // An entry whose address is unknown must not erase the address in
            // use: the selection changes, the dial target stays until a real
            // one is published for it.
            if (clean.isNotBlank()) it.writeDaemon(clean)
            it[activeEngineId] = cleanId
        }
    }

    suspend fun currentEngineId(): String = activeEngineIdFlow.first()

    /**
     * The whole published catalog, with [activeBase] selected. A name a person
     * gave an engine is local to this phone now and survives the refresh: the
     * rendezvous carries only addresses, so the alias is matched by address
     * from whatever catalog was stored before.
     */
    private fun MutablePreferences.writeEngineCatalog(
        published: List<GitHubLogin.Rendezvous>,
        activeBase: String,
    ) {
        val aliases = EngineCatalog.parse(this[enginesJson].orEmpty())
            .associate { it.url to it.alias }
        val entries = published
            .map { found ->
            EngineEntry(
                id = found.base,
                name = found.engine.ifBlank { found.base },
                url = found.base,
                online = found.base == activeBase,
                alias = aliases[found.base].orEmpty(),
            )
        }
        writeCatalogEntries(entries)
        this[activeEngineId] = activeBase
    }

    private fun MutablePreferences.writeCatalogEntries(entries: List<EngineEntry>) {
        val array = JSONArray()
        for (entry in entries) {
            array.put(
                JSONObject()
                    .put("id", entry.id)
                    .put("name", entry.name)
                    .put("url", entry.url)
                    .put("subtitle", entry.subtitle)
                    .put("tag", entry.tag)
                    .put("online", entry.online)
                    .put("version", entry.version)
                    .put("alias", entry.alias),
            )
        }
        this[enginesJson] = JSONObject().put("engines", array).toString()
        this[enginesFetchedAt] = (System.currentTimeMillis() / 1000).toString()
    }

    /**
     * Refreshes the stored catalog from what discovery published, without
     * touching the session: an engine that merely moved is repointed here,
     * and the session exchange that follows writes the credential.
     */
    suspend fun saveEngineCatalog(
        published: List<GitHubLogin.Rendezvous>,
        activeBase: String,
        githubToken: String,
        previousAddress: String? = null,
        sessionToken: String = "",
    ): Boolean {
        var saved = false
        ctx.ds.edit {
            if (githubToken != TokenCipher.open(it[githubAccess].orEmpty())) return@edit
            if (previousAddress != null && it[daemonUrl] != previousAddress) return@edit
            it.writeEngineCatalog(published, activeBase)
            // The announcement's shared credential replaces the held one;
            // an announcement without one (engines not yet updated) keeps
            // whatever was held rather than blanking a working token.
            if (sessionToken.isNotBlank()) {
                it[sessionTokenKey] = TokenCipher.seal(sessionToken.trim())
            }
            saved = true
        }
        return saved
    }

    /** Names one stored engine, locally; the machine's own name is untouched. */
    suspend fun setEngineAlias(id: String, alias: String) {
        ctx.ds.edit { prefs ->
            val entries = EngineCatalog.parse(prefs[enginesJson].orEmpty())
                .map { if (it.id == id) it.copy(alias = alias) else it }
            prefs.writeCatalogEntries(entries)
        }
    }

    /**
     * Takes one engine out of the stored catalog.
     *
     * Nothing local is remembered about it afterwards: deleting means the
     * caller has already taken the engine's entry out of the published
     * rendezvous, so a destroyed machine stays gone because nobody
     * announces it any more, while a machine that is still running
     * publishes itself again and returns here on the next refresh. When
     * the removed engine was the active one, no address is pointed at it
     * any more: the caller selects the next engine when one remains.
     */
    suspend fun removeEngine(id: String) {
        ctx.ds.edit { prefs ->
            val parsed = EngineCatalog.parse(prefs[enginesJson].orEmpty())
            val entries = parsed.filter { it.id != id }
            prefs.writeCatalogEntries(entries)
            // The engine's direct-path exception goes with it: a machine that
            // comes back on the same id is a machine nobody has chosen for.
            prefs.writeP2pOverrides(readP2pOverrides(prefs).minus(id))
            if (prefs[activeEngineId] == id) {
                prefs[activeEngineId] = ""
                prefs.writeDaemon("")
            }
        }
    }

    suspend fun current(): ConnConfig {
        val prefs = ctx.ds.data.first()
        return ConnConfig(
            endpoint = prefs[endpoint]?.takeIf(String::isNotBlank).orEmpty(),
            daemonUrl = prefs[daemonUrl]?.takeIf(String::isNotBlank).orEmpty(),
            token = "",
            sessionId = prefs[sessionId].orEmpty(),
        )
    }

    suspend fun signOut() {
        ctx.ds.edit {
            it.remove(githubAccess)
            it.remove(githubRefresh)
            it.remove(githubTokenExpiresAt)
            it.remove(sessionTokenKey)
        }
    }

    /** The shared engine session token from the last announcement, or blank. */
    suspend fun sessionToken(): String =
        TokenCipher.open(ctx.ds.data.first()[sessionTokenKey].orEmpty())

    /** Whether Refresh shows the discovery debug dialog. On until turned off. */
    val debugModeFlow: StateFlow<Boolean> =
        ctx.ds.data.map { it[debugMode] ?: true }.hot(true)

    suspend fun saveDebugMode(on: Boolean) {
        ctx.ds.edit { it[debugMode] = on }
    }

    /**
     * Whether an engine may be reached over a direct (P2P) path: WebRTC data
     * channels and the UDP transport, both of which are a hole punched through
     * NAT. Off until turned on, because the WebSocket works everywhere and a
     * punched path that fails costs a dial that has to time out first.
     */
    val p2pDirectFlow: StateFlow<Boolean> =
        ctx.ds.data.map { it[p2pDirect] ?: false }.hot(false)

    suspend fun saveP2pDirect(on: Boolean) {
        ctx.ds.edit { it[p2pDirect] = on }
    }

    /** Engine id -> that engine's own answer, overriding [p2pDirectFlow]. */
    internal val p2pOverridesFlow: Flow<Map<String, Boolean>> =
        ctx.ds.data.map { readP2pOverrides(it) }.distinctUntilChanged()

    /**
     * What this engine does, in words the menu can draw: on, off, or following
     * the app's setting. `null` removes the exception, which is the only way
     * back to following the default.
     */
    suspend fun saveP2pOverride(id: String, on: Boolean?) {
        val clean = id.trim()
        if (clean.isEmpty()) return
        ctx.ds.edit { prefs ->
            val next = readP2pOverrides(prefs).toMutableMap()
            if (on == null) next.remove(clean) else next[clean] = on
            prefs.writeP2pOverrides(next)
        }
    }

    /** The last settled keyboard height in px; 0 until learned. */
    val keyboardHeightFlow: Flow<Int> =
        ctx.ds.data.map { it[keyboardHeightPx] ?: 0 }

    suspend fun saveKeyboardHeight(px: Int) {
        if (px <= 0) return
        ctx.ds.edit { it[keyboardHeightPx] = px }
    }

    private fun readP2pOverrides(prefs: Preferences): Map<String, Boolean> {
        val raw = prefs[p2pOverrides].orEmpty()
        if (raw.isBlank()) return emptyMap()
        val body = try {
            JSONObject(raw)
        } catch (_: Exception) {
            return emptyMap()
        }
        val out = LinkedHashMap<String, Boolean>(body.length())
        for (key in body.keys()) out[key] = body.optBoolean(key, false)
        return out
    }

    private fun MutablePreferences.writeP2pOverrides(map: Map<String, Boolean>) {
        if (map.isEmpty()) {
            remove(p2pOverrides)
            return
        }
        val body = JSONObject()
        map.forEach { (id, on) -> body.put(id, on) }
        this[p2pOverrides] = body.toString()
    }

    private val tokenRefreshLock = Mutex()

    /**
     * The GitHub access token, renewed first when it is about to expire.
     *
     * The token lives eight hours; the refresh beside it lives six
     * months. Renewing here — the one funnel every caller already goes
     * through — means a phone that comes back after a day reconnects
     * instead of presenting a dead token everywhere. A failed renewal
     * hands back the held token rather than blanking it: the caller's
     * own 401 is the honest report, and a transient network dip must
     * not look like a sign-out. A grant from before refresh tokens
     * were kept has no expiry recorded and is returned as-is.
     */
    suspend fun githubToken(): String {
        val prefs = ctx.ds.data.first()
        val access = TokenCipher.open(prefs[githubAccess].orEmpty())
        if (access.isBlank()) return ""
        if (!renewalDue(prefs)) return access
        return tokenRefreshLock.withLock {
            val held = ctx.ds.data.first()
            val heldAccess = TokenCipher.open(held[githubAccess].orEmpty())
            if (heldAccess.isBlank() || !renewalDue(held)) return@withLock heldAccess
            val refresh = TokenCipher.open(held[githubRefresh].orEmpty())
            val renewed = GitHubLogin.refreshToken(refresh) ?: return@withLock heldAccess
            saveGithubGrant(renewed)
            renewed.accessToken
        }
    }

    private fun renewalDue(prefs: Preferences): Boolean {
        if (TokenCipher.open(prefs[githubRefresh].orEmpty()).isBlank()) return false
        val expiresAt = prefs[githubTokenExpiresAt] ?: return false
        return expiresAt - System.currentTimeMillis() / 1000 <= 60
    }

    /** Remembers a whole grant, sealed by the Android Keystore. */
    suspend fun saveGithubGrant(grant: GitHubLogin.Grant) {
        ctx.ds.edit {
            if (grant.accessToken.isBlank()) {
                it.remove(githubAccess)
                it.remove(githubRefresh)
                it.remove(githubTokenExpiresAt)
            } else {
                it[githubAccess] = TokenCipher.seal(grant.accessToken.trim())
                if (grant.refreshToken.isBlank()) {
                    it.remove(githubRefresh)
                } else {
                    it[githubRefresh] = TokenCipher.seal(grant.refreshToken.trim())
                }
                if (grant.expiresInSeconds > 0) {
                    it[githubTokenExpiresAt] =
                        System.currentTimeMillis() / 1000 + grant.expiresInSeconds
                } else {
                    it.remove(githubTokenExpiresAt)
                }
            }
        }
    }

    /**
     * The phone has signed in. The GitHub token alone is the sign-in: the
     * account was proven in the browser, and every engine that belongs to
     * that account accepts the same token directly. There is no per-engine
     * session to renew in the background, and nothing about the engine
     * being down can trap a signed-in phone on the login screen.
     */
    val isSignedInFlow: StateFlow<Boolean> = ctx.ds.data.map { prefs ->
        TokenCipher.open(prefs[githubAccess].orEmpty()).isNotBlank()
    }.hot(false)

    suspend fun saveProvidersCache(daemonUrl: String, json: String) {
        ctx.ds.edit {
            it[providersCache] = json
            it[providersCacheUrl] = daemonUrl.trim().trimEnd('/')
        }
    }

    /** The cached provider JSON and the daemon URL that produced it. */
    suspend fun providersCacheSnapshot(): Pair<String, String> {
        val prefs = ctx.ds.data.first()
        return (prefs[providersCache] ?: "") to (prefs[providersCacheUrl] ?: "")
    }

    /**
     * The daemon address: one https tunnel URL. Both legs follow from it — the
     * live socket and the provider/model API the running router owns.
     */
    suspend fun saveDaemon(address: String) {
        // An empty address clears the engine instead of restoring one: the
        // app has no built-in host to fall back to.
        val clean = address.trim().trimEnd('/')
        ctx.ds.edit { it.writeDaemon(clean) }
    }

    private fun MutablePreferences.writeDaemon(base: String) {
        if (this[daemonUrl].orEmpty().trim().trimEnd('/') != base) {
            remove(providersCache)
            remove(providersCacheUrl)
        }
        this[endpoint] = base
        this[daemonUrl] = base
    }

    /**
     * Resets a stored address that is not an engine back to the selected engine.
     *
     * A phone that saved the dashboard host (an app built before the engine got
     * its own hostname) keeps dialling it forever: the host answers /healthz
     * with a page, so discovery had something to call healthy and never adopted
     * the engine it should have. Called only when the address failed to answer
     * as an engine. The reset goes to the engine the user picked, and to nothing
     * at all when the pick has no address: there is no built-in host to fall
     * back to, and inventing one would move them off the machine they chose.
     */
    suspend fun healDaemon(): Boolean {
        val prefs = ctx.ds.data.first()
        val stored = prefs[daemonUrl]?.trim()?.trimEnd('/').orEmpty()
        val wanted = EngineCatalog.selectedUrl(
            prefs[enginesJson].orEmpty(),
            prefs[activeEngineId].orEmpty(),
        )?.trimEnd('/').orEmpty()
        // Nothing to heal to: with no address of record, the stored one stays.
        if (wanted.isBlank()) return false
        if (stored == wanted) return false
        saveDaemon(wanted)
        return true
    }

    /** The engine the pick names, or the first one listed, or null. */
    suspend fun selectedEngineUrl(): String? {
        val prefs = ctx.ds.data.first()
        return EngineCatalog.selectedUrl(prefs[enginesJson].orEmpty(), prefs[activeEngineId].orEmpty())
    }

    /** Switch session only — never touches connection settings. */
    suspend fun saveSession(sess: String) {
        ctx.ds.edit { it[sessionId] = sess.trim() }
    }

    // Every terminal read and write names its engine: the ids of one machine's
    // shells are meaningless on another, and a switch must find this engine's
    // tabs exactly as they were left rather than dialling the last engine's.
    suspend fun currentTerminalSessionId(engine: String): String =
        ctx.ds.data.first()[terminalSessionIdKey(engine)] ?: ""

    suspend fun currentTerminalSessionIds(engine: String): List<String> =
        (ctx.ds.data.first()[terminalSessionIdsKey(engine)] ?: "")
            .split(",").map { it.trim() }.filter { it.isNotBlank() }

    suspend fun currentTerminalSessionPids(engine: String): Map<String, Int> =
        parseSessionPids(ctx.ds.data.first()[terminalSessionPidsKey(engine)].orEmpty())

    suspend fun saveTerminalSessionId(engine: String, id: String) {
        ctx.ds.edit { it[terminalSessionIdKey(engine)] = id.trim() }
    }

    suspend fun saveTerminalSessionIds(engine: String, ids: List<String>) {
        ctx.ds.edit { it[terminalSessionIdsKey(engine)] = ids.joinToString(",") }
    }

    /** Replaces the whole id -> pid map, as the engine's live list says. */
    suspend fun saveTerminalSessionPids(engine: String, pids: Map<String, Int>) {
        ctx.ds.edit { it[terminalSessionPidsKey(engine)] = formatSessionPids(pids) }
    }

    /** Remembers the pid the engine named for one shell. */
    suspend fun saveTerminalSessionPid(engine: String, id: String, pid: Int) {
        val clean = id.trim()
        if (clean.isEmpty() || pid <= 0) return
        ctx.ds.edit { prefs ->
            val pids = parseSessionPids(prefs[terminalSessionPidsKey(engine)].orEmpty()).toMutableMap()
            pids[clean] = pid
            prefs[terminalSessionPidsKey(engine)] = formatSessionPids(pids)
        }
    }

    /**
     * Adds one known shell id in a single DataStore edit. Two ready frames can
     * land together (a new shell and a reattach), and the old read-modify-write
     * let one of them overwrite the other's tab.
     */
    suspend fun addTerminalSessionId(engine: String, id: String) {
        val clean = id.trim()
        if (clean.isEmpty()) return
        ctx.ds.edit { prefs ->
            val ids = (prefs[terminalSessionIdsKey(engine)] ?: "").split(",").map { it.trim() }.filter { it.isNotBlank() }
            if (clean !in ids) prefs[terminalSessionIdsKey(engine)] = (ids + clean).joinToString(",")
        }
    }

    /** Drops one shell id and clears "current" only when it was that shell. */
    suspend fun removeTerminalSessionId(engine: String, id: String) {
        val clean = id.trim()
        if (clean.isEmpty()) return
        ctx.ds.edit { prefs ->
            val ids = (prefs[terminalSessionIdsKey(engine)] ?: "").split(",").map { it.trim() }.filter { it.isNotBlank() && it != clean }
            prefs[terminalSessionIdsKey(engine)] = ids.joinToString(",")
            val pids = parseSessionPids(prefs[terminalSessionPidsKey(engine)].orEmpty()).toMutableMap()
            pids.remove(clean)
            prefs[terminalSessionPidsKey(engine)] = formatSessionPids(pids)
            if ((prefs[terminalSessionIdKey(engine)] ?: "").trim() == clean) prefs.remove(terminalSessionIdKey(engine))
        }
    }

    suspend fun clearTerminalSessionId(engine: String) {
        ctx.ds.edit { it.remove(terminalSessionIdKey(engine)) }
    }

    /** Tabs the user closed that the engine has not stopped listing yet. */
    suspend fun currentTerminalClosedIds(engine: String): Set<String> =
        (ctx.ds.data.first()[terminalClosedIdsKey(engine)] ?: "")
            .split(",").map { it.trim() }.filter(String::isNotBlank).toSet()

    suspend fun addTerminalClosedId(engine: String, id: String) {
        val clean = id.trim()
        if (clean.isEmpty()) return
        ctx.ds.edit { prefs ->
            val ids = (prefs[terminalClosedIdsKey(engine)] ?: "").split(",").map { it.trim() }.filter { it.isNotBlank() }
            if (clean !in ids) prefs[terminalClosedIdsKey(engine)] = (ids + clean).joinToString(",")
        }
    }

    /** Replaces the set once the engine agrees those shells are gone. */
    suspend fun saveTerminalClosedIds(engine: String, ids: Collection<String>) {
        ctx.ds.edit { it[terminalClosedIdsKey(engine)] = ids.filter(String::isNotBlank).joinToString(",") }
    }

    /**
     * Remembers the two clocks the header can count from, for the next open to
     * have a number before the D1 query lands. A non-positive time is the daemon
     * not saying, and is not worth a write.
     */
    suspend fun saveDaemonClocks(startedAt: Long, bootAt: Long) {
        if (startedAt <= 0L && bootAt <= 0L) return
        ctx.ds.edit {
            if (startedAt > 0L) it[daemonStartedAt] = startedAt.toString()
            if (bootAt > 0L) it[daemonBootAt] = bootAt.toString()
        }
    }

    /** True once this phone has signed in to its published Engine. */
    suspend fun isConfigured(): Boolean = isSignedInFlow.first()


}

/**
 * "t-1=4242,t-2=4243" -> {t-1: 4242, t-2: 4243}. Kept as one preference so a
 * whole engine list lands in a single DataStore edit.
 */
private fun parseSessionPids(raw: String): Map<String, Int> {
    if (raw.isBlank()) return emptyMap()
    val out = LinkedHashMap<String, Int>()
    for (entry in raw.split(',')) {
        val at = entry.lastIndexOf('=')
        if (at <= 0) continue
        val id = entry.substring(0, at).trim()
        val pid = entry.substring(at + 1).trim().toIntOrNull() ?: continue
        if (id.isNotEmpty() && pid > 0) out[id] = pid
    }
    return out
}

private fun formatSessionPids(pids: Map<String, Int>): String =
    pids.entries
        .filter { it.key.isNotBlank() && it.value > 0 }
        .joinToString(",") { "${it.key}=${it.value}" }

data class ConnConfig(
    val endpoint: String,
    val daemonUrl: String,
    val token: String,
    val accountId: String = "",
    val databaseId: String = "",
    val sessionId: String,
)

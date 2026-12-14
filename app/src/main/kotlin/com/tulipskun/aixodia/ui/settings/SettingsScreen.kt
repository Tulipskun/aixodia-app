@file:OptIn(
    androidx.compose.material3.ExperimentalMaterial3Api::class,
    androidx.compose.foundation.layout.ExperimentalLayoutApi::class,
)

package com.tulipskun.aixodia.ui.settings

import android.content.Intent
import android.util.Log
import android.net.Uri
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowBack
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material.icons.filled.VisibilityOff
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.Switch
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.LaunchedEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import com.tulipskun.aixodia.BuildConfig
import com.tulipskun.aixodia.ui.theme.Space
import com.tulipskun.aixodia.CrashLog
import com.tulipskun.aixodia.EngineEntry
import com.tulipskun.aixodia.HapticStrength
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.vibrateHaptic
import com.tulipskun.aixodia.R
import com.tulipskun.aixodia.ui.display.TokenField
import com.tulipskun.aixodia.data.model.AgentRoute
import com.tulipskun.aixodia.data.model.AgentSettings
import com.tulipskun.aixodia.data.model.GenerationSettings
import com.tulipskun.aixodia.data.model.ModelView
import com.tulipskun.aixodia.data.model.SettingsView
import com.tulipskun.aixodia.data.model.ProviderStatus
import com.tulipskun.aixodia.data.model.ProviderView
import com.tulipskun.aixodia.data.remote.ChatTransport
import com.tulipskun.aixodia.data.runCatchingCancellable
import com.tulipskun.aixodia.data.remote.ConnState
import com.tulipskun.aixodia.data.remote.DaemonDiscovery
import com.tulipskun.aixodia.data.remote.DiscoveryPhase
import com.tulipskun.aixodia.data.remote.DiscoveryState
import com.tulipskun.aixodia.data.remote.EngineDirectory
import com.tulipskun.aixodia.data.remote.HistoryApi
import com.tulipskun.aixodia.data.remote.NodeInfo
import com.tulipskun.aixodia.update.UpdateManager
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** The Settings screen is split: the main page, and a page only for providers and keys. */
private enum class SettingsPage { Main, Connection, Agent, About }

/**
 * Connection settings: GitHub account state and the Engine endpoint. The app
 * authenticates with an Engine-issued short-lived session token; it never needs
 * a Cloudflare API token or direct Cloudflare API access.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsScreen(
    settings: SettingsStore,
    history: HistoryApi,
    socket: ChatTransport,
    onBack: () -> Unit,
    discovery: DaemonDiscovery? = null,
    engines: EngineDirectory? = null,
) {
    val scope = rememberCoroutineScope()
    val curEndpoint by settings.endpointFlow.collectAsStateWithLifecycle(initialValue = "")
    val curDaemon by settings.daemonUrlFlow.collectAsStateWithLifecycle(initialValue = "")
    val curSession by settings.sessionFlow.collectAsStateWithLifecycle(initialValue = "default")
    val conn by socket.state.collectAsStateWithLifecycle(initialValue = ConnState.OFFLINE)
    val tokenFields by settings.tokenFieldsFlow(curEndpoint).collectAsStateWithLifecycle(initialValue = emptyList<TokenField>())

    var address by rememberSaveable(curEndpoint) { mutableStateOf(curEndpoint) }
    var providersMsg by remember { mutableStateOf("") }
    var connectionMsg by remember { mutableStateOf("") }
    // Set where the outcome is known, never inferred from the wording later.
    var connectionMsgIsError by remember { mutableStateOf(false) }
    var agentMsg by remember { mutableStateOf("") }
    var agentMsgIsError by remember { mutableStateOf(false) }
    var tokenMsg by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var loading by remember { mutableStateOf(true) }
    var providers by remember { mutableStateOf<List<ProviderStatus>>(emptyList()) }
    var providerQuery by rememberSaveable { mutableStateOf("") }
    var providerFilter by rememberSaveable { mutableStateOf(ProviderFilter.ALL) }
    var providerLimit by rememberSaveable { mutableStateOf(PROVIDER_PAGE) }
    var page by rememberSaveable { mutableStateOf(SettingsPage.Main) }
    // Each row of the main list opens its own page; back returns to the list first.
    BackHandler(enabled = page != SettingsPage.Main) { page = SettingsPage.Main }
    var probedIds by remember { mutableStateOf<Set<String>>(emptySet()) }
    var catalogue by remember { mutableStateOf<List<ProviderView>>(emptyList()) }
    // Per provider, why its catalogue could not be read: the model list says it
    // rather than reading as "this provider has no models".
    var catalogueErrors by remember { mutableStateOf<Map<String, String>>(emptyMap()) }
    var mainRoute by remember { mutableStateOf(AgentRoute()) }
    var mainGeneration by remember { mutableStateOf(GenerationSettings()) }
    // Names the reader cleared, sent once with the save so the daemon removes
    // exactly those and leaves the rest of the stored values where they are.
    var clearedMain by remember { mutableStateOf<List<String>>(emptyList()) }
    var showAgentDialog by remember { mutableStateOf(false) }
    // The engine picker reads the gateway's catalog and shows it as a sheet.
    // `snapshot` is state so a refresh or a switch can update the rows in place.
    var showEngineSheet by remember { mutableStateOf(false) }
    var engineSnapshot by remember {
        mutableStateOf(EngineDirectory.Snapshot(emptyList(), "", 0L))
    }
    var engineMsg by remember { mutableStateOf("") }

    // Load the stored catalog once so the picker is never empty on first open.
    LaunchedEffect(engines) {
        if (engines != null) engineSnapshot = engines.snapshot()
    }

    // load reports whether the daemon answered. A failed read keeps the list it
    // already had and says so in a sentence a person can act on: a screen that
    // empties itself and then says "ทุก provider ใช้งานได้" is worse than no
    // answer at all, and an exception's own wording is not an answer either.
    //
    // The read runs through [runCatchingCancellable] because leaving the screen
    // cancels the effect, and a cancellation is not a failed load: swallowing it
    // printed "The coroutine scope left the composition" on the settings page as
    // if the engine had refused something.
    val load: suspend (probe: Boolean) -> Boolean = { probe ->
        loading = true
        val loaded = runCatchingCancellable {
            if (probe) history.refreshProviders() else history.providers()
        }
        val rows = loaded.getOrNull()
        if (rows != null) {
            providers = rows
            // A daemon that answers the probe knows the verdict, and says so. One
            // that does not report it is still believed about the providers it
            // just tested.
            if (probe) {
                probedIds = rows.filter { it.probed || it.lastError.isNotBlank() }.map { it.id }.toSet()
            }
        } else {
            Log.w("Settings", "providers: ${loaded.exceptionOrNull()}")
            providersMsg = "Couldn't load providers. Check the connection and try again."
        }
        runCatchingCancellable { history.models() }.getOrNull()?.let {
            catalogue = it.providers
            catalogueErrors = it.errors
        }
        runCatchingCancellable { history.agentSettings() }.getOrNull()?.let {
            mainRoute = AgentRoute(it.main.provider, it.main.model)
            mainGeneration = it.main.generation
        }
        loading = false
        rows != null
    }

    // The provider list, the model catalogue and the saved agent routes are
    // loaded on entry, so the model picker is never empty just because nobody
    // pressed a refresh button first.
    LaunchedEffect(Unit) { load(false) }

    val modelsByProvider = remember(catalogue) { catalogue.associate { it.id to it.models } }
    val routable = remember(providers) {
        providers.sortedBy { when {
            it.probed && it.reachable -> 0
            !it.probed -> 1
            else -> 2
        } }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Text(
                        when (page) {
                            SettingsPage.Main -> "Settings"
                            SettingsPage.Connection -> "Connection"
                            SettingsPage.Agent -> "Agent defaults"
                            SettingsPage.About -> "About"
                        },
                    )
                },
                navigationIcon = {
                    IconButton(onClick = { if (page == SettingsPage.Main) onBack() else page = SettingsPage.Main }) {
                        Icon(Icons.Default.ArrowBack, contentDescription = "Back")
                    }
                },
            )
        },
    ) { pad ->
        // The IME is not part of contentWindowInsets, and the activity is
        // edge-to-edge, so adjustResize no longer shrinks this window: without
        // this the token and provider fields sat under the keyboard with no way
        // to scroll them clear.
        Box(Modifier.fillMaxSize().imePadding()) {
            Column(
                Modifier
                    .align(Alignment.TopCenter)
                    .fillMaxWidth()
                    .widthIn(max = 760.dp)
                    .padding(pad)
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = Space.s3, vertical = Space.s4),
                verticalArrangement = Arrangement.spacedBy(20.dp),
            ) {
            if (providersMsg.isNotBlank()) StatusBanner(providersMsg, true)

            if (page == SettingsPage.Main) {
                SettingsNavRow("Connection", "") { page = SettingsPage.Connection }
                SettingsNavRow("Agent defaults", "") { page = SettingsPage.Agent }
                SettingsNavRow("About", "") { page = SettingsPage.About }
                val hapticStrength by settings.hapticStrengthFlow.collectAsStateWithLifecycle(
                    initialValue = HapticStrength.LIGHT,
                )
                val hapticsCtx = LocalContext.current
                SectionCard(
                    "Haptics",
                    "Vibration when a terminal key is pressed or a press on the screen is held.",
                ) {
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        for (strength in HapticStrength.entries) {
                            FilterChip(
                                selected = hapticStrength == strength,
                                onClick = {
                                    scope.launch {
                                        settings.saveHapticStrength(strength)
                                        // Felt immediately, so the choice is
                                        // the kick it just bought.
                                        hapticsCtx.vibrateHaptic(strength)
                                    }
                                },
                                label = {
                                    Text(
                                        when (strength) {
                                            HapticStrength.OFF -> "Off"
                                            HapticStrength.LIGHT -> "Light"
                                            HapticStrength.MEDIUM -> "Medium"
                                            HapticStrength.STRONG -> "Strong"
                                        },
                                    )
                                },
                            )
                        }
                    }
                }
                val debugMode by settings.debugModeFlow.collectAsStateWithLifecycle(initialValue = true)
                SectionCard(
                    "Debug",
                    "Floating panel on every screen with the last announcement fetch, transport and health round-trips.",
                ) {
                    Row(
                        Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("Floating debug menu", style = MaterialTheme.typography.bodyMedium)
                        Switch(
                            checked = debugMode,
                            onCheckedChange = { on -> scope.launch { settings.saveDebugMode(on) } },
                        )
                    }
                }
                SectionCard("App update", "") {
                    UpdateRow(settings)
                }
            }

            if (page == SettingsPage.Connection) {
                val isSignedIn by settings.isSignedInFlow.collectAsStateWithLifecycle(initialValue = false)
                if (connectionMsg.isNotBlank()) StatusBanner(connectionMsg, connectionMsgIsError)
                SectionCard("Account", "") {
                    if (isSignedIn) {
                        Text("Signed in with GitHub", style = MaterialTheme.typography.bodyMedium)
                        OutlinedButton(
                            onClick = {
                                scope.launch {
                                    settings.signOut()
                                    onBack()
                                }
                            },
                            enabled = !busy,
                        ) { Text("Sign out") }
                    } else {
                        Text("Sign in from the app's sign-in screen.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
                SectionCard("Engine connection", "") {
                    LabelledField(
                        value = address,
                        onValueChange = { address = it },
                        label = "Engine address",
                        placeholder = "https://your-engine.example",
                        hint = "The app connects directly to the AIxodia Engine. No Cloudflare token or Worker is used.",
                        singleLine = false,
                        minLines = 2,
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(
                            onClick = {
                                busy = true; connectionMsg = ""
                                scope.launch {
                                    settings.saveDaemon(address)
                                    val result = runCatching { history.ping() }
                                    connectionMsg = result.fold({ "Connected — ${it} sessions" }, { "Connection failed: ${it.message}" })
                                    connectionMsgIsError = result.isFailure
                                    busy = false
                                }
                            },
                            enabled = !busy && address.isNotBlank(),
                        ) { Text("Save and test") }
                    }
                    // The engine picker: the same registry the console uses,
                    // shown as a row that opens a bottom sheet of candidates.
                    if (engines != null) {
                        EnginePickerRow(
                            snapshot = engineSnapshot,
                            daemonUrl = curDaemon,
                            onClick = {
                                engineMsg = ""
                                scope.launch { engineSnapshot = engines.refresh() }
                                showEngineSheet = true
                            },
                        )
                        if (engineMsg.isNotBlank()) {
                            Text(engineMsg, style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.error)
                        }
                    }
                    NodeCard(
                        history = history,
                        discovery = discovery,
                        onUse = { engine ->
                            scope.launch {
                                settings.saveDaemon(engine)
                                address = engine
                                connectionMsg = "Using Engine URL"
                                connectionMsgIsError = false
                            }
                        },
                    )
                }
                val direct by settings.p2pDirectFlow.collectAsStateWithLifecycle(initialValue = false)
                SectionCard(
                    "Direct connections",
                    "Off unless turned on. When off, every channel rides the engine's WebSocket, " +
                        "which always works. When on, the app also tries to punch a path straight to " +
                        "the engine and uses it when it proves; the attempt costs a dial before the " +
                        "WebSocket is used. One engine can differ from this: More on its card.",
                ) {
                    Row(
                        Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("Allow direct connections", style = MaterialTheme.typography.bodyMedium)
                        Switch(
                            checked = direct,
                            onCheckedChange = { on -> scope.launch { settings.saveP2pDirect(on) } },
                        )
                    }
                }
            }

            if (page == SettingsPage.Agent) {
            if (agentMsg.isNotBlank()) StatusBanner(agentMsg, agentMsgIsError)
            SectionCard("Agent default models (global)", "") {
                Button(onClick = { showAgentDialog = true }, modifier = Modifier.fillMaxWidth()) {
                    Text("Open agent model settings")
                }
                Text(
                    "main: ${mainRoute.provider}/${mainRoute.model}",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                HorizontalDivider()
                Text("Main agent response style", style = MaterialTheme.typography.titleMedium)
                // The capabilities are the ones the daemon reported for the model
                // actually selected, so a knob this model would refuse is never
                // offered rather than being offered and then dropped.
                key(mainRoute.provider, mainRoute.model, mainGeneration, clearedMain) {
                    GenerationSettingsCard(
                        model = selectedModel(mainRoute, modelsByProvider),
                        settings = mainGeneration,
                        onChange = { mainGeneration = it },
                        onClear = { knob ->
                            clearedMain = (clearedMain + knob).distinct()
                            mainGeneration = withoutKnob(mainGeneration, knob)
                        },
                    )
                }
                Button(
                    onClick = {
                        busy = true
                        scope.launch {
                            val result = history.saveAgentSettings(
                                SettingsView(
                                    main = AgentSettings(mainRoute.provider, mainRoute.model, mainGeneration),
                                ),
                                clearMain = clearedMain,
                            )
                            agentMsg = result
                            agentMsgIsError = result != "Agent settings saved"
                            clearedMain = emptyList()
                            load(false)
                            busy = false
                        }
                    },
                    enabled = !busy && mainRoute.provider.isNotBlank() && mainRoute.model.isNotBlank(),
                    modifier = Modifier.fillMaxWidth(),
                ) { Text("Save agent models") }
            }

            SectionCard(
                stringResource(R.string.token_fields_label),
                stringResource(R.string.token_fields_subtitle),
            ) {
                var fieldSpec by remember(curEndpoint, tokenFields) {
                    mutableStateOf(
                        if (tokenFields.isEmpty()) "" else TokenField.render(tokenFields),
                    )
                }
                LabelledField(
                    value = fieldSpec,
                    onValueChange = { fieldSpec = it },
                    label = stringResource(R.string.token_fields_label),
                    hint = stringResource(R.string.token_fields_help),
                    singleLine = false,
                    minLines = 2,
                )
                Row(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Button(
                        onClick = {
                            val parsed = TokenField.parse(fieldSpec)
                            if (parsed.isEmpty()) {
                                tokenMsg = "Unknown field name — allowed: " +
                                    TokenField.entries.joinToString(", ") { it.name }
                                return@Button
                            }
                            scope.launch { settings.setTokenFields(TokenField.render(parsed)) }
                        },
                    ) { Text("Save") }
                    // A provider that reports no reasoning count should not show
                    // a reasoning field, so each one gets its own list.
                    TextButton(
                        onClick = {
                            scope.launch {
                                settings.setTokenFieldsForProvider(
                                    curEndpoint,
                                    TokenField.render(TokenField.parse(fieldSpec)),
                                )
                            }
                        },
                        enabled = curEndpoint.isNotBlank(),
                    ) { Text("Use with this provider only") }
                }
                if (tokenMsg.isNotBlank()) StatusBanner(tokenMsg, true)
                if (curEndpoint.isNotBlank()) {
                    Text(
                        "provider: $curEndpoint",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }

            }

            if (page == SettingsPage.About) {
            SectionCard("App", when (conn) {
                ConnState.ONLINE -> "Online ($curDaemon)"
                ConnState.CONNECTING -> "Connecting…"
                ConnState.OFFLINE -> "Offline"
                ConnState.AUTH_FAILED -> "Not authorised"
                ConnState.OCCUPIED -> "In use by another device"
            }) {
                Text(
                    "session: $curSession · App v${BuildConfig.VERSION_NAME}",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                val ctx = LocalContext.current
                val crash = remember { CrashLog.latest(ctx) }
                if (crash != null) {
                    TextButton(
                        onClick = {
                            val send = android.content.Intent(android.content.Intent.ACTION_SEND).apply {
                                type = "text/plain"
                                putExtra(android.content.Intent.EXTRA_SUBJECT, "AIxodia crash log")
                                putExtra(android.content.Intent.EXTRA_TEXT, crash)
                            }
                            ctx.startActivity(
                                android.content.Intent.createChooser(send, "Share crash log"),
                            )
                        },
                    ) { Text("Share last crash log") }
                    // Temporary: the diagnostic trace shares this file, so show
                    // it here where it can be read and copied directly.
                    Text(
                        crash,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(max = 220.dp)
                            .verticalScroll(rememberScrollState()),
                    )
                }
            }
            }
        }
        }
    }

    if (showAgentDialog) {
        AgentSettingsDialog(
            providers = routable,
            modelsByProvider = modelsByProvider,
            errors = catalogueErrors,
            mainRoute = mainRoute,
            mainGen = mainGeneration,
            onDismiss = { showAgentDialog = false },
            onSave = { m, mg ->
                mainRoute = m
                mainGeneration = mg
                showAgentDialog = false
            },
        )
    }

    if (showEngineSheet && engines != null) {
        EnginePickerSheet(
            engines = engines,
            snapshot = engineSnapshot,
            onDismiss = { showEngineSheet = false },
            onPicked = { entry, probe ->
                showEngineSheet = false
                scope.launch {
                    // Both the id and the address are written in one DataStore
                    // edit by selectEngine, so no reader sees them disagree.
                    val chosen = engines.select(entry.id) ?: entry
                    // select() writes id+url; the probe already checked health,
                    // and the returned version is shown for feedback only.
                    address = chosen.url
                    connectionMsg = "Using ${chosen.name}${probe.version.takeIf { it.isNotBlank() }?.let { " ($it)" } ?: ""}"
                    connectionMsgIsError = false
                    engineMsg = ""
                    engineSnapshot = engines.snapshot()
                    // The sockets read daemonUrl from settings, so reconnect
                    // them onto the new engine immediately.
                    socket.reconnect()
                    runCatching { history.refreshProviders() }
                }
            },
            onError = { err -> engineMsg = err },
            refresh = { engines.refresh().also { engineSnapshot = it } },
        )
    }
}


/** The pill text a provider row or picker row shows for a status. */
private fun ProviderStatus.statusLine(tested: Boolean = false): String = when {
    !probed && !tested -> "Untested"
    reachable -> "OK"
    else -> "Broken"
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ProviderSheet(
    title: String,
    providers: List<ProviderStatus>,
    probedIds: Set<String>,
    current: String,
    onPick: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    var query by rememberSaveable { mutableStateOf("") }
    val list = remember(providers, probedIds, query) {
        filterProviders(providers, probedIds, query, ProviderFilter.ALL)
    }
    ModalBottomSheet(onDismissRequest = onDismiss, dragHandle = { BottomSheetDefaults.DragHandle() }) {
        Column(
            Modifier.fillMaxWidth().padding(horizontal = Space.s4).padding(bottom = 28.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Text(title, style = MaterialTheme.typography.titleMedium)
            if (providers.size > PROVIDER_PAGE) {
                LabelledField(
                    value = query,
                    onValueChange = { query = it },
                    label = "Search providers",
                    leading = { Icon(Icons.Default.Search, contentDescription = null) },
                )
                Text(
                    "${list.size} of ${providers.size} providers",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            LazyColumn(Modifier.heightIn(max = 420.dp)) { items(list) { p ->
                val selected = p.id == current
                Row(
                    Modifier
                        .fillMaxWidth()
                        .clip(MaterialTheme.shapes.medium)
                        .background(
                            if (selected) MaterialTheme.colorScheme.secondaryContainer else Color.Transparent,
                        )
                        .clickable { onPick(p.id) }
                        .padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(Modifier.weight(1f)) {
                        Text(
                            p.id,
                            style = MaterialTheme.typography.bodyLarge,
                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                        )
                        Text(
                            p.statusLine(p.id in probedIds) + " · key ${p.keyCount} · model ${p.modelCount}" +
                                if (p.workingModel.isNotBlank()) " · answers: ${p.workingModel}" else "",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    if (selected) Icon(Icons.Default.Check, contentDescription = null)
                }
            } }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ModelSheet(
    title: String,
    provider: String,
    models: List<ModelView>,
    current: String,
    onPick: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    var query by rememberSaveable { mutableStateOf("") }
    val filtered = remember(models, query) {
        if (query.isBlank()) models else models.filter { it.id.contains(query, true) || it.name.contains(query, true) }
    }
    ModalBottomSheet(onDismissRequest = onDismiss, dragHandle = { BottomSheetDefaults.DragHandle() }) {
        Column(
            Modifier.fillMaxWidth().padding(horizontal = Space.s4).padding(bottom = 28.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(title, style = MaterialTheme.typography.titleMedium)
            LabelledField(
                value = query,
                onValueChange = { query = it },
                label = "Search models",
                leading = { Icon(Icons.Default.Search, contentDescription = null) },
            )
            when {
                provider.isBlank() -> Text(
                    "Select a provider first",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                models.isEmpty() -> Text(
                    "This provider has no models found by the daemon — press \"Test all\" to search again",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                filtered.isEmpty() -> Text(
                    "No models match \"$query\"",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            LazyColumn(Modifier.heightIn(max = 360.dp)) {
                items(filtered) { m ->
                    val selected = m.id == current
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .clip(MaterialTheme.shapes.small)
                            .clickable { onPick(m.id) }
                            .padding(horizontal = 12.dp, vertical = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(Modifier.weight(1f)) {
                            Text(
                                m.id,
                                style = MaterialTheme.typography.bodyMedium,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                            )
                            val tags = buildList {
                                if (m.supportsStreaming) add("stream")
                                if (m.supportsTools) add("tools")
                            }
                            if (tags.isNotEmpty()) {
                                Text(
                                    tags.joinToString(" · "),
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                        if (selected) Icon(Icons.Default.Check, contentDescription = null)
                    }
                }
            }
        }
    }
}

/**
 * The model a route points at, or null when the catalogue has not been read yet.
 * Its capabilities are what decides which knobs are worth showing.
 */
/**
 * What the reader sees after clearing a knob: the field goes back to saying it is
 * unset. The daemon is told to forget the stored value by name, because "send
 * nothing" would be read as "leave it alone".
 */
internal fun withoutKnob(settings: GenerationSettings, knob: String): GenerationSettings =
    when (knob) {
        "thinking_level" -> settings.copy(thinkingLevel = "")
        "temperature" -> settings.copy(temperature = null)
        "top_p" -> settings.copy(topP = null)
        "top_k" -> settings.copy(topK = null)
        "stop_sequences" -> settings.copy(stopSequences = null)
        "presence_penalty" -> settings.copy(presencePenalty = null)
        "frequency_penalty" -> settings.copy(frequencyPenalty = null)
        "seed" -> settings.copy(seed = null)
        "max_output_tokens" -> settings.copy(maxOutputTokens = 0)
        else -> settings
    }

private fun selectedModel(
    route: AgentRoute,
    modelsByProvider: Map<String, List<ModelView>>,
): ModelView? {
    if (route.provider.isBlank() || route.model.isBlank()) return null
    return modelsByProvider[route.provider]?.firstOrNull { it.id == route.model }
}


/**
 * The row that opens the engine picker. It names the engine in use from the
 * registry (not from the raw URL) so a phone that saves a gateway URL with the
 * device name as a path segment still shows a readable name.
 */
@Composable
private fun EnginePickerRow(
    snapshot: EngineDirectory.Snapshot,
    daemonUrl: String,
    onClick: () -> Unit,
) {
    val active = snapshot.active
    val label = active?.name?.ifBlank { active.id } ?: daemonUrl.ifBlank { "not selected" }
    val detail = active?.id?.takeIf { it.isNotBlank() } ?: run {
        val seg = daemonUrl.trimEnd('/').substringAfterLast('/', "")
        seg.ifBlank { daemonUrl }
    }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text("Active engine", style = MaterialTheme.typography.labelMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant)
        OutlinedButton(onClick = onClick, modifier = Modifier.fillMaxWidth()) {
            Column(Modifier.weight(1f)) {
                Text(label, style = MaterialTheme.typography.bodyMedium)
                Text(detail, style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            Text("${snapshot.engines.size} available", style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}

/**
 * The engine list from the gateway. Tapping a row probes that engine's /healthz
 * before anything is written: a dead engine must not become the new address.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun EnginePickerSheet(
    engines: EngineDirectory,
    snapshot: EngineDirectory.Snapshot,
    onDismiss: () -> Unit,
    onPicked: (EngineEntry, EngineDirectory.Probe) -> Unit,
    onError: (String) -> Unit,
    refresh: suspend () -> EngineDirectory.Snapshot,
) {
    val scope = rememberCoroutineScope()
    var checking by remember { mutableStateOf("") }
    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 8.dp)) {
            Row(
                Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text("Choose engine", style = MaterialTheme.typography.titleMedium)
                IconButton(onClick = { scope.launch { refresh() } }) {
                    Icon(Icons.Default.Refresh, contentDescription = "Refresh engine list")
                }
            }
            Spacer(Modifier.height(8.dp))
            if (snapshot.engines.isEmpty()) {
                Text("No engines in the registry. Start an engine, then refresh.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            LazyColumn(Modifier.fillMaxWidth().heightIn(max = 420.dp)) {
                items(snapshot.engines, key = { it.id }) { engine ->
                    val selected = engine.id == snapshot.activeId
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .clip(MaterialTheme.shapes.medium)
                            .clickable(enabled = checking.isEmpty()) {
                                checking = engine.id
                                scope.launch {
                                    val probe = engines.probe(engine.url)
                                    checking = ""
                                    if (probe.ok) onPicked(engine, probe) else onError(
                                        "Cannot reach ${engine.name}: ${probe.error.ifBlank { "not an engine" }}"
                                    )
                                }
                            }
                            .padding(12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            if (engine.online) "●" else "○",
                            color = if (engine.online) MaterialTheme.colorScheme.primary
                                    else MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Spacer(Modifier.width(10.dp))
                        Column(Modifier.weight(1f)) {
                            Text(engine.name, style = MaterialTheme.typography.bodyMedium)
                            Text(
                                listOfNotNull(
                                    engine.subtitle.ifBlank { null },
                                    engine.tag.ifBlank { null },
                                    engine.url,
                                ).joinToString(" · "),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            if (checking == engine.id) {
                                Text("Checking…", style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.primary)
                            }
                        }
                        if (selected) Icon(Icons.Default.Check, contentDescription = "Selected")
                    }
                    HorizontalDivider()
                }
            }
            Spacer(Modifier.height(12.dp))
        }
    }
}

@Composable
private fun NodeCard(
    history: HistoryApi,
    discovery: DaemonDiscovery?,
    onUse: (String) -> Unit,
) {
    val scope = rememberCoroutineScope()
    var node by remember { mutableStateOf<NodeInfo?>(null) }
    var checking by remember { mutableStateOf(false) }
    var err by remember { mutableStateOf("") }

    // The background health check and this button query the Engine directly.
    // Both sides of the elvis are StateFlow so the delegate retains a concrete type.
    val fallback = remember { MutableStateFlow(DiscoveryState()) }
    val auto by (discovery?.state ?: fallback).collectAsStateWithLifecycle()

    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        HorizontalDivider()
        Text(
            "AIxodia Engine — direct connection",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        if (discovery != null) {
            val (label, colour) = when (auto.phase) {
                DiscoveryPhase.NO_TOKEN ->
                    "○ Sign in with GitHub to connect" to
                        MaterialTheme.colorScheme.onSurfaceVariant
                DiscoveryPhase.ANNOUNCED ->
                    // The row is a fact about the engine; this line is a fact
                    // about this phone. Saying "found" here is what made a dead
                    // chat look like a working one.
                    "● Engine is online at ${auto.tunnelUrl}${if (auto.version.isNotBlank()) " (${auto.version})" else ""} — this phone cannot connect" to
                        MaterialTheme.colorScheme.error
                DiscoveryPhase.CONNECTED ->
                    "● Endpoint found at ${auto.tunnelUrl}${if (auto.version.isNotBlank()) " (${auto.version})" else ""}" to
                        MaterialTheme.colorScheme.primary
                DiscoveryPhase.IDLE ->
                    "○ Engine is not reachable yet — retrying" to
                        MaterialTheme.colorScheme.onSurfaceVariant
                DiscoveryPhase.UNREACHABLE ->
                    "○ Cannot reach Engine${if (auto.error.isNotBlank()) ": ${auto.error}" else ""}" to
                        MaterialTheme.colorScheme.error
            }
            Text(
                label,
                style = MaterialTheme.typography.bodySmall,
                color = colour,
            )
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedButton(
                onClick = {
                    checking = true; err = ""
                    scope.launch {
                        runCatching { history.node() }
                            .onSuccess { found ->
                                node = found
                                if (found == null) err = "Engine is not reachable — start the engine first"
                            }
                            .onFailure { err = it.message ?: "error" }
                        checking = false
                    }
                },
                enabled = !checking,
            ) { Text(if (discovery != null) "Check now" else "Discover") }
            val usable = node?.takeIf { it.online }?.tunnelUrl
            if (usable != null) {
                Button(onClick = { onUse(usable) }) { Text("Use this URL") }
            }
        }
        val n = node
        if (n != null && discovery == null) {
            Text(
                if (n.online) "● endpoint configured (${n.tunnelUrl}, ${n.version})"
                else "○ no endpoint configured — start aixodia on the engine host",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        if (err.isNotEmpty()) Text(err, style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.error)
    }
}


@Composable
private fun UpdateRow(settings: SettingsStore) {
    val ctx = androidx.compose.ui.platform.LocalContext.current
    val scope = rememberCoroutineScope()
    // Updating replaces the installed APK, so it is gated behind the same
    // GitHub sign-in the rest of the app uses. A signed-out build cannot
    // fetch or install a newer one.
    val isSignedIn by settings.isSignedInFlow.collectAsStateWithLifecycle(initialValue = false)
    val canUpdate = UpdateManager.canUpdate(isSignedIn)
    var msg by rememberSaveable { mutableStateOf("App v" + BuildConfig.VERSION_NAME) }
    var busy by remember { mutableStateOf(false) }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text("App • $msg", style = MaterialTheme.typography.labelMedium)
        FilledTonalButton(
            onClick = {
                if (!canUpdate) return@FilledTonalButton
                busy = true; msg = "Checking…"
                scope.launch {
                    try {
                        val (words, update) = UpdateManager.announce(UpdateManager.check())
                        msg = words
                        if (update == null) return@launch
                        val apk = UpdateManager.download(ctx, update) { p -> msg = "Loading $p% (${update.label})" }
                        msg = "Ready to install ${update.label}"
                        UpdateManager.install(ctx, apk)
                    } catch (e: Exception) {
                        msg = "Update failed: ${e.message}"
                    } finally { busy = false }
                }
            },
            enabled = !busy && canUpdate,
        ) { Text("Check for updates") }
        if (!canUpdate) {
            Text(
                stringResource(R.string.update_needs_sign_in),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun SettingsNavRow(title: String, subtitle: String, onClick: () -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .clip(MaterialTheme.shapes.medium)
            .clickable(onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Text(title, style = MaterialTheme.typography.titleMedium)
            if (subtitle.isNotBlank()) Text(subtitle, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Text("›", style = MaterialTheme.typography.titleLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

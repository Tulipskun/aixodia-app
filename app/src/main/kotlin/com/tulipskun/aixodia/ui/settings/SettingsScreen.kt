@file:OptIn(
    androidx.compose.material3.ExperimentalMaterial3Api::class,
    androidx.compose.foundation.layout.ExperimentalLayoutApi::class,
)

package com.tulipskun.aixodia.ui.settings

import android.content.Intent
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
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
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
import com.tulipskun.aixodia.CrashLog
import com.tulipskun.aixodia.EngineEntry
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.R
import com.tulipskun.aixodia.data.remote.EngineDirectory
import com.tulipskun.aixodia.data.remote.HistoryApi
import com.tulipskun.aixodia.data.remote.NodeInfo
import com.tulipskun.aixodia.update.UpdateManager
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** The Settings screen is split into pages opened from the main list. */
private enum class SettingsPage { Main, Connection, About }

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
    onBack: () -> Unit,
    engines: EngineDirectory? = null,
) {
    val scope = rememberCoroutineScope()
    val curEndpoint by settings.endpointFlow.collectAsStateWithLifecycle(initialValue = "")
    val curDaemon by settings.daemonUrlFlow.collectAsStateWithLifecycle(initialValue = "")

    var address by rememberSaveable(curEndpoint) { mutableStateOf(curEndpoint) }
    var msg by remember { mutableStateOf("") }
    // Set where the outcome is known, never inferred from the wording later.
    var msgIsError by remember { mutableStateOf(false) }
    var busy by remember { mutableStateOf(false) }
    var page by rememberSaveable { mutableStateOf(SettingsPage.Main) }
    // Each row of the main list opens its own page; back returns to the list first.
    BackHandler(enabled = page != SettingsPage.Main) { page = SettingsPage.Main }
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

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Text(
                        when (page) {
                            SettingsPage.Main -> "Settings"
                            SettingsPage.Connection -> "Connection"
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
        // this the fields sat under the keyboard with no way to scroll them clear.
        Box(Modifier.fillMaxSize().imePadding()) {
            Column(
                Modifier
                    .align(Alignment.TopCenter)
                    .fillMaxWidth()
                    .widthIn(max = 760.dp)
                    .padding(pad)
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp, vertical = 20.dp),
                verticalArrangement = Arrangement.spacedBy(20.dp),
            ) {
            if (msg.isNotBlank()) StatusBanner(msg, msgIsError)

            if (page == SettingsPage.Main) {
                SettingsNavRow("Connection", "") { page = SettingsPage.Connection }
                SettingsNavRow("About", "") { page = SettingsPage.About }
            }

            if (page == SettingsPage.Connection) {
                val isSignedIn by settings.isSignedInFlow.collectAsStateWithLifecycle(initialValue = false)
                SectionCard("Account", "") {
                    if (isSignedIn) {
                        Text("Signed in through Cloudflare Access", style = MaterialTheme.typography.bodyMedium)
                        OutlinedButton(
                            onClick = {
                                scope.launch {
                                    // Cloudflare owns the session; dropping the local
                                    // cookie is what ends this device's access.
                                    settings.saveAccessCookie("")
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
                        placeholder = "https://engine.aixodia.dpdns.org",
                        hint = "The app connects directly to the AIxodia Engine. No Cloudflare token or Worker is used.",
                        singleLine = false,
                        minLines = 2,
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(
                            onClick = {
                                busy = true; msg = ""
                                scope.launch {
                                    settings.saveDaemon(address)
                                    val result = runCatching { history.ping() }
                                    msg = result.fold({ "Connected" }, { "Connection failed: ${it.message}" })
                                    msgIsError = result.isFailure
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
                        onUse = { engine ->
                            scope.launch {
                                settings.saveDaemon(engine)
                                address = engine
                                msg = "Using Engine URL"
                                msgIsError = false
                            }
                        },
                    )
                }
            }

            if (page == SettingsPage.About) {
            SectionCard("App", "") {
                Text(
                    "App v${BuildConfig.VERSION_NAME}",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                UpdateRow(settings)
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
                }
            }
            }
        }
        }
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
                    msg = "Using ${chosen.name}${probe.version.takeIf { it.isNotBlank() }?.let { " ($it)" } ?: ""}"
                    msgIsError = false
                    engineMsg = ""
                    engineSnapshot = engines.snapshot()
                    // Sockets read daemonUrl from settings on their next dial.
                }
            },
            onError = { err -> engineMsg = err },
            refresh = { engines.refresh().also { engineSnapshot = it } },
        )
    }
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
            Text(
                if (snapshot.fetchedAt > 0) "Updated ${snapshot.fetchedAt}"
                else "No registry answer yet — showing the last saved list",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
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
    onUse: (String) -> Unit,
) {
    val scope = rememberCoroutineScope()
    var node by remember { mutableStateOf<NodeInfo?>(null) }
    var checking by remember { mutableStateOf(false) }
    var err by remember { mutableStateOf("") }

    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        HorizontalDivider()
        Text(
            "AIxodia Engine — direct connection",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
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
            ) { Text("Discover") }
            val usable = node?.takeIf { it.online }?.tunnelUrl
            if (usable != null) {
                Button(onClick = { onUse(usable) }) { Text("Use this URL") }
            }
        }
        val n = node
        if (n != null) {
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

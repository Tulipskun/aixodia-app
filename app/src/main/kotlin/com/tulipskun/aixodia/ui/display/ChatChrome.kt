package com.tulipskun.aixodia.ui.display

import androidx.annotation.StringRes
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.ui.res.painterResource
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.ArrowUpward
import androidx.compose.material.icons.filled.AutoAwesome
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.InsertDriveFile
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Stop
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material3.AssistChip
import androidx.compose.foundation.clickable
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.TextButton
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.res.stringResource
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.BuildConfig
import com.tulipskun.aixodia.R
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.foundation.layout.imePadding
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material.icons.filled.VisibilityOff
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedButton
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import com.tulipskun.aixodia.data.model.AttachmentRef
import com.tulipskun.aixodia.data.remote.ConnState
import com.tulipskun.aixodia.ui.settings.LabelledField
import com.tulipskun.aixodia.ui.theme.aixodia
import kotlinx.coroutines.launch

/**
 * The connection state: a coloured dot with the state's own word beside it.
 *
 * The dot alone was the whole signal, and red against green is exactly the pair
 * a red-green colourblind reader cannot separate — and the header is where the
 * app says whether it can reach the machine. The word is small and quiet; it
 * carries the meaning, and the colour only reinforces it.
 */
@Composable
fun ConnDot(c: ConnState) {
    // Green / amber / red, the colours a status dot is expected to wear. The
    // scheme's primary was blue, which reads as "selected", not "connected".
    val (label, color) = when (c) {
        ConnState.ONLINE -> stringResource(R.string.online) to MaterialTheme.aixodia.online
        ConnState.CONNECTING -> stringResource(R.string.connecting) to MaterialTheme.aixodia.connecting
        ConnState.OFFLINE -> stringResource(R.string.offline) to MaterialTheme.aixodia.offline
        // Refusing the token is a red link too; the word is what separates it
        // from a daemon that is simply not there.
        ConnState.AUTH_FAILED -> stringResource(R.string.unauthorised) to MaterialTheme.aixodia.offline
    }
    Row(
        verticalAlignment = Alignment.CenterVertically,
        modifier = Modifier.padding(horizontal = 6.dp),
    ) {
        Box(
            Modifier
                .size(10.dp)
                .clip(CircleShape)
                .background(color),
        )
        Text(
            label,
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(start = 5.dp),
        )
    }
}

/**
 * First-launch sign-in gate.
 *
 * One way in: GitHub's device flow proves the account in a browser, the engine
 * that account published is read from its rendezvous repository, and the GitHub
 * token is traded once for the engine's own session. There is no password here
 * and no second app to install.
 */
@Composable
fun SetupNeeded(
    onSignedIn: () -> Unit,
    onOpenSettings: () -> Unit = {},
) {
    val context = androidx.compose.ui.platform.LocalContext.current
    val scope = rememberCoroutineScope()
    var error by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var userCode by remember { mutableStateOf("") }
    val store = remember { SettingsStore(context) }
    Box(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.navigationBars.union(WindowInsets.ime))) {
        Column(
            Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(28.dp),
            verticalArrangement = Arrangement.Center,
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Icon(
                Icons.Default.AutoAwesome,
                contentDescription = null,
                modifier = Modifier.size(48.dp).padding(bottom = 12.dp),
                tint = MaterialTheme.colorScheme.primary,
            )
            Text("Sign in to AIxodia", style = MaterialTheme.typography.headlineSmall, textAlign = TextAlign.Center)
            Spacer(Modifier.size(8.dp))
            Text(
                "Approve this device in your browser. No password is typed here.",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.Center,
                modifier = Modifier.widthIn(max = 420.dp),
            )
            Spacer(Modifier.size(20.dp))
            // One button. If a GitHub token from an earlier sign-in is still on
            // disk, it is used silently: the engine's session expires, its LAN
            // address changes, and neither is a reason to make the owner walk
            // through a browser again. Only when that fails does the device
            // flow run. Disabled while in flight so a double tap cannot open
            // two approvals.
            Button(
                enabled = !busy,
                onClick = {
                    error = ""
                    busy = true
                    scope.launch {
                        val login = com.tulipskun.aixodia.data.remote.GitHubLogin
                        val stored = runCatching { store.githubToken() }.getOrDefault("")
                        if (stored.isNotBlank()) {
                            try {
                                val where = login.findEngine(stored)
                                val (who, session) = login.engineSession(where.base, stored)
                                android.util.Log.i("SignIn", "renewed the session for $who at ${where.base}")
                                store.saveDiscoveredEngine(where.engine, where.base)
                                store.saveAccessCookie(session)
                                busy = false
                                onSignedIn()
                                return@launch
                            } catch (refused: com.tulipskun.aixodia.data.remote.GitHubLogin.Refused) {
                                // The saved token is stale or the account lost
                                // access: say it in the log and let the browser
                                // prove the account again.
                                android.util.Log.i("SignIn", "saved token unusable: ${refused.code}")
                            } catch (failure: Throwable) {
                                android.util.Log.w("SignIn", "saved token attempt failed", failure)
                            }
                        }
                        try {
                            // 1. The user approves this phone on GitHub, and the
                            //    phone receives a GitHub token. No password is
                            //    typed here; the browser does the proving.
                            val code = login.requestCode()
                            userCode = code.userCode
                            android.util.Log.i(
                                "SignIn",
                                "code ${code.userCode} interval=${code.interval}s expires=${code.expiresIn}s",
                            )
                            context.startActivity(
                                android.content.Intent(
                                    android.content.Intent.ACTION_VIEW,
                                    android.net.Uri.parse(code.openUrl),
                                ),
                            )
                            val token = login.awaitToken(code)
                            android.util.Log.i("SignIn", "GitHub approved; token ${token.length} chars")
                            store.saveGithubToken(token)

                            // 2. The engine signed in with the same account
                            //    published its LAN address. Read it, dial it,
                            //    and trade the token for the engine's session.
                            val rendezvous = login.findEngine(token)
                            val (sessionLogin, session) = login.engineSession(rendezvous.base, token)
                            android.util.Log.i("SignIn", "engine accepted $sessionLogin at ${rendezvous.base}")
                            store.saveDiscoveredEngine(rendezvous.engine, rendezvous.base)
                            store.saveAccessCookie(session)
                            userCode = ""
                            busy = false
                            onSignedIn()
                        } catch (refused: com.tulipskun.aixodia.data.remote.GitHubLogin.Refused) {
                            android.util.Log.w("SignIn", "refused: ${refused.code} ${refused.message}")
                            busy = false
                            userCode = ""
                            error = refused.message ?: "Unable to sign in"
                        } catch (failure: Throwable) {
                            android.util.Log.e(
                                "SignIn",
                                "sign-in threw ${failure::class.java.name}: ${failure.message}",
                                failure,
                            )
                            busy = false
                            userCode = ""
                            error = failure.message ?: "Unable to sign in"
                        }
                    }
                },
                modifier = Modifier.widthIn(max = 420.dp).fillMaxWidth(),
            ) {
                Text(if (busy) "Signing in…" else "Sign in with GitHub")
            }
            if (userCode.isNotBlank()) {
                Spacer(Modifier.size(12.dp))
                Text(
                    "Code: $userCode",
                    style = MaterialTheme.typography.titleMedium,
                    textAlign = TextAlign.Center,
                )
                Spacer(Modifier.size(4.dp))
                Text(
                    "Approve it in the browser, then come back here.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    textAlign = TextAlign.Center,
                )
            }
            Spacer(Modifier.size(12.dp))
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                TextButton(onClick = { error = ""; busy = false }) { Text("Cancel") }
                // Reachable before sign-in on purpose: updating and setting the
                // engine address do not need a session, and a broken sign-in
                // must not trap the user in a screen with no way out.
                TextButton(onClick = onOpenSettings) { Text("Settings") }
            }
            if (error.isNotBlank()) {
                Spacer(Modifier.size(12.dp))
                Text(error, color = MaterialTheme.colorScheme.error, textAlign = TextAlign.Center)
            }
        }
        Text(
            "v${BuildConfig.VERSION_NAME}",
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.align(Alignment.BottomEnd).padding(16.dp),
        )
    }
}

/** Empty thread — ChatGPT-style welcome with a clear call to action. */
@Composable
fun EmptyChatState() {
    Column(
        Modifier
            .fillMaxWidth()
            .padding(top = 56.dp, start = 28.dp, end = 28.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Icon(
            Icons.Default.AutoAwesome,
            contentDescription = null,
            modifier = Modifier.size(40.dp),
            tint = MaterialTheme.colorScheme.primary,
        )
        Text(
            stringResource(R.string.empty_title),
            style = MaterialTheme.typography.titleMedium,
        )
        Text(
            stringResource(R.string.empty_hint),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
    }
}

/** Offline / reconnect banner above the composer. */
@Composable
fun OfflineBanner(@StringRes messageRes: Int, onRetry: () -> Unit) {
    Surface(
        color = MaterialTheme.colorScheme.errorContainer,
        contentColor = MaterialTheme.colorScheme.onErrorContainer,
        shape = MaterialTheme.shapes.medium,
        modifier = Modifier
            .fillMaxWidth()
            .padding(bottom = 6.dp)
            // A red box is a visual-only error: nothing announced it, so a
            // screen reader user finds out only when they reach the text by
            // accident. Assertive because it interrupts to say the app is down.
            .semantics { liveRegion = LiveRegionMode.Assertive },
    ) {
        Row(
            Modifier.padding(start = 12.dp, end = 4.dp, top = 4.dp, bottom = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                stringResource(messageRes),
                style = MaterialTheme.typography.bodySmall,
                modifier = Modifier.weight(1f),
            )
            TextButton(onClick = onRetry) { Text(stringResource(R.string.offline_retry)) }
        }
    }
}

/**
 * The composer: one rounded card holding the message being written and every
 * control that acts on it, laid out the way Claude's is.
 *
 * The controls sit in a row along the card's bottom edge rather than beside the
 * field. A button beside the field takes width from every line of a long
 * message; along the bottom it takes none, and it puts send where a thumb
 * already rests. The field itself is borderless inside the card — the card is
 * the only edge the eye needs, and a second rounded outline inside it is what
 * made the old composer read as a form rather than as a place to type.
 */
@Composable
fun ChatComposer(
    draft: String,
    onDraftChange: (String) -> Unit,
    busy: Boolean,
    connected: Boolean = true,
    /** False while a sent turn waits for its first word back: send stays put, disabled. */
    activityStarted: Boolean = true,
    onSend: () -> Unit,
    onStop: () -> Unit,
    commands: List<ComposerCommand>,
    modelLabel: String,
    onModel: () -> Unit,
    /** Opens the terminal window: the shell on the machine the engine runs on. */
    onTerminal: () -> Unit = {},
    /** Opens the screen window: the machine's own display, under a finger. */
    onScreen: () -> Unit = {},
    modifier: Modifier = Modifier,
    attachments: List<AttachmentRef> = emptyList(),
    uploading: Boolean = false,
    onAttach: () -> Unit = {},
    onRemoveAttachment: (Int) -> Unit = {},
) {
    val attachLabel = stringResource(R.string.attach)
    val stopLabel = stringResource(R.string.stop)
    val sendLabel = stringResource(R.string.send)
    val fieldLabel = stringResource(R.string.composer_label)
    val card = MaterialTheme.shapes.extraLarge
    val canSend = canSendMessage(draft, attachments.isNotEmpty(), busy, connected, uploading)
    var commandMenuOpen by remember { mutableStateOf(false) }
    Column(
        modifier
            .fillMaxWidth()
            .widthIn(max = 900.dp)
            .clip(card)
            .background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .border(1.dp, MaterialTheme.colorScheme.surfaceVariant, card)
            .padding(start = 12.dp, end = 8.dp, top = 12.dp, bottom = 8.dp),
    ) {
        // Picked files wait above the field as removable chips, so it is clear
        // what will travel with the next message before it is sent.
        if (attachments.isNotEmpty()) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(bottom = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                attachments.forEachIndexed { index, a ->
                    AssistChip(
                        onClick = { onRemoveAttachment(index) },
                        label = { Text(a.label(), maxLines = 1) },
                        trailingIcon = {
                            Icon(
                                Icons.Default.Close,
                                contentDescription = "Remove ${a.name}",
                                modifier = Modifier.size(16.dp),
                            )
                        },
                    )
                }
            }
        }
        BasicTextField(
            value = draft,
            onValueChange = onDraftChange,
            // The placeholder is a separate Text, so once anything is typed it
            // was gone and the field had no name at all: TalkBack announced
            // "edit box" and nothing else. The label stays with the field.
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 2.dp)
                .semantics { contentDescription = fieldLabel },
            textStyle = MaterialTheme.typography.bodyLarge.copy(
                color = MaterialTheme.colorScheme.onSurface,
            ),
            maxLines = 5,
            cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
            decorationBox = { inner ->
                Box {
                    if (draft.isEmpty()) {
                        Text(
                            stringResource(R.string.composer_hint),
                            style = MaterialTheme.typography.bodyLarge,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                        )
                    }
                    inner()
                }
            },
        )
        Spacer(Modifier.size(8.dp))
        // Two groups, pushed apart: everything the message is about on the left,
        // everything that ends it on the right. The left group carries the weight
        // and the model pill takes what it is given, so the name is as wide as it
        // needs and only the true remainder becomes the gap.
        //
        // Weighting the pill against a weighted gap instead — which is what this
        // did at first — hands the pill only its share of the free width. A long
        // model id then ellipsised with 60dp of the row sitting empty beside it.
        Row(
            Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            // The gap between the groups is padding, not a spacer: the left group
            // is measured against what the right one leaves it, and a trailing
            // spacer squeezed into what is left over collapses to zero exactly
            // when the name is long enough to need it — the pills then touch.
            // Padding is reserved before the children are measured, so it holds.
            Row(
                modifier = Modifier.weight(1f, fill = false).padding(end = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                DiscControl(label = attachLabel, onClick = onAttach, enabled = !uploading) { tint ->
                    Icon(Icons.Default.Add, contentDescription = null, tint = tint)
                }
                Spacer(Modifier.size(8.dp))
                // The model is chosen once per chat and then left alone, so it
                // reads as a label on the message rather than as a control to
                // work. It ellipsises only once the row has nothing left to give
                // it, which is what keeps a long id from pushing send off the row.
                PillControl(label = modelLabel, onClick = onModel)
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                // The terminal is a glyph, not a word: `>_` is what a prompt
                // looks like, and it sits with the slash because both open
                // something rather than send something.
                DiscControl(
                    label = stringResource(R.string.terminal),
                    onClick = onTerminal,
                    outlined = true,
                ) {
                    Text(
                        ">_",
                        style = MaterialTheme.typography.titleMedium,
                        color = MaterialTheme.colorScheme.primary,
                    )
                }
                Spacer(Modifier.size(6.dp))
                // The screen sits beside the shell it belongs to: a monitor is
                // what the machine looks like, `>_` is what talking to it does.
                DiscControl(
                    label = stringResource(R.string.screen),
                    onClick = onScreen,
                    outlined = true,
                ) {
                    Text(
                        "▭",
                        style = MaterialTheme.typography.titleMedium,
                        color = MaterialTheme.colorScheme.primary,
                    )
                }
                Spacer(Modifier.size(6.dp))
                // The command menu is the slash: a slash at the start of a line
                // is what it does, so the button can say it with one glyph and no
                // word at all. It keeps the ring its neighbours do not wear, which
                // is what says it opens something rather than sends something.
                Box {
                    DiscControl(
                        label = stringResource(R.string.cmd),
                        onClick = { commandMenuOpen = true },
                        outlined = true,
                    ) {
                        Text(
                            "/",
                            style = MaterialTheme.typography.titleMedium,
                            color = MaterialTheme.colorScheme.primary,
                        )
                    }
                    DropdownMenu(
                        expanded = commandMenuOpen,
                        onDismissRequest = { commandMenuOpen = false },
                    ) {
                        commands.forEach { command ->
                            DropdownMenuItem(
                                text = { Text(command.label) },
                                enabled = command.enabled,
                                onClick = {
                                    commandMenuOpen = false
                                    command.onClick()
                                },
                            )
                        }
                    }
                }
                Spacer(Modifier.size(6.dp))
                // While the turn runs, send becomes stop — but only once the
                // turn has answered with something. A question still on its way
                // keeps the send arrow, disabled: there is nothing to stop yet.
                if (busy && activityStarted) {
                    DiscControl(label = stopLabel, onClick = onStop, primary = true) { tint ->
                        Icon(Icons.Default.Stop, contentDescription = null, tint = tint)
                    }
                } else {
                    DiscControl(
                        label = sendLabel,
                        onClick = onSend,
                        enabled = canSend,
                        primary = true,
                    ) { tint ->
                        Icon(Icons.Default.ArrowUpward, contentDescription = null, tint = tint)
                    }
                }
            }
        }
    }
}

/** The composer's send-arrow eligibility, independent of rendering. */
internal fun canSendMessage(
    draft: String,
    hasAttachments: Boolean,
    busy: Boolean,
    connected: Boolean,
    uploading: Boolean,
): Boolean = (draft.isNotBlank() || hasAttachments) &&
    !uploading &&
    !busy &&
    // Text is queued offline; files need the daemon that will receive them.
    (connected || !hasAttachments)

/**
 * A round, wordless control for the composer's bottom row. What it does is a
 * content description rather than a label: four labelled buttons would crowd
 * the model name out of the row.
 *
 * The glyph is a slot rather than an [ImageVector] because the command button is
 * a slash and the rest are icons; the tint is handed to the slot so a disabled
 * control dims whatever it is holding.
 *
 * [primary] paints the one button that ends the turn in the accent blue, which
 * is what separates it from the quiet discs beside it. [outlined] draws the
 * hairline ring that says a control opens something. Disabled, everything drops
 * back to the same grey as its neighbours.
 */
@Composable
private fun DiscControl(
    label: String,
    onClick: () -> Unit,
    enabled: Boolean = true,
    primary: Boolean = false,
    outlined: Boolean = false,
    // 48dp is the platform floor for a touch target, and these are raw
    // Surface-and-clickable discs rather than Material buttons, so nothing
    // enforces it for them: the box *is* the hit area.
    size: Dp = 48.dp,
    content: @Composable (Color) -> Unit,
) {
    val container =
        if (primary && enabled) MaterialTheme.aixodia.send
        else MaterialTheme.colorScheme.surfaceContainerHighest
    val tint = if (enabled) MaterialTheme.colorScheme.onSurface
    else MaterialTheme.colorScheme.onSurface.copy(alpha = 0.38f)
    Box(
        contentAlignment = Alignment.Center,
        modifier = Modifier
            .size(size)
            .clip(CircleShape)
            .background(container)
            .then(
                if (outlined) Modifier.border(1.dp, MaterialTheme.colorScheme.outlineVariant, CircleShape)
                else Modifier
            )
            .clickable(enabled = enabled, onClick = onClick)
            .semantics {
                contentDescription = label
                role = Role.Button
            },
    ) {
        content(tint)
    }
}

/**
 * A full-round label that acts as a button — the shape Claude gives the model.
 * Base size and weight: it names something, so it sits quietly next to the
 * round controls instead of competing with them. It wears the hairline the round
 * controls do not, because unlike them it opens a sheet rather than acting at
 * once.
 */
@Composable
private fun PillControl(
    label: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Box(
        contentAlignment = Alignment.Center,
        modifier = modifier
            .height(48.dp)
            .clip(CircleShape)
            .background(MaterialTheme.colorScheme.surfaceContainerHighest)
            .border(1.dp, MaterialTheme.colorScheme.outlineVariant, CircleShape)
            .clickable(onClick = onClick)
            .semantics { role = Role.Button }
            // 10 rather than 12: the row has four controls in it, and the two
            // dp the pills give back are the two dp the model name is short of
            // fitting. It still reads as a pill, not as a filled word.
            .padding(horizontal = 10.dp),
    ) {
        Text(
            label,
            style = MaterialTheme.typography.labelLarge,
            color = MaterialTheme.colorScheme.onSurface,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}


/**
 * One entry of the command menu in the composer's bottom row.
 *
 * A command runs on the phone, so it needs no round trip and no daemon
 * support: the menu is the set of things a chat can be asked to do that are
 * not messages. [enabled] is false when the command would do nothing — asking
 * to stop while nothing is running, or to clear an empty box — so the menu
 * keeps the same shape instead of rows appearing and vanishing.
 */
data class ComposerCommand(
    val label: String,
    val enabled: Boolean = true,
    val onClick: () -> Unit,
)

/**
 * What the "+" button opens: a sheet to choose where the file comes from. The
 * photo picker handles images and video; the document picker handles anything
 * else. Both feed the same upload, so the choice is only about which system
 * picker is right for the content.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AttachSheet(
    onMedia: () -> Unit,
    onFile: () -> Unit,
    onDismiss: () -> Unit,
) {
    ModalBottomSheet(onDismissRequest = onDismiss, dragHandle = { BottomSheetDefaults.DragHandle() }) {
        Column(
            Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(bottom = 12.dp),
        ) {
            // The two options say everything; a heading above them would only
            // repeat it and push the rows down, so there is none.
            AttachOption(Icons.Default.Image, stringResource(R.string.attach_media), onMedia)
            AttachOption(Icons.Default.InsertDriveFile, stringResource(R.string.attach_file), onFile)
        }
    }
}

@Composable
private fun AttachOption(icon: androidx.compose.ui.graphics.vector.ImageVector, label: String, onClick: () -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .padding(horizontal = 20.dp, vertical = 16.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(icon, contentDescription = null, tint = MaterialTheme.colorScheme.primary)
        Spacer(Modifier.size(16.dp))
        Text(label, style = MaterialTheme.typography.bodyLarge)
    }
}


/**
 * The bar, as the console draws it.
 *
 * 68 tall, a menu button on the left that is a 44 square with a hairline around
 * it, the lockup in the middle, and one control on the right. The screen's own
 * title is not here: on the console a bar carries the product and the screen
 * underneath carries the title, so a thread reads the same way on both.
 *
 * The status-bar inset wraps the whole bar: ground and hairline start below the
 * system bar, not under it. The Scaffold's content insets are zero and each bar
 * handles its own, so the thread is inset once — here, around the bar.
 */
@Composable
fun ConsoleBar(
    onMenu: () -> Unit,
    menuLabel: String,
    onAction: () -> Unit,
    actionLabel: String,
    actionIcon: ImageVector = Icons.Default.Refresh,
) {
    Row(
        Modifier
            .fillMaxWidth()
            // Outside the height, so the inset moves the bar itself down. Inside
            // it only moved the buttons down and left the ground and border drawn
            // up under the transparent status bar.
            .statusBarsPadding()
            .height(68.dp)
            .background(MaterialTheme.colorScheme.background)
            .border(width = 1.dp, color = MaterialTheme.aixodia.line)
            .padding(horizontal = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        BarButton(Icons.Default.Menu, menuLabel, onMenu)
        Row(
            Modifier.weight(1f),
            horizontalArrangement = Arrangement.Center,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Image(
                painter = painterResource(R.drawable.aixodia_mark),
                contentDescription = null,
                modifier = Modifier.size(22.dp),
            )
            Spacer(Modifier.size(8.dp))
            Text(
                "AIxodia",
                style = MaterialTheme.typography.headlineSmall,
                letterSpacing = 0.2.sp,
                color = MaterialTheme.colorScheme.onSurface,
            )
        }
        BarButton(actionIcon, actionLabel, onAction)
    }
}

/** A bar's control: 44 square, a step above the page, with a hairline of its own. */
@Composable
private fun BarButton(icon: androidx.compose.ui.graphics.vector.ImageVector, label: String, onClick: () -> Unit) {
    Box(
        Modifier
            .size(44.dp)
            .clip(MaterialTheme.shapes.medium)
            .background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .border(1.dp, MaterialTheme.aixodia.line, MaterialTheme.shapes.medium)
            .clickable(onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            icon,
            contentDescription = null,
            modifier = Modifier.size(18.dp),
            tint = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/**
 * What the screen is, said once above it: the title on the left edge and one
 * reading on the right, the way the console heads a list.
 */
@Composable
fun ScreenHead(title: String, meta: String) {
    Row(
        Modifier
            .fillMaxWidth()
            .padding(start = 4.dp, end = 4.dp, top = 8.dp, bottom = 4.dp),
        verticalAlignment = Alignment.Bottom,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(
            title,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            style = MaterialTheme.typography.headlineSmall,
            color = MaterialTheme.colorScheme.onSurface,
        )
        if (meta.isNotBlank()) {
            Text(
                meta,
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                fontFamily = androidx.compose.ui.text.font.FontFamily.Monospace,
            )
        }
    }
}

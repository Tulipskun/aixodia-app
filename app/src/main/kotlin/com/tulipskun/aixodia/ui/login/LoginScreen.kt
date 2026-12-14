package com.tulipskun.aixodia.ui.login

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PersistableBundle
import android.provider.Settings
import android.util.Log
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.OpenInNew
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Error
import androidx.compose.material.icons.filled.SystemUpdate
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.tulipskun.aixodia.BuildConfig
import com.tulipskun.aixodia.R
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.data.remote.GitHubLogin
import com.tulipskun.aixodia.update.UpdateManager
import com.tulipskun.aixodia.ui.theme.Space
import com.tulipskun.aixodia.ui.theme.aixodia
import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/** What the update dialog's leading icon shows for the current phase. */
private enum class UpdateDialogIcon { Working, Success, Failed }

/**
 * First-launch login screen.
 *
 * One way in: GitHub's device flow proves the account in a browser, the engine
 * that account published is read from its rendezvous repository, and that
 * same GitHub token is then presented to the engine directly. There is no
 * password here and no second app to install.
 */
@Composable
fun LoginScreen(
    onSignedIn: () -> Unit,
    onOpenSettings: () -> Unit = {},
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var error by remember { mutableStateOf("") }
    var browserError by remember { mutableStateOf("") }
    var attempt by remember { mutableStateOf<Job?>(null) }
    var approval by remember { mutableStateOf<GitHubLogin.DeviceCode?>(null) }
    var updateAttempt by remember { mutableStateOf<Job?>(null) }
    var updateMsg by remember { mutableStateOf("") }
    var updateFailed by remember { mutableStateOf(false) }
    var updateProgress by remember { mutableStateOf<Float?>(null) }
    val store = remember { SettingsStore(context) }
    // The system animator scale is the platform's reduced-motion switch: at 0 the
    // user has asked for no animation, so card appearances and size changes apply
    // instantly instead of running the fade below.
    val reducedMotion = remember(context) {
        Settings.Global.getFloat(context.contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f
    }
    val codeLabel = stringResource(R.string.sign_in_clipboard_label)
    val noBrowser = stringResource(R.string.sign_in_no_browser)
    val networkError = stringResource(R.string.sign_in_network_error)
    val failed = stringResource(R.string.sign_in_failed)

    fun copyAndOpen(code: GitHubLogin.DeviceCode) {
        browserError = ""
        val clip = ClipData.newPlainText(codeLabel, code.userCode)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            clip.description.extras = PersistableBundle().apply {
                putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true)
            }
        }
        context.getSystemService(ClipboardManager::class.java)?.setPrimaryClip(clip)
        try {
            context.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(code.verificationUrl)))
        } catch (_: ActivityNotFoundException) {
            browserError = noBrowser
        }
    }

    suspend fun connect(githubToken: String) {
        val published = GitHubLogin.findEngines(githubToken)
        val target = published.engines.first()
        store.saveEngineCatalog(published.engines, target.base, githubToken, sessionToken = published.sessionToken)
        store.saveDaemon(target.base)
        onSignedIn()
    }

    // The GitHub login is already proven by the time this runs. Reaching the
    // engine is discovery's job, renewed in the background, so an engine that
    // is down or unpublished must not trap the user
    // on this screen: enter the app and let discovery catch up. A rejected
    // GitHub token is the one failure that is still the login's to report.
    suspend fun connectOrEnterHome(githubToken: String) {
        try {
            connect(githubToken)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (refused: GitHubLogin.Refused) {
            if (refused.githubTokenRejected) throw refused
            Log.w("SignIn", "Engine sign-in deferred: ${refused.message}")
            onSignedIn()
        } catch (e: Exception) {
            Log.w("SignIn", "Engine sign-in deferred: ${e.message}")
            onSignedIn()
        }
    }

    fun signIn() {
        if (attempt != null) return
        error = ""
        browserError = ""
        val job = scope.launch(start = CoroutineStart.LAZY) {
            try {
                val savedToken = store.githubToken()
                if (savedToken.isNotBlank()) {
                    try {
                        connectOrEnterHome(savedToken)
                        return@launch
                    } catch (refused: GitHubLogin.Refused) {
                        // The saved token was rejected: fall through to a
                        // fresh device flow below.
                    }
                }

                val code = GitHubLogin.requestCode()
                approval = code
                copyAndOpen(code)
                val grant = GitHubLogin.awaitToken(code)
                approval = null
                error = ""
                // Keep the approved account if Engine discovery or sign-in needs a retry.
                store.saveGithubGrant(grant)
                connectOrEnterHome(grant.accessToken)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (refused: GitHubLogin.Refused) {
                error = refused.message ?: failed
            } catch (network: IOException) {
                Log.w("SignIn", "Sign-in network error", network)
                error = networkError
            } catch (failure: Exception) {
                Log.e("SignIn", "Sign-in failed", failure)
                error = failed
            } finally {
                approval = null
                attempt = null
            }
        }
        attempt = job
        job.start()
    }

    // The same check the settings update row runs, through the same manager:
    // announce/check/download/install, with the wording shared so the two
    // screens cannot drift. The public release needs no sign-in to fetch.
    fun checkForUpdate() {
        if (updateAttempt != null) return
        updateFailed = false
        updateProgress = null
        updateMsg = "Checking…"
        val job = scope.launch {
            try {
                val result = UpdateManager.check()
                val (words, update) = UpdateManager.announce(result)
                updateFailed = result is UpdateManager.Check.Failed
                updateMsg = words
                if (update == null) return@launch
                val apk = UpdateManager.download(context, update) { p ->
                    updateProgress = p / 100f
                    updateMsg = "Loading $p% (${update.label})"
                }
                updateProgress = 1f
                updateMsg = "Ready to install ${update.label}"
                UpdateManager.install(context, apk)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (e: Exception) {
                updateFailed = true
                updateMsg = "Update failed: ${e.message}"
            } finally {
                updateAttempt = null
            }
        }
        updateAttempt = job
    }

    Box(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.navigationBars.union(WindowInsets.ime))) {
        Column(
            Modifier.fillMaxSize()
                .then(if (reducedMotion) Modifier else Modifier.animateContentSize())
                .verticalScroll(rememberScrollState())
                .padding(horizontal = Space.s5, vertical = Space.s5),
            verticalArrangement = Arrangement.Center,
            horizontalAlignment = Alignment.Start,
        ) {
            Surface(
                shape = MaterialTheme.shapes.medium,
                color = MaterialTheme.colorScheme.surfaceContainerHigh,
                border = BorderStroke(1.dp, MaterialTheme.aixodia.lineStrong),
                modifier = Modifier.size(56.dp),
            ) {
                Box(contentAlignment = Alignment.Center, modifier = Modifier.fillMaxSize()) {
                    Image(
                        painter = painterResource(R.drawable.aixodia_mark),
                        contentDescription = null,
                        modifier = Modifier.size(32.dp),
                    )
                }
            }
            Spacer(Modifier.size(Space.s4))
            Text(
                stringResource(R.string.sign_in_title),
                style = MaterialTheme.typography.headlineSmall,
                textAlign = TextAlign.Start,
            )
            Spacer(Modifier.size(Space.s2))
            Text(
                stringResource(R.string.sign_in_same_account),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.Start,
                modifier = Modifier.widthIn(max = 360.dp),
            )
            Spacer(Modifier.size(Space.s5))
            val code = approval
            Button(
                enabled = attempt == null || code != null,
                onClick = { approval?.let(::copyAndOpen) ?: signIn() },
                shape = MaterialTheme.shapes.extraLarge,
                // The one button on this screen is the accent, not a grey box
                // with a hairline: on a page this empty, a neutral fill reads as
                // "nothing to do here".
                colors = ButtonDefaults.buttonColors(
                    containerColor = MaterialTheme.colorScheme.primary,
                    contentColor = MaterialTheme.colorScheme.onPrimary,
                    disabledContainerColor = MaterialTheme.colorScheme.surfaceContainerLow,
                    disabledContentColor = MaterialTheme.colorScheme.onSurfaceVariant,
                ),
                border = BorderStroke(1.dp, MaterialTheme.aixodia.lineStrong),
                modifier = Modifier.widthIn(max = 360.dp).fillMaxWidth().heightIn(min = 52.dp),
            ) {
                if (attempt != null && code == null) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(20.dp),
                        strokeWidth = 2.dp,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Spacer(Modifier.size(Space.s2))
                }
                if (code != null) {
                    Icon(
                        Icons.AutoMirrored.Filled.OpenInNew,
                        contentDescription = null,
                        modifier = Modifier.size(20.dp),
                    )
                    Spacer(Modifier.size(Space.s2))
                }
                Text(stringResource(when {
                    code != null -> R.string.sign_in_copy_and_open
                    attempt != null -> R.string.sign_in_working
                    else -> R.string.sign_in_github
                }))
            }
            Spacer(Modifier.size(Space.s3))
            // No reservation here: the column animates its own height, so the card
            // can appear where it belongs instead of leaving a hole under the button.
            Box(modifier = Modifier.widthIn(max = 360.dp).fillMaxWidth()) {
                androidx.compose.animation.AnimatedVisibility(
                    visible = code != null,
                    enter = if (reducedMotion) EnterTransition.None else fadeIn(tween(220)),
                    exit = if (reducedMotion) ExitTransition.None else fadeOut(tween(150)),
                ) {
                    Surface(
                        shape = MaterialTheme.shapes.medium,
                        color = MaterialTheme.colorScheme.surfaceContainerHigh,
                        border = BorderStroke(1.dp, MaterialTheme.aixodia.line),
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Column(
                            horizontalAlignment = Alignment.Start,
                            modifier = Modifier.padding(Space.s4),
                        ) {
                            Text(
                                code?.userCode ?: "",
                                style = MaterialTheme.typography.headlineSmall.copy(
                                    fontFamily = FontFamily.Monospace,
                                    letterSpacing = 2.sp,
                                ),
                                color = MaterialTheme.colorScheme.onSurface,
                                textAlign = TextAlign.Start,
                            )
                            Spacer(Modifier.size(Space.s2))
                            Text(
                                stringResource(R.string.sign_in_approval_hint),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                textAlign = TextAlign.Start,
                            )
                        }
                    }
                }
            }
            Spacer(Modifier.size(Space.s3))
            Row(horizontalArrangement = Arrangement.spacedBy(Space.s2)) {
                if (attempt != null) {
                    Button(
                        onClick = {
                            attempt?.cancel()
                            approval = null
                            error = ""
                            browserError = ""
                        },
                        shape = MaterialTheme.shapes.extraLarge,
                        colors = ButtonDefaults.buttonColors(
                            containerColor = MaterialTheme.colorScheme.surfaceContainerLow,
                            contentColor = MaterialTheme.colorScheme.onSurface,
                        ),
                        border = BorderStroke(1.dp, MaterialTheme.aixodia.lineStrong),
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) { Text(stringResource(R.string.cancel)) }
                }
            }
        }
        if (browserError.isNotBlank()) {
            AlertDialog(
                onDismissRequest = { browserError = "" },
                modifier = Modifier.width(320.dp),
                text = {
                    Text(
                        browserError,
                        style = MaterialTheme.typography.bodySmall,
                    )
                },
                confirmButton = {
                    TextButton(onClick = { browserError = "" }) { Text(stringResource(R.string.close)) }
                },
            )
        }
        if (error.isNotBlank()) {
            AlertDialog(
                onDismissRequest = { error = "" },
                modifier = Modifier.width(320.dp),
                text = {
                    Text(
                        error,
                        style = MaterialTheme.typography.bodySmall,
                    )
                },
                confirmButton = {
                    TextButton(onClick = { error = "" }) { Text(stringResource(R.string.close)) }
                },
            )
        }
        if (updateMsg.isNotBlank()) {
            val updateIcon = when {
                updateAttempt != null -> UpdateDialogIcon.Working
                updateFailed -> UpdateDialogIcon.Failed
                else -> UpdateDialogIcon.Success
            }
            AlertDialog(
                onDismissRequest = {
                    if (updateAttempt == null) updateMsg = ""
                },
                modifier = Modifier.width(320.dp),
                title = { Text(stringResource(R.string.check_for_updates)) },
                text = {
                    Column {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            modifier = Modifier.heightIn(min = 48.dp),
                        ) {
                            AnimatedContent(
                                targetState = updateIcon,
                                transitionSpec = {
                                    if (reducedMotion) {
                                        EnterTransition.None togetherWith ExitTransition.None
                                    } else {
                                        fadeIn(tween(220)) togetherWith fadeOut(tween(150))
                                    }
                                },
                                label = "update dialog icon",
                            ) { icon ->
                                when (icon) {
                                    UpdateDialogIcon.Working -> CircularProgressIndicator(
                                        modifier = Modifier.size(24.dp),
                                        strokeWidth = 2.5.dp,
                                        color = MaterialTheme.colorScheme.primary,
                                    )
                                    UpdateDialogIcon.Success -> Icon(
                                        Icons.Default.CheckCircle,
                                        contentDescription = null,
                                        modifier = Modifier.size(24.dp),
                                        tint = MaterialTheme.colorScheme.primary,
                                    )
                                    UpdateDialogIcon.Failed -> Icon(
                                        Icons.Default.Error,
                                        contentDescription = null,
                                        modifier = Modifier.size(24.dp),
                                        tint = MaterialTheme.colorScheme.error,
                                    )
                                }
                            }
                            Spacer(Modifier.size(Space.s3))
                            Text(
                                updateMsg,
                                style = MaterialTheme.typography.bodySmall,
                                modifier = Modifier.weight(1f),
                            )
                        }
                        Spacer(Modifier.size(Space.s3))
                        Box(modifier = Modifier.fillMaxWidth().height(4.dp)) {
                            if (updateAttempt != null) {
                                if (updateProgress != null) {
                                    LinearProgressIndicator(
                                        progress = { updateProgress ?: 0f },
                                        modifier = Modifier.fillMaxSize(),
                                        color = MaterialTheme.colorScheme.primary,
                                        trackColor = MaterialTheme.colorScheme.surfaceContainerHighest,
                                    )
                                } else {
                                    LinearProgressIndicator(
                                        modifier = Modifier.fillMaxSize(),
                                        color = MaterialTheme.colorScheme.primary,
                                        trackColor = MaterialTheme.colorScheme.surfaceContainerHighest,
                                    )
                                }
                            }
                        }
                    }
                },
                confirmButton = {
                    if (updateAttempt != null) {
                        TextButton(
                            onClick = {
                                updateAttempt?.cancel()
                                updateMsg = ""
                            },
                        ) { Text(stringResource(R.string.cancel)) }
                    } else {
                        TextButton(onClick = { updateMsg = "" }) { Text(stringResource(R.string.close)) }
                    }
                },
            )
        }
        // Reachable before sign-in on purpose: updating and setting the engine
        // address do not need a session, and a broken sign-in must not trap the
        // user in a screen with no way out. Both are overflow actions in the
        // top corner, out of the sign-in flow's way.
        var menuOpen by remember { mutableStateOf(false) }
        Box(
            modifier = Modifier
                .align(Alignment.TopEnd)
                .statusBarsPadding()
                .padding(Space.s2),
        ) {
            Surface(
                onClick = { menuOpen = true },
                shape = CircleShape,
                color = MaterialTheme.colorScheme.surfaceContainerHigh,
                border = BorderStroke(1.dp, MaterialTheme.aixodia.lineStrong),
                modifier = Modifier.size(48.dp),
            ) {
                Box(contentAlignment = Alignment.Center, modifier = Modifier.fillMaxSize()) {
                    Icon(
                        Icons.Default.MoreVert,
                        contentDescription = stringResource(R.string.more_options),
                        modifier = Modifier.size(22.dp),
                        tint = MaterialTheme.colorScheme.onSurface,
                    )
                }
            }
            DropdownMenu(expanded = menuOpen, onDismissRequest = { menuOpen = false }) {
                DropdownMenuItem(
                    text = { Text(stringResource(R.string.settings)) },
                    leadingIcon = {
                        Icon(
                            Icons.Default.Settings,
                            contentDescription = null,
                            modifier = Modifier.size(20.dp),
                        )
                    },
                    onClick = {
                        menuOpen = false
                        onOpenSettings()
                    },
                )
                DropdownMenuItem(
                    text = { Text(stringResource(R.string.check_for_updates)) },
                    leadingIcon = {
                        Icon(
                            Icons.Default.SystemUpdate,
                            contentDescription = null,
                            modifier = Modifier.size(20.dp),
                        )
                    },
                    onClick = {
                        menuOpen = false
                        checkForUpdate()
                    },
                )
            }
        }
        Text(
            "v${BuildConfig.VERSION_NAME}",
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.align(Alignment.BottomEnd).padding(Space.s4),
        )
    }
}

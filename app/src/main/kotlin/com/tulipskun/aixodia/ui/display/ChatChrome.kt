package com.tulipskun.aixodia.ui.display

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PersistableBundle
import android.util.Log
import androidx.annotation.StringRes
import androidx.compose.foundation.Image
import androidx.compose.foundation.border
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.ui.res.painterResource
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.AutoAwesome
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.clickable
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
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
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.BuildConfig
import com.tulipskun.aixodia.R
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material.icons.filled.VisibilityOff
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedButton
import androidx.compose.runtime.saveable.rememberSaveable
import com.tulipskun.aixodia.data.remote.ConnState
import com.tulipskun.aixodia.data.remote.GitHubLogin
import com.tulipskun.aixodia.ui.settings.LabelledField
import com.tulipskun.aixodia.ui.theme.aixodia
import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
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
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var error by remember { mutableStateOf("") }
    var attempt by remember { mutableStateOf<Job?>(null) }
    var approval by remember { mutableStateOf<GitHubLogin.DeviceCode?>(null) }
    val store = remember { SettingsStore(context) }
    val codeLabel = stringResource(R.string.sign_in_clipboard_label)
    val noBrowser = stringResource(R.string.sign_in_no_browser)
    val networkError = stringResource(R.string.sign_in_network_error)
    val failed = stringResource(R.string.sign_in_failed)

    fun copyAndOpen(code: GitHubLogin.DeviceCode) {
        error = ""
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
            error = noBrowser
        }
    }

    suspend fun connect(githubToken: String) {
        val engine = GitHubLogin.findEngine(githubToken)
        val session = GitHubLogin.engineSession(engine.base, githubToken)
        if (store.saveEngineSession(engine, session, githubToken)) onSignedIn()
    }

    fun signIn() {
        if (attempt != null) return
        error = ""
        val job = scope.launch(start = CoroutineStart.LAZY) {
            try {
                val savedToken = store.githubToken()
                if (savedToken.isNotBlank()) {
                    try {
                        connect(savedToken)
                        return@launch
                    } catch (refused: GitHubLogin.Refused) {
                        if (!refused.githubTokenRejected) throw refused
                    }
                }

                val code = GitHubLogin.requestCode()
                approval = code
                copyAndOpen(code)
                val githubToken = GitHubLogin.awaitToken(code)
                approval = null
                error = ""
                // Keep the approved account if Engine discovery or sign-in needs a retry.
                store.saveGithubToken(githubToken)
                connect(githubToken)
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
            Text(
                stringResource(R.string.sign_in_title),
                style = MaterialTheme.typography.headlineSmall,
                textAlign = TextAlign.Center,
            )
            Spacer(Modifier.size(8.dp))
            Text(
                stringResource(R.string.sign_in_same_account),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.Center,
                modifier = Modifier.widthIn(max = 420.dp),
            )
            Spacer(Modifier.size(20.dp))
            val code = approval
            Button(
                enabled = attempt == null || code != null,
                onClick = { approval?.let(::copyAndOpen) ?: signIn() },
                modifier = Modifier.widthIn(max = 420.dp).fillMaxWidth(),
            ) {
                Text(stringResource(when {
                    code != null -> R.string.sign_in_copy_and_open
                    attempt != null -> R.string.sign_in_working
                    else -> R.string.sign_in_github
                }))
            }
            if (code != null) {
                Spacer(Modifier.size(12.dp))
                Text(
                    stringResource(R.string.sign_in_code, code.userCode),
                    style = MaterialTheme.typography.titleMedium,
                    textAlign = TextAlign.Center,
                )
                Spacer(Modifier.size(4.dp))
                Text(
                    stringResource(R.string.sign_in_approval_hint),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    textAlign = TextAlign.Center,
                )
            }
            Spacer(Modifier.size(12.dp))
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                if (attempt != null) {
                    TextButton(onClick = {
                        attempt?.cancel()
                        approval = null
                        error = ""
                    }) { Text(stringResource(R.string.cancel)) }
                }
                // Reachable before sign-in on purpose: updating and setting the
                // engine address do not need a session, and a broken sign-in
                // must not trap the user in a screen with no way out.
                TextButton(onClick = onOpenSettings) { Text(stringResource(R.string.settings)) }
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

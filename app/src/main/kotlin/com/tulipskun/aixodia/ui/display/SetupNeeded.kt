package com.tulipskun.aixodia.ui.display

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.AutoAwesome
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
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
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import com.tulipskun.aixodia.BuildConfig
import com.tulipskun.aixodia.SettingsStore
import kotlinx.coroutines.launch

/**
 * First-launch sign-in gate.
 *
 * One way in, following `auth_system.md`: the auth Worker mints a device code,
 * the browser proves the account behind Cloudflare Access, and the app polls
 * until the Worker hands over the token. There is no PKCE hand-off and no
 * engine-issued session: the Worker is the only sign-in authority.
 */
@Composable
fun SetupNeeded(
    daemonUrl: String,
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
            // One button: the Worker mints the code, the browser proves the
            // account, and the app only waits. Disabled while in flight so a
            // double tap cannot open two approvals.
            Button(
                enabled = !busy,
                onClick = {
                    error = ""
                    busy = true
                    scope.launch {
                        try {
                            // The device flow belongs to the auth Worker, not the
                            // engine: the engine may be down, and it serves no
                            // /auth/device/* route at all.
                            val origin = com.tulipskun.aixodia.DEFAULT_AUTH_URL
                            android.util.Log.i("SignIn", "requesting device code from $origin")
                            val code = com.tulipskun.aixodia.data.remote.DeviceFlow
                                .requestCode(origin, android.os.Build.MODEL ?: "Android")
                            userCode = code.userCode
                            android.util.Log.i(
                                "SignIn",
                                "code ${code.userCode} interval=${code.interval}s expires=${code.expiresIn}s",
                            )
                            // The browser does the login and the Approve page.
                            context.startActivity(
                                android.content.Intent(
                                    android.content.Intent.ACTION_VIEW,
                                    android.net.Uri.parse(code.openUrl),
                                ),
                            )
                            // Wait for the approval, then keep the token. It is
                            // delivered exactly once, so it is stored before
                            // anything else can fail.
                            val token = com.tulipskun.aixodia.data.remote.DeviceFlow
                                .awaitToken(origin, code)
                            android.util.Log.i("SignIn", "got a token, ${token.length} chars")
                            store.saveAccessCookie(token)
                            android.util.Log.i("SignIn", "token stored; signed in")
                            userCode = ""
                            busy = false
                            onSignedIn()
                        } catch (refused: com.tulipskun.aixodia.data.remote.DeviceFlow.Refused) {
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
                Text(if (busy) "Signing in…" else "Sign in with browser")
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

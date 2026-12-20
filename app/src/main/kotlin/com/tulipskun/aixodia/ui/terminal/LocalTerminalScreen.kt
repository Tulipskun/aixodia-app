package com.tulipskun.aixodia.ui.terminal

import android.os.Handler
import android.os.Looper

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import com.tulipskun.aixodia.local.LocalRuntime
import com.tulipskun.aixodia.local.RootfsInstaller
import com.tulipskun.aixodia.ui.theme.Space
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun LocalTerminalScreen(onBack: () -> Unit) {
    val context = LocalContext.current
    val rootfs = remember(context) { LocalRuntime.rootfsDir(context) }
    var installed by remember(context) { mutableStateOf(LocalRuntime.isInstalled(context)) }
    val libStatus = remember { LocalRuntime.ensureLoaded() }
    var running by remember { mutableStateOf(false) }
    var output by remember {
        mutableStateOf(
            if (installed) {
                "Debian 13 (trixie) arm64 rootfs detected.\nPath: ${rootfs.absolutePath}\n"
            } else {
                "Rootfs not installed.\nPath: ${rootfs.absolutePath}\n" + (libStatus.exceptionOrNull()?.let { "Runtime error: ${it::class.simpleName}: ${it.message}\n" } ?: "")
            },
        )
    }



    suspend fun runShell() {
        if (running || !installed) return
        running = true
            val text = withContext(Dispatchers.IO) {
                runCatching {
                    LocalRuntime.ensureLoaded().getOrThrow()
                    val handle = LocalRuntime.nativeCreate(rootfs.absolutePath)
                    try {
                        val code = LocalRuntime.nativeRunElf(handle, "/bin/sh", 200_000)
                        val bytes = LocalRuntime.nativeDrainStdout(handle)
                        val body = bytes.toString(Charsets.UTF_8)
                        buildString {
                            if (body.isNotEmpty()) append(body)
                            append("\n[exit $code]\n")
                        }
                    } finally {
                        LocalRuntime.nativeDestroy(handle)
                    }
                }.getOrElse { err ->
                    "[error] ${err::class.simpleName}: ${err.message}\n"
                }
            }
            output += text
            running = false
        }

    LaunchedEffect(Unit) {
        if (!installed && RootfsInstaller.hasBundledAsset(context)) {
            running = true
            output = "Setting up Debian 13 arm64...\n"
            val res = withContext(Dispatchers.IO) {
                RootfsInstaller.extractFromAssets(context) { msg -> Handler(Looper.getMainLooper()).post { output += "$msg\n" } }
            }
            res.onSuccess { n ->
                installed = LocalRuntime.isInstalled(context)
                output += "Ready ($n entries).\n"
            }.onFailure { err ->
                output += "[setup error] ${err.message}\n"
            }
            running = false
        } else if (!installed) {
            output += "Bundled asset not found in APK: ${RootfsInstaller.ASSET_NAME}\n"
        }
        if (installed) {
            runShell()
        }
    }

    Scaffold(
        containerColor = MaterialTheme.colorScheme.background,
        topBar = {
            TopAppBar(
                colors = TopAppBarDefaults.topAppBarColors(
                    containerColor = MaterialTheme.colorScheme.surface,
                ),
                title = { Text("Terminal", style = MaterialTheme.typography.titleMedium) },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back")
                    }
                },
            )
        },
    ) { padding ->
        Box(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding)
                    .background(MaterialTheme.colorScheme.surfaceContainerLowest)
                    .verticalScroll(rememberScrollState())
                    .padding(Space.s3),
            ) {
                SelectionContainer {
                    Text(
                        output,
                        style = MaterialTheme.typography.bodySmall,
                        fontFamily = FontFamily.Monospace,
                        color = MaterialTheme.colorScheme.onSurface,
                    )
                }
        }
    }
}

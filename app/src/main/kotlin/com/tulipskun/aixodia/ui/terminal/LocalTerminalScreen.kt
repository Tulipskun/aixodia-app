package com.tulipskun.aixodia.ui.terminal

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import com.tulipskun.aixodia.local.LocalRuntime
import com.tulipskun.aixodia.local.RootfsInstaller
import com.tulipskun.aixodia.ui.theme.Space
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun LocalTerminalScreen(onBack: () -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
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


    val importLauncher = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri == null) return@rememberLauncherForActivityResult
        running = true
        output += "Importing archive...\n"
        scope.launch {
            val res = withContext(Dispatchers.IO) {
                RootfsInstaller.importFromUri(context, uri) { msg -> output += "$msg\n" }
            }
            res.onSuccess { n ->
                installed = LocalRuntime.isInstalled(context)
                output += "Imported $n files.\n"
            }.onFailure { err -> output += "[import error] ${err.message}\n" }
            running = false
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
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(MaterialTheme.colorScheme.surfaceContainerLow)
                    .padding(Space.s3),
                verticalArrangement = Arrangement.spacedBy(Space.s2),
            ) {
                Text(
                    if (installed) "Debian 13 arm64 ready" else "Rootfs missing",
                    style = MaterialTheme.typography.titleSmall,
                    color = MaterialTheme.colorScheme.onSurface,
                )
                Text(
                    rootfs.absolutePath,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    fontFamily = FontFamily.Monospace,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(Space.s2)) {
                    if (!installed) {
                        Button(
                            enabled = !running,
                            shape = MaterialTheme.shapes.small,
                            onClick = { importLauncher.launch(arrayOf("*/*")) },
                        ) { Text(if (running) "Installing..." else "Install (.tar.gz)") }
                    } else Button(
                        enabled = !running,
                        shape = MaterialTheme.shapes.small,
                        onClick = {
                            running = true
                            scope.launch {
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
                        },
                    ) {
                        Text(if (running) "Running..." else "Run /bin/sh")
                    }
                    OutlinedButton(
                        shape = MaterialTheme.shapes.small,
                        onClick = { output = "" },
                    ) {
                        Text("Clear")
                    }
                }
            }
            HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)
            Box(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth()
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
}

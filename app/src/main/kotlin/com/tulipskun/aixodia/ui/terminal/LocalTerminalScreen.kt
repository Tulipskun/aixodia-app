package com.tulipskun.aixodia.ui.terminal

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Text
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Scaffold
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.viewinterop.AndroidView
import com.tulipskun.aixodia.local.LocalRuntime
import com.tulipskun.aixodia.local.RootfsInstaller
import com.tulipskun.aixodia.term.TerminalEmulator
import com.tulipskun.aixodia.term.TerminalOutput
import com.tulipskun.aixodia.term.TerminalView
import com.tulipskun.aixodia.ui.theme.Palette
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

@Composable
fun LocalTerminalScreen(onBack: () -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var handle by remember { mutableLongStateOf(0L) }
    var terminalView by remember { mutableStateOf<TerminalView?>(null) }
    var commandInput by remember { mutableStateOf("") }

    val output = remember {
        object : TerminalOutput {
            override fun write(bytes: ByteArray) {
                val h = handle
                if (h != 0L) {
                    scope.launch(Dispatchers.IO) { LocalRuntime.nativeWriteStdin(h, bytes) }
                }
            }
            override fun onScreenChanged() {
                terminalView?.post { terminalView?.onContentChanged() }
            }
            override fun onTitleChanged(title: String) {}
            override fun onClipboard(text: String) {}
        }
    }

    val emulator = remember { TerminalEmulator(cols = 80, rows = 24, output = output) }

    suspend fun writeLine(text: String) {
        val formatted = text.replace("\r\n", "\n").replace("\n", "\r\n") + "\r\n"
        withContext(Dispatchers.Main) {
            emulator.write(formatted.toByteArray(Charsets.UTF_8))
            terminalView?.onContentChanged()
        }
    }

    LaunchedEffect(Unit) {
        LocalRuntime.ensureLoaded().onFailure { err ->
            writeLine("Failed to load local runtime: ${err.message ?: err}")
            return@LaunchedEffect
        }
        if (!LocalRuntime.isInstalled(context)) {
            val installResult = withContext(Dispatchers.IO) {
                if (RootfsInstaller.hasBundledAsset(context)) {
                    RootfsInstaller.extractFromAssets(context) { msg -> scope.launch { writeLine(msg) } }
                } else {
                    RootfsInstaller.downloadAndExtract(context) { msg -> scope.launch { writeLine(msg) } }
                }
            }
            installResult.onFailure { err ->
                writeLine("Rootfs install failed: ${err.message ?: err}")
                return@LaunchedEffect
            }
        }
        val rootfs = LocalRuntime.rootfsDir(context).absolutePath
        val h = withContext(Dispatchers.IO) { LocalRuntime.nativeCreate(rootfs) }
        if (h == 0L) {
            writeLine("Failed to create local runtime instance.")
            return@LaunchedEffect
        }
        handle = h
        withContext(Dispatchers.IO) {
            LocalRuntime.nativeRunElf(h, "/bin/sh", 200_000)
            val stdout = LocalRuntime.nativeDrainStdout(h)
            if (stdout.isNotEmpty()) {
                withContext(Dispatchers.Main) {
                    emulator.write(normalizeCrlf(stdout))
                    terminalView?.onContentChanged()
                }
            }
        }
    }

    DisposableEffect(Unit) {
        onDispose {
            val h = handle
            if (h != 0L) {
                handle = 0L
                LocalRuntime.nativeDestroy(h)
            }
        }
    }

    Scaffold(modifier = Modifier.fillMaxSize(), containerColor = Palette.ink) { innerPadding ->
        Column(modifier = Modifier.fillMaxSize().padding(innerPadding).imePadding()) {
        AndroidView(
            modifier = Modifier.weight(1f).fillMaxWidth(),
            factory = { ctx ->
                TerminalView(ctx).apply {
                    setBackgroundColor(Palette.ink.toArgb())
                    setEmulator(emulator)
                    isFocusable = true
                    isFocusableInTouchMode = true
                    inputSink = { bytes ->
                        val h = handle
                        if (h != 0L) {
                            scope.launch(Dispatchers.IO) { LocalRuntime.nativeWriteStdin(h, bytes) }
                        }
                        scope.launch(Dispatchers.Main) {
                            emulator.write(bytes)
                            terminalView?.onContentChanged()
                        }
                    }
                    onResize = { cols, rows ->
                        if (emulator.columns != cols || emulator.rows != rows) emulator.resize(cols, rows)
                    }
                    terminalView = this
                    post {
                        requestFocus()
                        redrawAll()
                        showSoftKeyboard()
                    }
                }
            },
            update = { view ->
                terminalView = view
                if (view.width > 0) view.onContentChanged()
            },
        )
        TextField(
            value = commandInput,
            onValueChange = { commandInput = it },
            modifier = Modifier.fillMaxWidth().background(Color(0xFF161920)),
            placeholder = { Text("Type command...", color = Color(0xFF8B949E)) },
            singleLine = true,
            colors = TextFieldDefaults.colors(
                focusedTextColor = Color.White,
                unfocusedTextColor = Color.White,
                focusedContainerColor = Color(0xFF161920),
                unfocusedContainerColor = Color(0xFF161920),
                cursorColor = Color.White,
                focusedIndicatorColor = Color(0xFF30363D),
                unfocusedIndicatorColor = Color(0xFF30363D)
            ),
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
            keyboardActions = KeyboardActions(
                onSend = {
                    val cmd = commandInput
                    val bytes = (cmd + "\n").toByteArray(Charsets.UTF_8)
                    val echoBytes = (cmd + "\r\n").toByteArray(Charsets.UTF_8)
                    val h = handle
                    if (h != 0L) {
                        scope.launch(Dispatchers.IO) { LocalRuntime.nativeWriteStdin(h, bytes) }
                    }
                    emulator.write(echoBytes)
                    terminalView?.onContentChanged()
                    commandInput = ""
                }
            )
        )
        }
    }
}

private fun normalizeCrlf(bytes: ByteArray): ByteArray {
    val out = java.io.ByteArrayOutputStream(bytes.size + 16)
    var prev: Byte = 0
    for (b in bytes) {
        if (b == 10.toByte() && prev != 13.toByte()) {
            out.write(13)
        }
        out.write(b.toInt())
        prev = b
    }
    return out.toByteArray()
}


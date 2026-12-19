package com.tulipskun.aixodia.ui.screen

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import com.tulipskun.aixodia.data.remote.ScreenSocket

/**
 * The keys a phone keyboard does not have.
 *
 * A remote desktop needs Escape, Tab, the arrows and the function keys, and a
 * phone's keyboard has none of them. Rather than build a whole keyboard, this is
 * the row of keys that is missing — the typing itself is the phone's own
 * keyboard, which already knows every language the phone does.
 *
 * Text is sent as text, not as keystrokes, so what is typed here reaches the
 * machine exactly as written: Thai included.
 *
 * [ask] is how many times the keyboard has been wanted. The bar is composed once
 * and stays composed while it is shown, so it re-takes the keyboard on every new
 * ask rather than only on its first composition — a reader who put the keyboard
 * away with Back still has the bar on screen, and a later tap in a text field has
 * to bring the keyboard back.
 */
@Composable
fun KeyboardBar(socket: ScreenSocket, ask: Int = 0, autoFocus: Boolean = true, showShortcutRow: Boolean = true) {
    var compose by remember { mutableStateOf("") }
    var ctrl by remember { mutableStateOf(false) }
    var alt by remember { mutableStateOf(false) }
    // The bar appears because typing is wanted — the keyboard icon, or a tap that
    // landed in something text can be typed into — so it takes the phone's
    // keyboard at once, and again on every later ask.
    val field = remember { FocusRequester() }
    val keyboard = LocalSoftwareKeyboardController.current
    LaunchedEffect(ask) {
        if (!autoFocus && ask == 0) return@LaunchedEffect
        field.requestFocus()
        // Focus alone is a suggestion: the keyboard belongs to the window, and
        // asking for it directly is what makes it come back after Back.
        keyboard?.show()
    }
    DisposableEffect(Unit) {
        onDispose { keyboard?.hide() }
    }

    fun modifiers(): List<String> = buildList {
        if (ctrl) add("ctrl")
        if (alt) add("alt")
    }

    fun send(key: String) {
        socket.key(key, modifiers())
        // A modifier is for one key, the way a physical chord works.
        ctrl = false
        alt = false
    }

    fun typed(value: String) {
        // With a modifier held, the field is a way to press a chord. Without
        // one, it is ordinary text in whatever language it was written in.
        if (ctrl || alt) {
            socket.key(value, modifiers())
            ctrl = false
            alt = false
        } else {
            socket.text(value)
        }
        compose = ""
    }

    /**
     * The Enter key, whether or not anything was typed first.
     *
     * An empty box used to swallow it: `typed("")` has nothing to send, so a
     * reader who wanted to press Enter on the machine — to accept a dialog, run a
     * command, confirm a search — had no way to do it, because the only Enter on
     * the bar was the one that sent the text and there was no text. An empty box
     * means the machine's Enter, and that is a key rather than a paste.
     */
    fun enter() {
        if (compose.isEmpty() && !ctrl && !alt) send(ScreenKeys.Return) else typed(compose)
    }

    androidx.compose.foundation.layout.Column(
        Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surface),
    ) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            BasicTextField(
                value = compose,
                onValueChange = { compose = it },
                singleLine = true,
                textStyle = MaterialTheme.typography.bodyMedium.copy(
                    color = MaterialTheme.colorScheme.onSurface,
                ),
                cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                keyboardActions = KeyboardActions(onSend = { enter() }),
                modifier = Modifier
                    .weight(1f)
                    .focusRequester(field)
                    .background(MaterialTheme.colorScheme.surfaceVariant)
                    .padding(horizontal = 8.dp, vertical = 12.dp)
                    .onPreviewKeyEvent { event ->
                        // An empty field has nothing of its own to edit, so an
                        // edit key belongs to the machine: a backspace that
                        // only empty a box the user cannot see is a key that
                        // does nothing. A field with text keeps its own
                        // editing, which is what a text box is for.
                        if (compose.isNotEmpty() || event.type != KeyEventType.KeyDown) {
                            return@onPreviewKeyEvent false
                        }
                        val name = ScreenKeys.forEditKey(event.key) ?: return@onPreviewKeyEvent false
                        send(name)
                        true
                    },
                decorationBox = { field ->
                    if (compose.isEmpty()) {
                        Text(
                            if (ctrl || alt) "key for the chord…" else "Type text...",
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    field()
                },
            )
            // The phone's own Enter is not something to rely on: a keyboard
            // that sends the wrong action, or none, leaves typed text in the
            // box with no way out, and with nothing typed an Enter still has a
            // job on the machine. This key is always there.
            Key("↵", on = false, tall = true) { enter() }
        }

        if (showShortcutRow) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 8.dp, vertical = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Modifier.width(1.dp)
                Key("⌫", on = false) { send(ScreenKeys.BackSpace) }
                Key("Del", on = false) { send(ScreenKeys.Delete) }
                Key("Esc", on = false) { send("Escape") }
                Key("Tab", on = false) { send("Tab") }
                Key("Ctrl", on = ctrl) { ctrl = !ctrl }
                Key("Alt", on = alt) { alt = !alt }
                Key("←", on = false) { send(ScreenKeys.Left) }
                Key("↑", on = false) { send(ScreenKeys.Up) }
                Key("↓", on = false) { send(ScreenKeys.Down) }
                Key("→", on = false) { send(ScreenKeys.Right) }
                Key("Home", on = false) { send(ScreenKeys.Home) }
                Key("End", on = false) { send(ScreenKeys.End) }
                Key("PgUp", on = false) { send("Prior") }
                Key("PgDn", on = false) { send("Next") }
                listOf("F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12")
                    .forEach { name -> Key(name, on = false) { send(name) } }
            }
        }
    }
}

@Composable
private fun Key(label: String, on: Boolean, tall: Boolean = false, onPress: () -> Unit) {
    Text(
        label,
        style = MaterialTheme.typography.labelLarge,
        color = if (on) {
            MaterialTheme.colorScheme.onPrimary
        } else {
            MaterialTheme.colorScheme.onSurface
        },
        modifier = Modifier
            .background(
                if (on) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.surfaceVariant,
            )
            .pointerTapPress(onPress)
            .padding(horizontal = if (tall) 12.dp else 10.dp, vertical = if (tall) 12.dp else 8.dp),
    )
}

/** A press that reports itself once, on the way down, like a key. */
private fun Modifier.pointerTapPress(onPress: () -> Unit): Modifier =
    this.then(
        Modifier.pointerInput(onPress) {
            detectTapGestures(onPress = { onPress() })
        },
    )

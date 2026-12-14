package com.tulipskun.aixodia.ui.settings

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.ErrorOutline
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import com.tulipskun.aixodia.data.model.AgentRoute

/**
 * Shared building blocks for the settings screen — keeps connection /
 * provider / agent sections visually consistent like a typical app settings page.
 */
/**
 * A one-line outcome above the settings list.
 *
 * [error] is passed in, not guessed: this used to scan the message for Thai
 * negation words and "HTTP", so an English failure without those tokens was
 * painted as a success — a green banner over a failed save. Only the code that
 * knows the outcome can classify it.
 */
@Composable
fun StatusBanner(text: String, error: Boolean = false) {
    val scheme = MaterialTheme.colorScheme
    Surface(
        color = if (error) scheme.errorContainer else scheme.secondaryContainer,
        contentColor = if (error) scheme.onErrorContainer else scheme.onSecondaryContainer,
        shape = MaterialTheme.shapes.medium,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(
            Modifier.padding(12.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                if (error) Icons.Default.ErrorOutline else Icons.Default.CheckCircle,
                contentDescription = null,
                modifier = Modifier.size(18.dp),
            )
            // Without the weight the text block was measured at the row's full
            // width while starting after the icon, so its second line ran under it.
            Text(text, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
        }
    }
}

@Composable
fun SectionCard(
    title: String,
    subtitle: String = "",
    content: @Composable ColumnScope.() -> Unit,
) {
    Card(
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow),
        shape = MaterialTheme.shapes.large,
    ) {
        Column(
            // 14/8 rather than 16/10: a page of cards is read as one column, and
            // the extra four pixels a card used to spend on its own edges bought
            // nothing but a longer scroll.
            Modifier.fillMaxWidth().padding(horizontal = 14.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(title, style = MaterialTheme.typography.titleMedium)
            if (subtitle.isNotBlank()) {
                Text(
                    subtitle,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            content()
        }
    }
}

@Composable
fun RouteCard(
    title: String,
    route: AgentRoute,
    modelCount: Int,
    onPickProvider: () -> Unit,
    onPickModel: () -> Unit,
) {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(title, style = MaterialTheme.typography.titleSmall)
        PickerRow("provider", route.provider.ifBlank { "Select provider" }, onPick = onPickProvider)
        PickerRow(
            label = "model",
            value = route.model.ifBlank { "Select model" },
            hint = if (route.provider.isBlank()) "Select a provider first" else "$modelCount models in this provider",
            onPick = onPickModel,
        )
    }
}

@Composable
fun PickerRow(label: String, value: String, hint: String = "", onPick: () -> Unit) {
    Surface(
        onClick = onPick,
        color = MaterialTheme.colorScheme.surfaceContainer,
        shape = MaterialTheme.shapes.medium,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(
            Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text(label, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(value, style = MaterialTheme.typography.bodyLarge, maxLines = 1)
                if (hint.isNotBlank()) {
                    Text(hint, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
            Icon(Icons.Default.ExpandMore, contentDescription = null)
        }
    }
}

/**
 * One text field, one anatomy: short label, the box, then the explanation.
 *
 * The screen used to write `OutlinedTextField` nine times with the label, the
 * placeholder and the explanation arranged differently in each place. One of them
 * put a whole sentence in the label — "ที่อยู่ daemon (tunnel) — แชทสด และ
 * provider/model" — which wrapped to two lines and drew the second line across
 * the field's own outline.
 *
 * A Material label floats above the box, so it has to stay a label. Anything that
 * needs explaining belongs in [hint], which sits under the box where there is
 * room for it, and is omitted when there is nothing to say.
 */
@Composable
fun LabelledField(
    label: String,
    value: String,
    onValueChange: (String) -> Unit,
    modifier: Modifier = Modifier,
    hint: String? = null,
    placeholder: String? = null,
    singleLine: Boolean = true,
    minLines: Int = 1,
    visualTransformation: VisualTransformation = VisualTransformation.None,
    keyboardOptions: KeyboardOptions = KeyboardOptions.Default,
    trailing: @Composable (RowScope.() -> Unit)? = null,
    leading: @Composable (RowScope.() -> Unit)? = null,
) {
    OutlinedTextField(
        value = value,
        onValueChange = onValueChange,
        label = { Text(label) },
        placeholder = placeholder?.let { { Text(it) } },
        supportingText = hint?.let { { Text(it) } },
        singleLine = singleLine,
        minLines = minLines,
        visualTransformation = visualTransformation,
        keyboardOptions = keyboardOptions,
        trailingIcon = trailing?.let(::iconRowSlot),
        leadingIcon = leading?.let(::iconRowSlot),
        modifier = modifier.fillMaxWidth(),
    )
}

/**
 * Material hands the trailing and leading slots a single centred box, so two
 * icons emitted into it land on top of each other instead of beside each
 * other — which is exactly how the token field came to have its paste and
 * visibility buttons stacked. The slots are typed as [RowScope] and wrapped
 * here, so a caller cannot produce an overlap by listing two icons.
 */
private fun iconRowSlot(content: @Composable RowScope.() -> Unit): @Composable () -> Unit = {
    Row(verticalAlignment = Alignment.CenterVertically, content = content)
}

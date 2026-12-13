package com.tulipskun.aixodia.ui.display

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.BugReport
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import com.tulipskun.aixodia.EngineEntry
import com.tulipskun.aixodia.data.remote.FetchReport
import com.tulipskun.aixodia.data.remote.RoomChannel
import com.tulipskun.aixodia.ui.theme.aixodia
import kotlin.math.roundToInt

/**
 * One debug section: a title and the lines under it. Sections stay
 * separate so a fetch failure, a transport state and a round-trip time
 * never blur into one another.
 */
data class DebugSection(val title: String, val lines: List<String>)

/** The whole floating panel's data, sectioned by what it describes. */
fun debugSections(
    report: FetchReport?,
    directChannels: Set<String>,
    iceStates: Map<String, String>,
    punchTimes: Map<String, Long>,
    engines: List<EngineEntry>,
    healthRttMs: Map<String, Long>,
    bridgeState: String,
): List<DebugSection> {
    val discovery = mutableListOf<String>()
    if (report == null) {
        discovery += "No fetch yet — waiting for discovery…"
    } else {
        val whenText = java.text.SimpleDateFormat("HH:mm:ss", java.util.Locale.US)
            .format(java.util.Date(report.atEpochSec * 1000))
        discovery += "Fetched: $whenText"
        discovery += "Result: " + if (report.ok) "OK" else "FAILED"
        discovery += "HTTP: ${report.httpStatus}"
        discovery += "Variable present: " + if (report.variablePresent) "yes" else "no"
        if (report.engines.isEmpty()) {
            discovery += "Engines: none"
        } else {
            discovery += "Engines:"
            report.engines.forEach { discovery += "• $it" }
        }
        discovery += "Session token: " + if (report.sessionTokenPresent) {
            "present (sha256 ${report.sessionTokenHash12})"
        } else {
            "ABSENT"
        }
        discovery += "Catalog saved: " + if (report.savedToCatalog) "yes" else "no"
        if (report.movedTo.isNotBlank()) discovery += "Active moved to: ${report.movedTo}"
        if (report.error.isNotBlank()) discovery += "Error: ${report.error}"
    }
    val transport = listOf("bridge: $bridgeState") + RoomChannel.entries.map { channel ->
        val mode = if (channel.label in directChannels) "P2P" else "WSS"
        val punch = punchTimes[channel.label]?.let { " punched ${it}ms" } ?: ""
        val ice = iceStates[channel.label]
        if (ice.isNullOrBlank()) "${channel.label}: $mode$punch" else "${channel.label}: $mode$punch ($ice)"
    }
    val rtt = engines.map { entry ->
        val ms = healthRttMs[entry.url.trimEnd('/')]
        "${entry.name}: " + (ms?.let { "$it ms" } ?: "—")
    }
    return listOf(
        DebugSection("Discovery", discovery),
        DebugSection("Transport", transport),
        DebugSection("Health RTT", rtt),
    )
}

/**
 * The debug menu that floats over every screen: a bug bubble parked low
 * on the right edge (around 72% of the screen height, clear of the
 * status bar), tap to expand, drag either to move. Expanded it shows one
 * section per concern — what the last announcement fetch did, how each
 * room channel is carrying traffic right now, and how long each engine's
 * health reply took — with the whole lot copyable in one tap.
 */
@Composable
fun FloatingDebugMenu(
    sections: List<DebugSection>,
    onRefreshAgain: () -> Unit,
) {
    val expandedState = remember { mutableStateOf(false) }
    val density = LocalDensity.current
    val configuration = LocalConfiguration.current
    val screenWPx = with(density) { configuration.screenWidthDp.dp.roundToPx() }
    val screenHPx = with(density) { configuration.screenHeightDp.dp.roundToPx() }
    val dragXState = remember { mutableFloatStateOf(0f) }
    val dragYState = remember {
        mutableFloatStateOf(0.72f * with(density) { configuration.screenHeightDp.dp.roundToPx() })
    }
    val clipboard = LocalClipboardManager.current
    val allText = sections.joinToString("\n\n") { (title, lines) ->
        (listOf("== $title ==") + lines).joinToString("\n")
    }

    Box(Modifier.fillMaxSize()) {
        Box(
            Modifier
                .align(Alignment.TopEnd)
                .offset { IntOffset(dragXState.floatValue.roundToInt(), dragYState.floatValue.roundToInt()) }
                .padding(end = 12.dp),
        ) {
            if (expandedState.value) {
                Surface(
                    color = MaterialTheme.colorScheme.surfaceContainerHigh,
                    shape = MaterialTheme.shapes.medium,
                    border = BorderStroke(1.dp, MaterialTheme.aixodia.line),
                    modifier = Modifier.width(300.dp),
                ) {
                    Column {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            modifier = Modifier
                                .fillMaxWidth()
                                .pointerInput(Unit) {
                                    detectDragGestures { change, amount ->
                                        change.consume()
                                        dragXState.floatValue =
                                            (dragXState.floatValue + amount.x).coerceIn(-screenWPx.toFloat(), 0f)
                                        dragYState.floatValue =
                                            (dragYState.floatValue + amount.y).coerceIn(0f, screenHPx.toFloat())
                                    }
                                }
                                .padding(start = 12.dp, end = 4.dp, top = 4.dp, bottom = 4.dp),
                        ) {
                            Text(
                                "Debug",
                                style = MaterialTheme.typography.labelLarge,
                                modifier = Modifier.weight(1f),
                            )
                            IconButton(onClick = { expandedState.value = false }) {
                                Icon(
                                    Icons.Default.Close,
                                    contentDescription = "Collapse debug menu",
                                    modifier = Modifier.size(18.dp),
                                )
                            }
                        }
                        Column(
                            Modifier
                                .fillMaxWidth()
                                .heightIn(max = (configuration.screenHeightDp * 0.30f).dp)
                                .verticalScroll(rememberScrollState())
                                .padding(horizontal = 12.dp, vertical = 4.dp),
                        ) {
                            SelectionContainer {
                                Column {
                                    for ((title, lines) in sections) {
                                        Text(
                                            title,
                                            style = MaterialTheme.typography.labelLarge,
                                            color = MaterialTheme.colorScheme.onSurface,
                                        )
                                        lines.forEach { line ->
                                            Text(
                                                line,
                                                style = MaterialTheme.typography.bodySmall,
                                                fontFamily = FontFamily.Monospace,
                                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                            )
                                        }
                                        Text("", style = MaterialTheme.typography.bodySmall)
                                    }
                                }
                            }
                        }
                        Row(
                            Modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 4.dp),
                            horizontalArrangement = androidx.compose.foundation.layout.Arrangement.End,
                        ) {
                            TextButton(
                                onClick = { clipboard.setText(AnnotatedString(allText)) },
                            ) { Text("Copy") }
                            TextButton(onClick = onRefreshAgain) { Text("Refresh again") }
                        }
                    }
                }
            } else {
                Box(
                    Modifier
                        .size(48.dp)
                        .clip(CircleShape)
                        .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                        .border(1.dp, MaterialTheme.aixodia.line, CircleShape)
                        .pointerInput(Unit) {
                            detectDragGestures(
                                onDragStart = { },
                                onDragEnd = { },
                                onDragCancel = { },
                            ) { change, amount ->
                                change.consume()
                                dragXState.floatValue =
                                    (dragXState.floatValue + amount.x).coerceIn(-screenWPx.toFloat(), 0f)
                                dragYState.floatValue =
                                    (dragYState.floatValue + amount.y).coerceIn(0f, screenHPx.toFloat())
                            }
                        }
                        .clickable { expandedState.value = true },
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        Icons.Default.BugReport,
                        contentDescription = "Open debug menu",
                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.size(22.dp),
                    )
                }
            }
        }
    }
}

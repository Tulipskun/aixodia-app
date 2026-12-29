package com.tulipskun.aixodia.ui.nav

import androidx.compose.foundation.background
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsBottomHeight
import androidx.compose.foundation.selection.selectable
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Devices
import androidx.compose.material.icons.filled.Folder
import androidx.compose.material.icons.filled.Monitor
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.ripple
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import kotlin.math.abs
import kotlin.math.roundToInt

/**
 * The top-level places as a bottom bar: Engines, Terminal, Screen, File, Settings.
 *
 * They used to hide in a drawer that held nothing else — two destinations
 * behind a menu button and a swipe. A bar says both names all the time and
 * each is one tap away, which is all a two-place app needs.
 *
 * Selection is a top line indicator: a line along the bar's top edge over
 * the selected tab, sliding with the page position — tap or swipe, the
 * line tracks the content. No filled highlight behind the item; the
 * press ripple stays bounded to the item's full rectangle.
 */
@Composable
fun BottomNavBar(
    current: Place,
    onSelect: (Place) -> Unit,
    // Fractional page position from the pager (index into tabPlaces);
    // the indicator follows it mid-swipe. Defaults to the selected tab.
    position: Float = (current.tabIndex() ?: 0).toFloat(),
) {
    val scheme = MaterialTheme.colorScheme
    Surface(color = scheme.surfaceContainerLow, contentColor = scheme.onSurface) {
        Column {
            BoxWithConstraints(
                Modifier
                    .fillMaxWidth()
                    .height(72.dp),
            ) {
                val itemWidth = maxWidth / tabPlaces.size
                Row(Modifier.fillMaxSize()) {
                    for ((index, place) in tabPlaces.withIndex()) {
                        BottomNavItem(
                            label = place.tabLabel(),
                            icon = place.tabIcon(),
                            selected = current == place,
                            // Colour tracks the swipe itself: fully selected at
                            // this tab's position, fading to unselected one
                            // page away, interpolated every frame of the drag.
                            selectionFraction = (1f - abs(position - index)).coerceIn(0f, 1f),
                            modifier = Modifier.weight(1f),
                            onClick = { onSelect(place) },
                        )
                    }
                }
                // The top line indicator, over the selected tab, following
                // the pager position so a swipe drags it across.
                Box(
                    Modifier
                        .offset(x = itemWidth * position.coerceIn(0f, (tabPlaces.size - 1).toFloat()))
                        .size(width = itemWidth, height = 3.dp)
                        .background(scheme.primary),
                )
            }
            Spacer(Modifier.windowInsetsBottomHeight(WindowInsets.navigationBars))
        }
    }
}

@Composable
private fun BottomNavItem(
    label: String,
    icon: ImageVector,
    selected: Boolean,
    selectionFraction: Float,
    modifier: Modifier = Modifier,
    onClick: () -> Unit,
) {
    val scheme = MaterialTheme.colorScheme
    // No timed animation: the pager position drives the colour directly,
    // so it changes in step with the finger instead of lagging behind.
    val color = lerp(scheme.onSurfaceVariant, scheme.primary, selectionFraction)
    Column(
        modifier = modifier
            .fillMaxHeight()
            .selectable(
                selected = selected,
                role = Role.Tab,
                interactionSource = remember { MutableInteractionSource() },
                indication = ripple(bounded = true),
                onClick = onClick,
            ),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Icon(icon, contentDescription = null, tint = color)
        Spacer(Modifier.height(4.dp))
        Text(label, style = MaterialTheme.typography.labelMedium, color = color)
    }
}

/** The tab a fractional pager position settles nearest to. */
internal fun tabForPosition(position: Float): Place =
    tabPlaces[position.roundToInt().coerceIn(0, tabPlaces.size - 1)]

/**
 * Whether a settled pager page may write back into the selected tab.
 *
 * A tap that lands while a swipe is still travelling sets [tapTarget] and
 * animates to it; the interrupted swipe settling on its own page must not
 * overwrite that tap. Only a settle with no tap in flight — a plain swipe
 * coming to rest — syncs the tab.
 */
internal fun shouldSyncSettledPage(scrolling: Boolean, tapTarget: Int?): Boolean =
    !scrolling && tapTarget == null

private fun Place.tabLabel(): String = when (this) {
    Place.Engines -> "Engines"
    Place.TerminalTab -> "Terminal"
    Place.ScreenTab -> "Screen"
    Place.FileTab -> "File"
    else -> "Settings"
}

private fun Place.tabIcon(): ImageVector = when (this) {
    Place.Engines -> Icons.Default.Devices
    Place.TerminalTab -> Icons.Default.Terminal
    Place.ScreenTab -> Icons.Default.Monitor
    Place.FileTab -> Icons.Default.Folder
    else -> Icons.Default.Settings
}

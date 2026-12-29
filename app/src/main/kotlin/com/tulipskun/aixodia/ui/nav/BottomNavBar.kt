package com.tulipskun.aixodia.ui.nav

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.interaction.MutableInteractionSource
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
import androidx.compose.material.icons.filled.Settings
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
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp

/**
 * The two top-level places as a bottom bar: Engines and Settings.
 *
 * They used to hide in a drawer that held nothing else — two destinations
 * behind a menu button and a swipe. A bar says both names all the time and
 * each is one tap away, which is all a two-place app needs.
 *
 * The selected highlight is the item's whole rectangle, edge to edge, and
 * it slides across to the newly selected tab — the stock
 * NavigationBarItem's small pill around the icon alone read as a stray
 * dot, not as "this half of the bar is where you are". The press ripple
 * is bounded to the same full rectangle.
 */
@Composable
fun BottomNavBar(
    current: Place,
    onSelect: (Place) -> Unit,
) {
    val scheme = MaterialTheme.colorScheme
    Surface(color = scheme.surfaceContainerLow, contentColor = scheme.onSurface) {
        Column {
            BoxWithConstraints(
                Modifier
                    .fillMaxWidth()
                    .height(72.dp),
            ) {
                val itemWidth = maxWidth / 2
                val indicatorOffset by animateDpAsState(
                    targetValue = if (current == Place.Settings) itemWidth else 0.dp,
                    animationSpec = tween(durationMillis = 300, easing = FastOutSlowInEasing),
                    label = "bottomNavIndicator",
                )
                // The full-rectangle highlight, sliding under the items.
                Box(
                    Modifier
                        .offset(x = indicatorOffset)
                        .size(width = itemWidth, height = 72.dp)
                        .background(scheme.secondaryContainer),
                )
                Row(Modifier.fillMaxSize()) {
                    BottomNavItem(
                        label = "Engines",
                        icon = Icons.Default.Devices,
                        selected = current == Place.Engines,
                        modifier = Modifier.weight(1f),
                        onClick = { onSelect(Place.Engines) },
                    )
                    BottomNavItem(
                        label = "Settings",
                        icon = Icons.Default.Settings,
                        selected = current == Place.Settings,
                        modifier = Modifier.weight(1f),
                        onClick = { onSelect(Place.Settings) },
                    )
                }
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
    modifier: Modifier = Modifier,
    onClick: () -> Unit,
) {
    val scheme = MaterialTheme.colorScheme
    val color by animateColorAsState(
        targetValue = if (selected) scheme.primary else scheme.onSurfaceVariant,
        animationSpec = tween(durationMillis = 200),
        label = "bottomNavItemColor",
    )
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
        verticalArrangement = androidx.compose.foundation.layout.Arrangement.Center,
    ) {
        Icon(icon, contentDescription = null, tint = color)
        Spacer(Modifier.height(4.dp))
        Text(label, style = MaterialTheme.typography.labelMedium, color = color)
    }
}

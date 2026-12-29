package com.tulipskun.aixodia.ui.nav

import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Devices
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationBarItemDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.unit.dp

/**
 * The two top-level places as a bottom bar: Engines and Settings.
 *
 * They used to hide in a drawer that held nothing else — two destinations
 * behind a menu button and a swipe. A bar says both names all the time and
 * each is one tap away, which is all a two-place app needs.
 */
@Composable
fun BottomNavBar(
    current: Place,
    onSelect: (Place) -> Unit,
) {
    val scheme = MaterialTheme.colorScheme
    val itemColors = NavigationBarItemDefaults.colors(
        selectedIconColor = scheme.primary,
        selectedTextColor = scheme.primary,
        indicatorColor = scheme.secondaryContainer,
        unselectedIconColor = scheme.onSurfaceVariant,
        unselectedTextColor = scheme.onSurfaceVariant,
    )
    NavigationBar(
        containerColor = scheme.surfaceContainerLow,
        contentColor = scheme.onSurface,
        tonalElevation = 0.dp,
    ) {
        NavigationBarItem(
            selected = current == Place.Engines,
            onClick = { onSelect(Place.Engines) },
            icon = { Icon(Icons.Default.Devices, contentDescription = null) },
            label = { Text("Engines") },
            colors = itemColors,
        )
        NavigationBarItem(
            selected = current == Place.Settings,
            onClick = { onSelect(Place.Settings) },
            icon = { Icon(Icons.Default.Settings, contentDescription = null) },
            label = { Text("Settings") },
            colors = itemColors,
        )
    }
}

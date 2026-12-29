package com.tulipskun.aixodia.ui.snapshots

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.material3.MaterialTheme
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import app.cash.paparazzi.Paparazzi
import com.tulipskun.aixodia.ui.nav.BottomNavBar
import com.tulipskun.aixodia.ui.nav.Place
import com.tulipskun.aixodia.ui.theme.AIxodiaTheme
import org.junit.Rule
import org.junit.Test

/**
 * The bottom bar with each tab selected: selection is the top line indicator over the
 * selected tab, not a filled highlight.
 */
class BottomNavSnapshots {
    @get:Rule
    val paparazzi = Paparazzi()

    @Test
    fun bottomNavEnginesSelected() = paparazzi.snapshot {
        AIxodiaTheme {
            Column(Modifier.fillMaxWidth()) {
                Box(
                    Modifier
                        .fillMaxWidth()
                        .height(120.dp)
                        .background(MaterialTheme.colorScheme.background),
                )
                BottomNavBar(current = Place.Engines, onSelect = {})
            }
        }
    }

    @Test
    fun bottomNavTerminalSelected() = paparazzi.snapshot {
        AIxodiaTheme {
            Column(Modifier.fillMaxWidth()) {
                Box(
                    Modifier
                        .fillMaxWidth()
                        .height(120.dp)
                        .background(MaterialTheme.colorScheme.background),
                )
                BottomNavBar(current = Place.TerminalTab, onSelect = {})
            }
        }
    }

    // Mid-swipe between Engines and Terminal: both tabs' icon/label colours
    // sit halfway between selected and unselected, tracking the drag.
    @Test
    fun bottomNavMidSwipe() = paparazzi.snapshot {
        AIxodiaTheme {
            Column(Modifier.fillMaxWidth()) {
                Box(
                    Modifier
                        .fillMaxWidth()
                        .height(120.dp)
                        .background(MaterialTheme.colorScheme.background),
                )
                BottomNavBar(current = Place.Engines, onSelect = {}, position = 0.5f)
            }
        }
    }

    @Test
    fun bottomNavSettingsSelected() = paparazzi.snapshot {
        AIxodiaTheme {
            Column(Modifier.fillMaxWidth()) {
                Box(
                    Modifier
                        .fillMaxWidth()
                        .height(120.dp)
                        .background(MaterialTheme.colorScheme.background),
                )
                BottomNavBar(current = Place.Settings, onSelect = {})
            }
        }
    }
}

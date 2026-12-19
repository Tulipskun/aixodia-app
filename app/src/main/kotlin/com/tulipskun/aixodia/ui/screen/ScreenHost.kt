package com.tulipskun.aixodia.ui.screen

import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.runtime.remember
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.tulipskun.aixodia.data.remote.ClientToken
import com.tulipskun.aixodia.data.remote.RoomClient
import com.tulipskun.aixodia.data.remote.HistoryApi
import com.tulipskun.aixodia.data.remote.ScreenSocket
import com.tulipskun.aixodia.HapticStrength
import com.tulipskun.aixodia.SettingsStore

/**
 * The desktop as a place of its own: the socket belongs to this screen, and a
 * screen nobody is looking at is a socket the engine has to keep encoding for,
 * so the socket dies with the screen rather than being kept warm.
 */
@Composable
fun ScreenHost(
    settings: SettingsStore,
    room: RoomClient,
    clientToken: ClientToken,
    history: HistoryApi? = null,
    onLeave: () -> Unit,
) {
    val daemonUrl by settings.daemonUrlFlow.collectAsStateWithLifecycle(initialValue = "")
    val haptics by settings.hapticStrengthFlow.collectAsStateWithLifecycle(
        initialValue = HapticStrength.LIGHT,
    )
    val socket = remember(settings, room, clientToken) {
        ScreenSocket(settings, room, clientToken)
    }
    ScreenPanel(
        socket = socket,
            history = history,
        baseUrl = daemonUrl,
        settings = settings,
        onLeave = onLeave,
        haptics = haptics,
        modifier = Modifier.fillMaxSize(),
    )
}

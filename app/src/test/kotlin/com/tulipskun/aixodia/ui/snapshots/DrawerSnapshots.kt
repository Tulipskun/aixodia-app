package com.tulipskun.aixodia.ui.snapshots

import app.cash.paparazzi.DeviceConfig
import app.cash.paparazzi.Paparazzi
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.tulipskun.aixodia.data.remote.TermState
import com.tulipskun.aixodia.ui.terminal.TerminalSidebar
import com.tulipskun.aixodia.ui.theme.AIxodiaTheme
import org.junit.Rule
import org.junit.Test

/**
 * The drawers, drawn rather than assumed.
 *
 * A drawer that compiles is not a drawer a thumb can use: the terminal's old
 * sheet had no dismiss control and one unlabelled block of rows, and only a
 * picture shows whether the header, the section labels and the 48dp rows
 * actually landed. Each case here is a state the user lands in.
 */
class DrawerSnapshots {
    @get:Rule
    val paparazzi = Paparazzi(
        deviceConfig = DeviceConfig.PIXEL_5,
    )

    @Composable
    private fun Sidebar(shells: List<String>) {
        AIxodiaTheme {
            Modifier.size(360.dp, 720.dp)
            TerminalSidebar(
                sessions = shells,
                pids = mapOf("t-1" to 4242, "t-2" to 4343),
                activeSessionId = "t-1",
                status = "/bin/bash  /root  pid 4242",
                state = TermState.OPEN,
                title = "vim aixodia-screen/src/server.rs",
                onRestart = {},
                onCloseSession = {},
                onPickSession = {},
                onLeave = {},
                onDismiss = {},
            )
        }
    }

    @Test
    fun terminalSidebar() = paparazzi.snapshot { Sidebar(listOf("t-1", "t-2")) }

    @Test
    fun terminalSidebarWithNoShells() = paparazzi.snapshot { Sidebar(emptyList()) }
}

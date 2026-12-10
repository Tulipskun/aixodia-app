package com.tulipskun.aixodia.ui.snapshots

import app.cash.paparazzi.Paparazzi
import com.tulipskun.aixodia.data.remote.ConnState
import com.tulipskun.aixodia.ui.display.ConnectionDot
import com.tulipskun.aixodia.ui.login.LoginScreen
import com.tulipskun.aixodia.ui.theme.AIxodiaTheme
import org.junit.Rule
import org.junit.Test

/** Visual checks on the JVM: each snapshot is a PNG under app/src/test/snapshots. */
class ScreenSnapshots {
    @get:Rule
    val paparazzi = Paparazzi()

    @Test
    fun loginScreen() = paparazzi.snapshot {
        AIxodiaTheme { LoginScreen(onSignedIn = { }) }
    }

    @Test
    fun connectionDotOnline() = paparazzi.snapshot { AIxodiaTheme { ConnectionDot(ConnState.ONLINE) } }
}

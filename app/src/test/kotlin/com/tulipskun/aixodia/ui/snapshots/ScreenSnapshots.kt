package com.tulipskun.aixodia.ui.snapshots

import app.cash.paparazzi.Paparazzi
import com.tulipskun.aixodia.data.remote.ConnState
import com.tulipskun.aixodia.ui.display.ConnDot
import com.tulipskun.aixodia.ui.display.SetupNeeded
import com.tulipskun.aixodia.ui.theme.AIxodiaTheme
import org.junit.Rule
import org.junit.Test

/** Visual checks on the JVM: each snapshot is a PNG under app/src/test/snapshots. */
class ScreenSnapshots {
    @get:Rule
    val paparazzi = Paparazzi()

    @Test
    fun setupNeeded() = paparazzi.snapshot {
        AIxodiaTheme { SetupNeeded(onSignedIn = { }) }
    }

    @Test
    fun connDotOnline() = paparazzi.snapshot { AIxodiaTheme { ConnDot(ConnState.ONLINE) } }
}

package com.tulipskun.aixodia.ui.snapshots

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.unit.dp
import app.cash.paparazzi.Paparazzi
import com.tulipskun.aixodia.R
import org.junit.Rule
import org.junit.Test

/** The launcher icon as it ships: background colour plus foreground PNG. */
class LauncherIconSnapshots {
    @get:Rule
    val paparazzi = Paparazzi()

    @Test
    fun launcherMark() = launcher(round = false)

    @Test
    fun launcherRoundMark() = launcher(round = true)

    @Test
    fun launcherMonochrome() = paparazzi.snapshot {
        Box(Modifier.requiredSize(108.dp).background(Color(0xFF0B132B))) {
            Image(painterResource(R.drawable.ic_launcher_monochrome), null, Modifier.fillMaxSize(), contentScale = ContentScale.FillBounds)
        }
    }

    private fun launcher(round: Boolean) = paparazzi.snapshot {
        Box(
            Modifier.requiredSize(108.dp)
                .then(if (round) Modifier.clip(CircleShape) else Modifier)
                .background(Color(0xFF0B132B)),
        ) {
            Image(painterResource(R.drawable.ic_launcher_foreground), null, Modifier.fillMaxSize(), contentScale = ContentScale.FillBounds)
        }
    }
}

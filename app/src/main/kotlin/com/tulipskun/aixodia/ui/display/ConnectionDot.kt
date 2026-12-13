package com.tulipskun.aixodia.ui.display

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import com.tulipskun.aixodia.R
import com.tulipskun.aixodia.data.remote.ConnState
import com.tulipskun.aixodia.ui.theme.aixodia

/**
 * The connection state: a coloured dot with the state's own word beside it.
 *
 * The dot alone was the whole signal, and red against green is exactly the pair
 * a red-green colourblind reader cannot separate — and the header is where the
 * app says whether it can reach the machine. The word is small and quiet; it
 * carries the meaning, and the colour only reinforces it.
 */
@Composable
fun ConnectionDot(c: ConnState) {
    // Green / amber / red, the colours a status dot is expected to wear. The
    // scheme's primary was blue, which reads as "selected", not "connected".
    val (label, color) = when (c) {
        ConnState.ONLINE -> stringResource(R.string.online) to MaterialTheme.aixodia.online
        ConnState.CONNECTING -> stringResource(R.string.connecting) to MaterialTheme.aixodia.connecting
        ConnState.OFFLINE -> stringResource(R.string.offline) to MaterialTheme.aixodia.offline
        // Refusing the token is a red link too; the word is what separates it
        // from a daemon that is simply not there.
        ConnState.AUTH_FAILED -> stringResource(R.string.unauthorised) to MaterialTheme.aixodia.offline
        ConnState.OCCUPIED -> stringResource(R.string.occupied) to MaterialTheme.aixodia.connecting
    }
    Row(
        verticalAlignment = Alignment.CenterVertically,
        modifier = Modifier.padding(horizontal = 6.dp),
    ) {
        Box(
            Modifier
                .size(10.dp)
                .clip(CircleShape)
                .background(color),
        )
        Text(
            label,
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(start = 5.dp),
        )
    }
}

package com.tulipskun.aixodia.ui.display

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.tulipskun.aixodia.ui.theme.Space
import com.tulipskun.aixodia.ui.theme.aixodia

@Composable
internal fun ScreenHeader(
    title: String,
    meta: String,
    modifier: Modifier = Modifier,
    highlightMeta: Boolean = false,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .padding(top = Space.s1, bottom = Space.s2),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            text = title,
            style = MaterialTheme.typography.headlineSmall,
            fontWeight = FontWeight.SemiBold,
            color = MaterialTheme.colorScheme.onSurface,
        )
        val badgeBg = if (highlightMeta) {
            MaterialTheme.aixodia.online.copy(alpha = 0.14f)
        } else {
            MaterialTheme.colorScheme.surfaceContainerHigh
        }
        val badgeFg = if (highlightMeta) {
            MaterialTheme.aixodia.online
        } else {
            MaterialTheme.colorScheme.onSurfaceVariant
        }
        val badgeBorder = if (highlightMeta) {
            BorderStroke(0.5.dp, MaterialTheme.aixodia.online.copy(alpha = 0.30f))
        } else {
            null
        }
        Surface(
            color = badgeBg,
            contentColor = badgeFg,
            shape = CircleShape,
            border = badgeBorder,
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (highlightMeta) {
                    Box(
                        modifier = Modifier
                            .size(6.dp)
                            .clip(CircleShape)
                            .background(MaterialTheme.aixodia.online),
                    )
                }
                Text(
                    text = meta,
                    style = MaterialTheme.typography.labelMedium,
                    fontWeight = FontWeight.Medium,
                    color = badgeFg,
                )
            }
        }
    }
}

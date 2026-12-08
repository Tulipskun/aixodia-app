package com.tulipskun.aixodia.ui.display

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.tulipskun.aixodia.R
import com.tulipskun.aixodia.ui.theme.aixodia

/**
 * The bar, as the console draws it.
 *
 * 68 tall, a menu button on the left that is a 44 square with a hairline around
 * it, the lockup in the middle, and one control on the right. The screen's own
 * title is not here: on the console a bar carries the product and the screen
 * underneath carries the title, so a thread reads the same way on both.
 *
 * The status-bar inset wraps the whole bar: ground and hairline start below the
 * system bar, not under it. The Scaffold's content insets are zero and each bar
 * handles its own, so the thread is inset once — here, around the bar.
 */
@Composable
fun ConsoleBar(
    onMenu: () -> Unit,
    menuLabel: String,
    onAction: () -> Unit,
    actionLabel: String,
    actionIcon: ImageVector = Icons.Default.Refresh,
) {
    Row(
        Modifier
            .fillMaxWidth()
            // Outside the height, so the inset moves the bar itself down. Inside
            // it only moved the buttons down and left the ground and border drawn
            // up under the transparent status bar.
            .statusBarsPadding()
            .height(68.dp)
            .background(MaterialTheme.colorScheme.background)
            .border(width = 1.dp, color = MaterialTheme.aixodia.line)
            .padding(horizontal = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        BarButton(Icons.Default.Menu, menuLabel, onMenu)
        Row(
            Modifier.weight(1f),
            horizontalArrangement = Arrangement.Center,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Image(
                painter = painterResource(R.drawable.aixodia_mark),
                contentDescription = null,
                modifier = Modifier.size(22.dp),
            )
            Spacer(Modifier.size(8.dp))
            Text(
                "AIxodia",
                style = MaterialTheme.typography.headlineSmall,
                letterSpacing = 0.2.sp,
                color = MaterialTheme.colorScheme.onSurface,
            )
        }
        BarButton(actionIcon, actionLabel, onAction)
    }
}

/** A bar's control: 44 square, a step above the page, with a hairline of its own. */
@Composable
private fun BarButton(icon: androidx.compose.ui.graphics.vector.ImageVector, label: String, onClick: () -> Unit) {
    Box(
        Modifier
            .size(44.dp)
            .clip(MaterialTheme.shapes.medium)
            .background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .border(1.dp, MaterialTheme.aixodia.line, MaterialTheme.shapes.medium)
            .clickable(onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            icon,
            contentDescription = null,
            modifier = Modifier.size(18.dp),
            tint = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/**
 * What the screen is, said once above it: the title on the left edge and one
 * reading on the right, the way the console heads a list.
 */
@Composable
fun ScreenHead(title: String, meta: String) {
    Row(
        Modifier
            .fillMaxWidth()
            .padding(start = 4.dp, end = 4.dp, top = 8.dp, bottom = 4.dp),
        verticalAlignment = Alignment.Bottom,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(
            title,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            style = MaterialTheme.typography.headlineSmall,
            color = MaterialTheme.colorScheme.onSurface,
        )
        if (meta.isNotBlank()) {
            Text(
                meta,
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                fontFamily = androidx.compose.ui.text.font.FontFamily.Monospace,
            )
        }
    }
}

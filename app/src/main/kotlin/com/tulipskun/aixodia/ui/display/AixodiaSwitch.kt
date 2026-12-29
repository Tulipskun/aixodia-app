package com.tulipskun.aixodia.ui.display

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import com.tulipskun.aixodia.ui.theme.aixodia
import kotlin.math.roundToInt

/**
 * The app's switch: a filled rounded track with a large rounded-square thumb,
 * in the console palette — the accent when on, the raised grey when off, and
 * the ink white thumb in both states. Material's switch is a thin outline
 * with a small round thumb, which read as a different product's control.
 *
 * Proportions follow the reference ยูตะ picked: the thumb is most of the
 * track's height and nearly square, sitting a small inset from the edge.
 */
@Composable
fun AixodiaSwitch(
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    contentDescription: String? = null,
) {
    val scheme = MaterialTheme.colorScheme
    val trackColor by animateColorAsState(
        targetValue = if (checked) scheme.primary else scheme.surfaceContainerHighest,
        animationSpec = tween(durationMillis = 180),
        label = "switchTrack",
    )
    val borderColor by animateColorAsState(
        targetValue = if (checked) Color.Transparent else MaterialTheme.aixodia.lineStrong,
        animationSpec = tween(durationMillis = 180),
        label = "switchBorder",
    )
    // 0 = off (thumb at the start edge), 1 = on (thumb at the end edge).
    val fraction by animateFloatAsState(
        targetValue = if (checked) 1f else 0f,
        animationSpec = spring(dampingRatio = 0.85f, stiffness = 420f),
        label = "switchThumb",
    )

    Box(
        modifier = modifier
            // A 48dp touch target around a 34dp track: the control is compact
            // to look at, not to hit.
            .size(width = 56.dp, height = 48.dp)
            .alpha(if (enabled) 1f else 0.38f)
            .semantics {
                if (contentDescription != null) this.contentDescription = contentDescription
            }
            .toggleable(
                value = checked,
                enabled = enabled,
                role = Role.Switch,
                onValueChange = onCheckedChange,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .size(width = TrackWidth, height = TrackHeight)
                .clip(RoundedCornerShape(TrackRadius))
                .background(trackColor)
                .border(width = 1.dp, color = borderColor, shape = RoundedCornerShape(TrackRadius)),
        ) {
            Box(
                modifier = Modifier
                    .align(Alignment.CenterStart)
                    .offset {
                        val travel = (TrackWidth - ThumbSize - ThumbInset * 2).toPx()
                        IntOffset(
                            x = (ThumbInset.toPx() + travel * fraction).roundToInt(),
                            y = 0,
                        )
                    }
                    .size(ThumbSize)
                    .clip(RoundedCornerShape(ThumbRadius))
                    .background(scheme.inverseSurface),
            )
        }
    }
}

private val TrackWidth = 52.dp
private val TrackHeight = 34.dp
private val TrackRadius = 10.dp
private val ThumbSize = 26.dp
private val ThumbRadius = 8.dp
private val ThumbInset = 4.dp

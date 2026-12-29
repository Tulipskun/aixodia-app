package com.tulipskun.aixodia.ui.display

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import com.tulipskun.aixodia.ui.theme.aixodia
import kotlinx.coroutines.launch
import kotlin.math.roundToInt

/**
 * The app's switch: a filled rounded track with a large rounded-square thumb,
 * in the console palette — the accent when on, the raised grey when off, and
 * the ink white thumb in both states. Material's switch is a thin outline
 * with a small round thumb, which read as a different product's control.
 *
 * Proportions follow the reference ยูตะ picked: the thumb is most of the
 * track's height and nearly square, sitting a small inset from the edge.
 *
 * Material 3 switch behaviour: a 52x32dp track in a 48dp target, and the
 * thumb visibly slides across the track on every toggle (260ms,
 * FastOutSlowIn) instead of snapping. It can also be dragged; releasing
 * past halfway commits. A tap slides immediately, before the store's write
 * round-trips back through [checked], so the slide is never gated on disk.
 *
 * With a null [onCheckedChange] this is the visual only — no touch target,
 * no ripple, no semantics — for a settings row that is itself the toggle
 * control and paints the bounded ripple over its full rectangle, the way
 * a Material list item with a trailing switch works. Standalone, it also
 * paints no ripple of its own: the small circular state layer is exactly
 * what read as a stray highlight dot.
 */
@Composable
fun AixodiaSwitch(
    checked: Boolean,
    onCheckedChange: ((Boolean) -> Unit)?,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    contentDescription: String? = null,
) {
    val scheme = MaterialTheme.colorScheme
    val scope = rememberCoroutineScope()
    val density = LocalDensity.current
    val travelPx = with(density) { (TrackWidth - ThumbSize - ThumbInset * 2).toPx() }

    // 0 = off (thumb at the start edge), 1 = on (thumb at the end edge).
    val fraction = remember { Animatable(if (checked) 1f else 0f) }
    var dragging by remember { mutableStateOf(false) }
    // The value the finger or tap last committed, until [checked] confirms
    // it. Without this the effect below would see the stale [checked] after
    // a drag and slide the thumb back to where it started.
    var pending by remember { mutableStateOf<Boolean?>(null) }

    LaunchedEffect(checked) {
        if (pending == checked) pending = null
        if (!dragging && pending == null) {
            fraction.animateTo(switchSlideTarget(checked), ThumbSlide)
        }
    }

    fun commit(on: Boolean) {
        pending = on
        scope.launch { fraction.animateTo(switchSlideTarget(on), ThumbSlide) }
        if (on != checked) onCheckedChange?.invoke(on)
    }

    val shownOn = pending ?: checked
    val trackColor by animateColorAsState(
        targetValue = if (shownOn) scheme.primary else scheme.surfaceContainerHighest,
        animationSpec = tween(durationMillis = 180),
        label = "switchTrack",
    )
    val borderColor by animateColorAsState(
        targetValue = if (shownOn) Color.Transparent else MaterialTheme.aixodia.lineStrong,
        animationSpec = tween(durationMillis = 180),
        label = "switchBorder",
    )

    Box(
        modifier = modifier
            // A 48dp touch target around a 34dp track: the control is compact
            // to look at, not to hit.
            .size(width = 56.dp, height = 48.dp)
            .alpha(if (enabled) 1f else 0.38f)
            .let { base ->
                if (onCheckedChange == null) {
                    base
                } else {
                    base
                        .semantics {
                            if (contentDescription != null) {
                                this.contentDescription = contentDescription
                            }
                        }
                        .toggleable(
                            value = checked,
                            enabled = enabled,
                            role = Role.Switch,
                            // No indication: a switch paints no small
                            // circular ripple of its own.
                            indication = null,
                            interactionSource = null,
                            onValueChange = { commit(it) },
                        )
                        .draggable(
                            orientation = Orientation.Horizontal,
                            enabled = enabled,
                            state = rememberDraggableState { delta ->
                                scope.launch {
                                    fraction.snapTo(
                                        (fraction.value + delta / travelPx).coerceIn(0f, 1f),
                                    )
                                }
                            },
                            onDragStarted = { dragging = true },
                            onDragStopped = {
                                dragging = false
                                commit(switchCommitTarget(fraction.value))
                            },
                        )
                }
            },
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
                        IntOffset(
                            x = (ThumbInset.toPx() + travelPx * fraction.value).roundToInt(),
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

internal const val SwitchSlideMillis = 260
private val ThumbSlide = tween<Float>(
    durationMillis = SwitchSlideMillis,
    easing = FastOutSlowInEasing,
)
private val TrackWidth = 52.dp
private val TrackHeight = 32.dp
private val TrackRadius = 10.dp
private val ThumbSize = 26.dp
private val ThumbRadius = 8.dp
private val ThumbInset = 3.dp

/** Where the thumb slides to: 1 is the on edge, 0 the off edge. */
internal fun switchSlideTarget(checked: Boolean): Float = if (checked) 1f else 0f

/** Where a released drag lands: past halfway is on, anything else is off. */
internal fun switchCommitTarget(fraction: Float): Boolean = fraction > 0.5f

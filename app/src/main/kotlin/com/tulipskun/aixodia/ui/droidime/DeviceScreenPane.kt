package com.tulipskun.aixodia.ui.droidime

import android.graphics.BitmapFactory
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import com.tulipskun.aixodia.DeviceEntry
import com.tulipskun.aixodia.data.remote.DeviceDirectory
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * How long to wait before opening the stream again after it ends.
 *
 * A stream that ends is normal — the phone changed network, the tunnel hopped
 * edges — and the pane should be back within about a second of it. This is the
 * only pause in the pane: the frames themselves arrive at whatever rate the
 * phone can take them.
 */
private const val RECONNECT_MS = 1_000L

/**
 * How long a swipe is allowed to take on the phone. A flick is short; a slow
 * deliberate drag is longer, and both are bounded here so a finger that rests at
 * the end of its drag does not hold the phone's touch down for a second.
 */
private const val SWIPE_MIN_MS = 100
private const val SWIPE_MAX_MS = 1_000

/**
 * A DroidIME device's screen, drawn from the stream its own server pushes.
 *
 * Two verbs, one picture: "View screen" opens it read-only and "Control screen"
 * opens it tappable. A tap is spoken in the device's own pixels — the picture is
 * smaller than the screen it came from, and it is fitted into this pane's shape
 * with bars — so the mapping lives in [DevicePoint] where a test can pin it. A
 * tap on the bars is not sent anywhere, because that is not a place on the phone.
 */
/**
 * The pane's two gestures, on the picture.
 *
 * A tap is one place on the phone; a drag is a path, and a phone scrolls by being
 * swiped rather than by any key this app can press — a pane that only taps can
 * open a list and never move it. They live in two pointer handlers so Compose can
 * let the travel of a finger decide between them: a quick touch that does not move
 * is a tap, and travel past the touch slop is taken by the drag handler, which
 * consumes it, so one gesture never becomes both.
 */
private fun Modifier.touching(
    device: DeviceEntry,
    devices: DeviceDirectory,
    drawn: android.graphics.Bitmap,
    box: IntSize,
    deviceSize: Pair<Int, Int>?,
    scope: CoroutineScope,
): Modifier = this
    .pointerInput(drawn, box, deviceSize) {
        detectTapGestures { at ->
            val size = deviceSize ?: return@detectTapGestures
            val spot = DevicePoint.tap(
                x = at.x,
                y = at.y,
                boxWidth = box.width.toFloat(),
                boxHeight = box.height.toFloat(),
                pictureWidth = drawn.width,
                pictureHeight = drawn.height,
                deviceWidth = size.first,
                deviceHeight = size.second,
            ) ?: return@detectTapGestures
            scope.launch { devices.tap(device.id, spot.x, spot.y) }
        }
    }
    .pointerInput(drawn, box, deviceSize) {
        var from: Offset? = null
        var to: Offset? = null
        var startedAt = 0L
        detectDragGestures(
            onDragStart = { at ->
                from = at
                to = at
                startedAt = System.currentTimeMillis()
            },
            onDrag = { change, _ ->
                change.consume()
                to = change.position
            },
            onDragEnd = {
                val start = from
                val end = to
                from = null
                to = null
                val size = deviceSize
                if (start == null || end == null || size == null) return@detectDragGestures
                val first = DevicePoint.tap(
                    x = start.x, y = start.y,
                    boxWidth = box.width.toFloat(), boxHeight = box.height.toFloat(),
                    pictureWidth = drawn.width, pictureHeight = drawn.height,
                    deviceWidth = size.first, deviceHeight = size.second,
                ) ?: return@detectDragGestures
                val last = DevicePoint.drag(
                    x = end.x, y = end.y,
                    boxWidth = box.width.toFloat(), boxHeight = box.height.toFloat(),
                    pictureWidth = drawn.width, pictureHeight = drawn.height,
                    deviceWidth = size.first, deviceHeight = size.second,
                ) ?: return@detectDragGestures
                if (first == last) return@detectDragGestures
                val took = (System.currentTimeMillis() - startedAt).toInt()
                    .coerceIn(SWIPE_MIN_MS, SWIPE_MAX_MS)
                scope.launch { devices.swipe(device.id, first.x, first.y, last.x, last.y, took) }
            },
            onDragCancel = {
                from = null
                to = null
            },
        )
    }

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun DeviceScreenPane(
    devices: DeviceDirectory,
    device: DeviceEntry,
    control: Boolean,
    onClose: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    var picture by remember { mutableStateOf<android.graphics.Bitmap?>(null) }
    var deviceSize by remember { mutableStateOf<Pair<Int, Int>?>(null) }
    var box by remember { mutableStateOf(IntSize.Zero) }
    var failure by remember { mutableStateOf("") }
    var watching by remember { mutableStateOf(true) }

    // The size a tap is spoken in, asked once: a phone does not change its screen
    // size while it is being watched, and asking every frame would double the
    // round trips for a number that never moves.
    LaunchedEffect(device.id) {
        deviceSize = devices.screenSize(device.id)
    }

    // The screen arrives as a stream the phone pushes, not as a picture this app
    // asks for: a screenshot per request costs a round trip per frame, and a pane
    // built out of those shows still pictures with a lag on each one.
    LaunchedEffect(device.id, watching) {
        while (watching) {
            val streamed = devices.stream(device.id) { bytes ->
                val decoded = BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
                if (decoded != null) {
                    picture = decoded
                    failure = ""
                }
            }
            if (!streamed) {
                failure = "The phone did not answer. Its MCP server may be down, or the tunnel with it."
            }
            if (watching) delay(RECONNECT_MS)
        }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(device.displayName) },
                navigationIcon = {
                    IconButton(onClick = {
                        watching = false
                        onClose()
                    }) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back")
                    }
                },
            )
        },
    ) { pad ->
        Column(Modifier.fillMaxSize().padding(pad)) {
            Box(
                Modifier
                    .weight(1f)
                    .fillMaxWidth()
                    .background(androidx.compose.ui.graphics.Color.Black)
                    .onSizeChanged { box = it },
            ) {
                val drawn = picture
                if (drawn == null) {
                    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                        CircularProgressIndicator(Modifier.size(28.dp))
                    }
                } else {
                    Image(
                        bitmap = drawn.asImageBitmap(),
                        contentDescription = "The screen of ${device.displayName}",
                        modifier = Modifier
                            .fillMaxSize()
                            .then(if (control) Modifier.touching(device, devices, drawn, box, deviceSize, scope) else Modifier),
                        contentScale = ContentScale.Fit,
                    )
                }
            }
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    when {
                        failure.isNotBlank() -> failure
                        control -> "Tap to touch, drag to scroll."
                        else -> "Watching. Open \"Control screen\" to touch it."
                    },
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
}

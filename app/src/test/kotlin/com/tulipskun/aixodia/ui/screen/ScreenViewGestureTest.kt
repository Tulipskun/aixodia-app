package com.tulipskun.aixodia.ui.screen

import android.view.MotionEvent
import android.view.MotionEvent.ACTION_CANCEL
import android.view.MotionEvent.ACTION_DOWN
import android.view.MotionEvent.ACTION_MOVE
import android.view.MotionEvent.ACTION_POINTER_DOWN
import android.view.MotionEvent.ACTION_POINTER_INDEX_SHIFT
import android.view.MotionEvent.ACTION_POINTER_UP
import android.view.MotionEvent.ACTION_UP
import android.view.ViewConfiguration
import app.cash.paparazzi.Paparazzi
import com.tulipskun.aixodia.data.remote.ScreenSocket
import com.tulipskun.aixodia.data.remote.ScrollAxis
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.mockito.kotlin.inOrder
import org.mockito.kotlin.mock
import org.mockito.kotlin.mockingDetails
import org.mockito.kotlin.verify
import org.mockito.kotlin.verifyNoInteractions

class ScreenViewGestureTest {
    @get:Rule
    val paparazzi = Paparazzi()

    private val socket = mock<ScreenSocket>()
    private lateinit var surface: ScreenSurface
    private lateinit var view: ScreenView
    private val start = 1000L
    private var downTime = start
    private val afterHold get() = start + ViewConfiguration.getLongPressTimeout() + 1L
    private val touchSlop get() = ViewConfiguration.get(view.context).scaledTouchSlop.toFloat()
    private val dragX get() = 120f + touchSlop + 20f

    @Before
    fun setUp() {
        surface = ScreenSurface().apply {
            sizeTo(640, 480)
            cursorTo(320 to 180)
        }
        view = ScreenView(paparazzi.context).apply {
            attach(socket, surface)
            layout(0, 0, 640, 480)
        }
    }

    @Test
    fun stationaryHoldDragsFromTheArrowAndReleasesAtTheLastMove() {
        touch(ACTION_DOWN, start, 120f to 100f)
        touch(ACTION_MOVE, afterHold - 30, 120f + touchSlop / 3f to 100f)
        touch(ACTION_MOVE, afterHold, 120f to 100f)
        verifyNoInteractions(socket)

        touch(ACTION_MOVE, afterHold + 20, dragX to 100f)
        touch(ACTION_MOVE, afterHold + 30, dragX + 20f to 100f)
        // A real final displacement may arrive with the lift itself.
        val beforeLift = cursorX()
        touch(ACTION_UP, afterHold + 31, dragX + 35f to 100f)
        val end = cursorX()
        assertTrue(end > beforeLift)
        inOrder(socket) {
            verify(socket).down(320, 180, "left")
            verify(socket).move(end, 180)
            verify(socket).up(end, 180, "left")
        }
        assertEquals("down", commands().first())
        assertEquals("up", commands().last())
        assertTrue(commands().drop(1).dropLast(1).all { it == "move" })
    }

    @Test
    fun movementBatchedBeforeTheHoldDeadlineRemainsPointerOnly() {
        touch(ACTION_DOWN, start, 120f to 100f)
        dispatch(MotionEvent.obtain(start, afterHold - 2, ACTION_MOVE, dragX, 100f, 0).apply {
            addBatch(afterHold + 20, dragX + 25f, 100f, 1f, 1f, 0)
        })
        // Pausing after moving does not re-arm the hold.
        touch(ACTION_MOVE, afterHold + 800, dragX + 25f to 100f)
        touch(ACTION_MOVE, afterHold + 820, dragX + 65f to 100f)
        touch(ACTION_UP, afterHold + 840, dragX + 65f to 100f)

        assertTrue(cursorX() > 320)
        assertTrue(commands().isNotEmpty() && commands().all { it == "move" })
    }

    @Test
    fun cancellationReleasesAtTheLocalArrowEvenWithAnOldCursorFrame() {
        touch(ACTION_DOWN, start, 120f to 100f)
        touch(ACTION_MOVE, afterHold, dragX to 100f)
        val end = cursorX()
        surface.cursorTo(2 to 3)
        touch(ACTION_CANCEL, afterHold + 10, 400f to 200f)
        touch(ACTION_UP, afterHold + 20, 400f to 200f)

        inOrder(socket) {
            verify(socket).down(320, 180, "left")
            verify(socket).move(end, 180)
            verify(socket).up(end, 180, "left")
        }
        assertEquals(listOf("down", "move", "up"), commands())
    }

    @Test
    fun secondFingerReleasesTheDragAndCanScrollThroughSpacingJitter() {
        touch(ACTION_DOWN, start, 120f to 100f)
        touch(ACTION_MOVE, afterHold, dragX to 100f)
        val end = cursorX()
        val first = dragX to 100f
        val second = (dragX + 200f) to 100f
        touch(ACTION_POINTER_DOWN, afterHold + 10, first, second, index = 1)
        touch(ACTION_MOVE, afterHold + 20, dragX to 101f, (dragX + 201f) to 101f)
        touch(ACTION_MOVE, afterHold + 30, dragX to 130f, (dragX + 201f) to 130f)
        touch(ACTION_POINTER_UP, afterHold + 40, dragX to 130f, (dragX + 201f) to 130f)
        touch(ACTION_MOVE, afterHold + 50, (dragX + 220f) to 180f)
        touch(ACTION_UP, afterHold + 60, (dragX + 220f) to 180f)

        inOrder(socket) {
            verify(socket).down(320, 180, "left")
            verify(socket).move(end, 180)
            verify(socket).up(end, 180, "left")
            verify(socket).wheel(end, 180, 1, ScrollAxis.VERTICAL)
        }
        assertEquals(listOf("down", "move", "up", "wheel"), commands())
    }

    @Test
    fun aPinchThatReturnsToFitDoesNotTurnIntoAScroll() {
        touch(ACTION_DOWN, start, 200f to 100f)
        touch(ACTION_POINTER_DOWN, start + 10, 200f to 100f, 400f to 100f, index = 1)
        touch(ACTION_MOVE, start + 20, 140f to 100f, 460f to 100f)
        touch(ACTION_MOVE, start + 30, 200f to 180f, 400f to 180f)
        touch(ACTION_POINTER_UP, start + 40, 200f to 180f, 400f to 180f, index = 1)
        touch(ACTION_UP, start + 50, 200f to 180f)

        verify(socket).move(320, 240)
        assertEquals(listOf("move"), commands())
    }

    @Test
    fun quickTapsClickTwiceAndDoNotLeaveTheLeftButtonHeld() {
        touch(ACTION_DOWN, start, 120f to 100f)
        touch(ACTION_UP, start + 40, (120f + touchSlop / 4f) to 100f)
        touch(ACTION_DOWN, start + 100, 120f to 100f)
        touch(ACTION_UP, start + 140, 120f to 100f)

        inOrder(socket) {
            repeat(2) {
                verify(socket).down(320, 180, "left")
                verify(socket).up(320, 180, "left")
            }
        }
        assertEquals(listOf("down", "up", "down", "up"), commands())
    }

    @Test
    fun fingersThatLandAndLiftTogetherKeepTheirTapButtons() {
        touch(ACTION_DOWN, start, 120f to 100f)
        touch(ACTION_POINTER_DOWN, start + 10, 120f to 100f, 220f to 100f, index = 1)
        touch(ACTION_POINTER_UP, start + 20, 120f to 100f, 220f to 100f, index = 1)
        touch(ACTION_UP, start + 30, 120f to 100f)
        touch(ACTION_DOWN, start + 100, 120f to 100f)
        touch(ACTION_POINTER_DOWN, start + 110, 120f to 100f, 220f to 100f, index = 1)
        touch(ACTION_POINTER_DOWN, start + 120, 120f to 100f, 220f to 100f, 320f to 100f, index = 2)
        touch(ACTION_POINTER_UP, start + 130, 120f to 100f, 220f to 100f, 320f to 100f, index = 2)
        touch(ACTION_POINTER_UP, start + 140, 120f to 100f, 220f to 100f, index = 1)
        touch(ACTION_UP, start + 150, 120f to 100f)

        inOrder(socket) {
            verify(socket).down(320, 180, "right")
            verify(socket).up(320, 180, "right")
            verify(socket).down(320, 180, "middle")
            verify(socket).up(320, 180, "middle")
        }
        assertEquals(listOf("down", "up", "down", "up"), commands())
    }

    @Test
    fun aDirectTapReleasesWhereItPressedDespiteLiftJitter() {
        view.inputMode = InputMode.DIRECT
        touch(ACTION_DOWN, start, 120f to 100f)
        verify(socket).down(120, 100, "left")
        touch(ACTION_UP, start + 60, (120f + touchSlop / 3f) to 100f)
        verify(socket).up(120, 100, "left")
        assertEquals(listOf("down", "up"), commands())
    }

    private fun cursorX(): Int = requireNotNull(surface.cursor).first

    private fun commands(): List<String> = mockingDetails(socket).invocations.map { it.method.name }

    private fun touch(action: Int, time: Long, vararg points: Pair<Float, Float>, index: Int = 0) {
        if (action == ACTION_DOWN) downTime = time
        val pointers = Array(points.size) { id ->
            MotionEvent.PointerProperties().apply {
                this.id = id
                toolType = MotionEvent.TOOL_TYPE_FINGER
            }
        }
        val coords = Array(points.size) { i ->
            MotionEvent.PointerCoords().apply {
                x = points[i].first
                y = points[i].second
                pressure = 1f
                size = 1f
            }
        }
        dispatch(MotionEvent.obtain(
            downTime, time, action or (index shl ACTION_POINTER_INDEX_SHIFT), points.size,
            pointers, coords, 0, 0, 1f, 1f, 0, 0, 0, 0,
        ))
    }

    private fun dispatch(event: MotionEvent) {
        try {
            assertTrue(view.onTouchEvent(event))
        } finally {
            event.recycle()
        }
    }
}

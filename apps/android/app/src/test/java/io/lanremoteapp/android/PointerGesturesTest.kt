package io.lanremoteapp.android

import org.junit.Assert.*
import org.junit.Test

class PointerGesturesTest {
    private data class Input(val position: Pixel, val button: Int, val pressed: Boolean)
    private val size = Dimensions(800, 600)
    private val base = Viewport(size, size)
    private val point = Pixel(300f, 300f)
    private val other = Pixel(500f, 300f)
    private val pair = listOf(point, other)
    private val events = mutableListOf<Input>()
    private val starts = mutableListOf<Pixel>()
    private var stops = 0
    private var transform = ZoomState()
    private val pointer = PointerGestures(8f, 10f, 60f, 300L, { p, b, pressed ->
        events.add(Input(p, b, pressed))
    }, { starts.add(it) }, { stops++ })

    private fun bind(mode: GestureMode = GestureMode.SCROLL, area: Viewport? = base, reset: Boolean = false) =
        pointer.update(area, mode, 1f, reset) { transform = it }

    private fun up(at: Pixel = point, time: Long = 80L, short: Boolean = true, velocity: Pixel? = null): TapAction {
        val action = pointer.up(at, time, short, velocity)
        // Same accessibility path as RemoteInputView.performClick.
        if (action == TapAction.PRIMARY) pointer.primaryClick()
        return action
    }

    private fun click(at: Pixel, button: Int) = listOf(Input(at, button, true), Input(at, button, false))

    private fun fling() {
        pointer.down(point, 1)
        val finger = Pixel(300f, 280f)
        pointer.move(finger)
        up(finger, velocity = Pixel(0f, -1200f))
        assertTrue(pointer.flinging)
    }

    @Test fun legacyChoiceSurvivesUntilAThreeModePreferenceIsSaved() {
        assertEquals(GestureMode.DIRECT, GestureMode.saved(null, true))
        assertEquals(GestureMode.TRACKPAD, GestureMode.saved(null, false))
        assertEquals(GestureMode.TRACKPAD, GestureMode.saved("UNKNOWN", false))
        GestureMode.entries.forEach { assertEquals(it, GestureMode.saved(it.name, true)) }
    }

    @Test fun scrollTapsAndDoubleTapsUseTheTappedPixelAndNeverStartADrag() {
        bind()
        assertNull(pointer.marker())
        assertTrue(pointer.down(point, 0))
        assertTrue(events.isEmpty())
        assertEquals(TapAction.PRIMARY, up())
        val nearby = Pixel(305f, 305f)
        pointer.down(nearby, 150)
        assertEquals(click(point, 1), events)
        assertEquals(TapAction.PRIMARY, up(nearby, 200))
        assertEquals(click(point, 1) + click(point, 1), events)
        assertTrue(starts.isEmpty())
    }

    @Test fun continuousWheelAccumulatesSubStepsAndMovesInAllFourDirectionsAtTheTouchOrigin() {
        bind()
        pointer.down(point, 0)
        pointer.move(Pixel(300f, 291f))
        assertTrue(events.isEmpty())
        pointer.move(Pixel(300f, 284f))
        pointer.move(Pixel(300f, 280f))
        pointer.move(Pixel(280f, 280f))
        pointer.move(Pixel(290f, 290f))
        val end = Pixel(290f, 300f)
        pointer.move(end)
        assertFalse(pointer.longPress())
        assertEquals(TapAction.NONE, up(end))
        assertEquals(listOf(5, 5, 7, 7, 4, 6, 4).flatMap { click(point, it) }, events)
        assertFalse(pointer.flinging)
    }

    @Test fun absoluteFlingPositionsAccumulateFractionalDeltasAcrossRefreshRatesAndFinishOnce() {
        for (increment in listOf(2, 4, 8)) {
            bind(reset = true)
            fling()
            assertEquals(Pixel(0f, -1200f), starts.last())
            events.clear()
            for (y in increment..40 step increment) {
                pointer.flingFrame(Pixel(y / 2f, -y.toFloat()), finished = y == 40)
            }
            assertFalse(pointer.flinging)
            pointer.flingFrame(Pixel(1000f, -1000f), false)
            assertEquals(4, events.count { it.button == 5 && it.pressed })
            assertEquals(2, events.count { it.button == 6 && it.pressed })
            assertEquals(12, events.size)
            events.clear()
        }
    }

    @Test fun touchingAFlingStopsAtDownAndSwallowsUpAndLateFramesWithoutAnyClick() {
        bind()
        fling()
        pointer.flingFrame(Pixel(0f, -20f), false)
        events.clear()
        assertFalse(pointer.down(other, 110))
        assertEquals(1, stops)
        assertFalse(pointer.flinging)
        assertFalse(pointer.longPress())
        pointer.flingFrame(Pixel(0f, -500f), false)
        pointer.move(Pixel(501f, 298f))
        assertEquals(TapAction.NONE, up(other, 165))
        assertTrue(events.isEmpty())
        assertEquals(1, starts.size)
        // Only the braking contact is consumed.
        pointer.down(other, 190)
        assertEquals(TapAction.PRIMARY, up(other, 230))
        assertEquals(click(other, 1), events)
    }

    @Test fun aBrakeCanImmediatelyBecomeANewSwipeWithoutInheritingRemainders() {
        bind()
        fling()
        pointer.flingFrame(Pixel(0f, -9f), false)
        events.clear()
        pointer.down(point, 150)
        val to = Pixel(300f, 312f)
        pointer.move(to)
        up(to, 225)
        assertEquals(click(point, 4), events)
        assertEquals(1, stops)
    }

    @Test fun holdVibratesBeforeDragAndLiftsExactlyOnceAtLastClampedPosition() {
        bind()
        pointer.down(point, 1)
        assertTrue(pointer.longPress())
        assertFalse(pointer.longPress())
        pointer.move(Pixel(304f, 302f))
        assertTrue(events.isEmpty())
        pointer.move(other)
        up(Pixel(900f, 650f), time = 900, short = false, velocity = Pixel(900f, 0f))
        val edge = Pixel(799f, 599f)
        assertEquals(listOf(Input(point, 1, true), Input(other, 0, false), Input(edge, 0, false),
            Input(edge, 1, false)), events)
        assertTrue(starts.isEmpty())
        pointer.cancel()
        assertEquals(4, events.size)
    }

    @Test fun holdWithoutDragAndTwoFingerTapOnlyRightClickOnRelease() {
        bind()
        pointer.down(point, 1)
        assertTrue(pointer.longPress())
        assertTrue(events.isEmpty())
        up(time = 750, short = false)
        assertEquals(click(point, 3), events)
        events.clear()
        pointer.down(point, 800)
        pointer.pointerDown(pair)
        assertFalse(pointer.longPress())
        pointer.pointerUp(pair, 0)
        assertTrue(events.isEmpty())
        up(other, 925)
        assertEquals(click(Pixel(400f, 300f), 3), events)
    }

    @Test fun pinchAndMagnifiedTwoFingerPanNeverSendWheelOrTapAndOneFingerStillScrolls() {
        bind()
        val spread = listOf(Pixel(200f, 300f), Pixel(600f, 300f))
        pointer.down(point, 0)
        pointer.pointerDown(pair)
        pointer.multiMove(spread)
        pointer.pointerUp(spread, 1)
        up(spread.first())
        assertEquals(ZoomState(2f), transform)
        assertFalse(bind(area = Viewport(size, size, 2f)))
        val moved = listOf(Pixel(340f, 280f), Pixel(540f, 280f))
        pointer.down(point, 100)
        pointer.pointerDown(pair)
        pointer.multiMove(moved)
        pointer.pointerUp(moved, 0)
        up(moved.last(), 190)
        assertEquals(ZoomState(2f, 40f, -20f), transform)
        assertTrue(events.isEmpty())
        pointer.down(point, 200)
        val to = Pixel(300f, 320f)
        pointer.move(to)
        up(to, 310)
        val projected = Viewport(size, size, 2f, 40f, -20f).sourceAt(point.x, point.y)!!
        assertEquals(click(projected, 4) + click(projected, 4), events)
        assertEquals(ZoomState(2f, 40f, -20f), transform)
    }

    @Test fun slowPinchWithOneStationaryFingerDoesNotStartScrollingBeforeTheZoomThreshold() {
        bind()
        pointer.down(point, 1)
        pointer.pointerDown(pair)
        for (distance in 10..200 step 10) {
            pointer.multiMove(listOf(point, Pixel(other.x + distance, other.y)))
        }
        pointer.pointerUp(listOf(point, Pixel(700f, 300f)), 1)
        up(point)
        assertEquals(2f, transform.zoom, 0f)
        assertTrue(events.isEmpty())
    }

    @Test fun threeFingerTapTogglesControlsAndThreeFingerPanCannotTurnIntoAClick() {
        val triple = pair + Pixel(400f, 200f)
        fun gesture(end: List<Pixel>): TapAction {
            pointer.down(point, 0)
            pointer.pointerDown(pair)
            pointer.pointerDown(triple)
            pointer.multiMove(end)
            pointer.pointerUp(end, 2)
            pointer.pointerUp(end.take(2), 1)
            return up(end.first())
        }
        bind(area = Viewport(size, size, 2f))
        assertEquals(TapAction.CONTROLS, gesture(triple))
        assertEquals(TapAction.NONE, gesture(triple.map { Pixel(it.x - 25f, it.y + 60f) }))
        assertEquals(2f, transform.zoom, 0f)
        assertEquals(-25f, transform.panX, 0.001f)
        assertEquals(60f, transform.panY, 0.001f)
        assertTrue(events.isEmpty())
    }

    @Test fun cancelModeChangeWindowResetAndLostSurfaceInvalidateFramesAndReleaseButtons() {
        val interrupts: List<() -> Unit> = listOf(
            { pointer.cancel() }, { bind(GestureMode.DIRECT) }, { bind(reset = true) }, { bind(area = null) },
            { bind(area = Viewport(size, Dimensions(600, 800))) },
        )
        for ((index, interrupt) in interrupts.withIndex()) {
            bind()
            fling()
            events.clear()
            interrupt()
            assertFalse(pointer.flinging)
            assertEquals(index + 1, stops)
            pointer.flingFrame(Pixel(0f, -200f), false)
            assertTrue(events.isEmpty())
            bind()
            pointer.down(point, 1)
            pointer.longPress()
            pointer.move(other)
            interrupt()
            up(other)
            pointer.cancel()
            assertEquals(listOf(Input(point, 1, true), Input(other, 0, false), Input(other, 1, false)), events)
            events.clear()
            bind()
            pointer.mouse(point, setOf(1, 3), null)
            interrupt()
            assertEquals(listOf(Input(point, 0, false), Input(point, 1, true), Input(point, 3, true),
                Input(point, 1, false), Input(point, 3, false)), events)
            events.clear()
        }
    }

    @Test fun twoFingerInterruptionLiftsDragAtItsOwnPositionAndNeverRightClicks() {
        bind()
        pointer.down(point, 1)
        pointer.longPress()
        pointer.move(other)
        val fingers = listOf(other, Pixel(700f, 300f))
        pointer.pointerDown(fingers)
        pointer.pointerUp(fingers, 1)
        up(other)
        assertEquals(listOf(Input(point, 1, true), Input(other, 0, false), Input(other, 1, false)), events)
    }

    @Test fun letterboxDoesNotClickOrFlingButStillAllowsZoom() {
        bind(area = Viewport(size, Dimensions(800, 1000)))
        val black = Pixel(100f, 50f)
        assertFalse(pointer.down(black, 1))
        assertFalse(pointer.longPress())
        assertEquals(TapAction.NONE, up(black))
        pointer.down(black, 100)
        pointer.pointerDown(listOf(black, Pixel(200f, 50f)))
        pointer.multiMove(listOf(Pixel(0f, 50f), Pixel(300f, 50f)))
        assertEquals(3f, transform.zoom, 0f)
        pointer.cancel()
        assertTrue(events.isEmpty())
    }

    @Test fun trackpadKeepsRelativeCursorDoubleTapDragAndZoomedPairScroll() {
        bind(GestureMode.TRACKPAD)
        assertNotNull(pointer.marker())
        pointer.down(point, 0)
        val end = Pixel(340f, 320f)
        pointer.move(end)
        up(end)
        val cursor = Pixel(439.5f, 319.5f)
        assertEquals(listOf(Input(cursor, 0, false)), events)
        events.clear()
        pointer.down(point, 100)
        up(point, 180)
        pointer.down(point, 250)
        pointer.move(end)
        up(end, 320)
        val moved = Pixel(479.5f, 339.5f)
        assertEquals(click(cursor, 1) + listOf(Input(cursor, 1, true), Input(moved, 0, false),
            Input(moved, 1, false)), events)
        events.clear()
        bind(GestureMode.TRACKPAD, Viewport(size, size, 2f))
        pointer.down(point, 500)
        pointer.pointerDown(pair)
        val shifted = pair.map { Pixel(it.x, it.y - 10f) }
        pointer.multiMove(shifted)
        pointer.pointerUp(shifted, 1)
        up(shifted.first(), 580)
        assertEquals(click(moved, 5), events)
        assertEquals(ZoomState(), transform)
    }

    @Test fun directStillDragsImmediatelyAndLongPressClicksRightWithoutWaitingForUp() {
        bind(GestureMode.DIRECT)
        pointer.down(point, 1)
        pointer.move(other)
        up(other)
        assertEquals(listOf(Input(point, 1, true), Input(other, 0, false), Input(other, 1, false)), events)
        events.clear()
        pointer.down(point, 90)
        assertFalse(pointer.longPress())
        assertEquals(click(point, 3), events)
        up(point, 700, false)
        pointer.down(point, 800)
        pointer.pointerDown(pair)
        pointer.pointerUp(pair, 1)
        up(point, 900)
        assertEquals(click(point, 3), events)
    }
}

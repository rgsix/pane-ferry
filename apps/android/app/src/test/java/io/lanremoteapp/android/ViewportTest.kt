package io.lanremoteapp.android

import org.junit.Assert.*
import org.junit.Test

class ViewportTest {
    private val source = Dimensions(2880, 1800)
    private val host = Dimensions(960, 600)
    private val base = Viewport(source, host)
    private val first = Pixel(380f, 300f)
    private val second = Pixel(580f, 300f)
    private val noScroll: (Float, Float) -> Unit = { _, _ -> error("unexpected remote scroll") }
    private val noZoom: (Viewport) -> Unit = { error("unexpected transform") }

    @Test fun zoomAndPanKeepOddVideoPaddingOutOfTouchCoordinates() {
        val odd = Dimensions(301, 201)
        for (size in listOf(Dimensions(700, 402), Dimensions(411, 915), Dimensions(915, 411))) {
            for (zoom in listOf(1f, 1.25f, 2.7f, 4f)) {
                val view = Viewport(odd, size, zoom, 317.5f, -58.2f)
                assertTrue(view.paddedWidth >= view.width && view.paddedHeight >= view.height)
                assertNull(view.sourceAt((view.left + view.width).toFloat(), view.top.toFloat()))
                assertNull(view.sourceAt(view.left.toFloat(), (view.top + view.height).toFloat()))
                for (x in 0..300 step 5) for (y in 0..200 step 5) {
                    val point = Pixel(x.toFloat(), y.toFloat())
                    val screen = view.screenAt(point)
                    assertEquals(point, view.sourceAt(screen.x, screen.y))
                }
            }
        }
        val doubled = Viewport(odd, Dimensions(700, 402), 2f)
        assertEquals(1208, doubled.paddedWidth)
        assertEquals(808, doubled.paddedHeight)
    }

    @Test fun focalZoomFollowsMovingFingersAndCannotExposeEmptySpace() {
        val focus = Pixel(600f, 150f)
        val moved = Pixel(510f, 175f)
        val zoomed = base.zoomAt(2.5f, focus, moved)
        assertEquals(base.sourceAt(focus.x, focus.y), zoomed.sourceAt(moved.x, moved.y))
        val extreme = zoomed.zoomAt(10f, moved, Pixel(-9000f, 9000f))
        assertEquals(4f, extreme.zoom, 0f)
        assertEquals(host.width, extreme.left + extreme.width)
        assertEquals(0, extreme.top)
        assertEquals(ZoomState(), extreme.zoomAt(0.5f, focus).transform)
        val portrait = Viewport(source, Dimensions(960, 1600), 2f, 800f, -800f)
        assertEquals(0, portrait.left)
        assertEquals(0f, portrait.panY, 0f)
        assertEquals(200, portrait.top)
        assertEquals(0f, Viewport(source, host, 1.001f, 80f).panX, 0f)
    }

    @Test fun trackpadMotionTracksVisualPixelsAtDifferentZoomAndSensitivity() {
        val cursor = Pixel(1440f, 900f)
        assertEquals(Pixel(1740f, 840f), base.trackpadMove(cursor, 100f, -20f, 1f))
        assertEquals(Pixel(2879f, 1799f), base.trackpadMove(Pixel(0f, 0f), 960f, 600f, 1f))
        val triple = Viewport(source, host, 3f)
        assertEquals(Pixel(1540f, 880f), triple.trackpadMove(cursor, 100f, -20f, 1f))
        assertEquals(Pixel(1490f, 890f), triple.trackpadMove(cursor, 100f, -20f, 0.5f))
        assertEquals(Pixel(960f, 1199f), triple.trackpadMove(cursor, -4000f, 9000f, 1f))
    }

    @Test fun twoFingerTapRequiresTrackpadAndNoMotionPastSlop() {
        val tap = TwoFingerGesture(base, first, second, 8f, true)
        tap.move(Pixel(378f, 300f), Pixel(583f, 303f), noScroll, noZoom)
        assertTrue(tap.rightClick)
        // Rotation can move both fingers without changing span or midpoint.
        tap.move(Pixel(480f, 200f), Pixel(480f, 400f), noScroll, noZoom)
        assertFalse(tap.rightClick)
        assertFalse(TwoFingerGesture(base, first, second, 8f, false).rightClick)
    }

    @Test fun dragScrollsAtFitAndWhenZoomedWithoutPinchHijack() {
        val drag = TwoFingerGesture(base, first, second, 8f, true)
        val steps = mutableListOf<Pixel>()
        val scroll: (Float, Float) -> Unit = { x, y -> steps.add(Pixel(x, y)) }
        drag.move(Pixel(390f, 320f), Pixel(590f, 320f), scroll, noZoom)
        // Natural finger-spacing drift mid-scroll must never hijack an active scroll into pinch zoom.
        drag.move(Pixel(370f, 355f), Pixel(620f, 355f), scroll, noZoom)
        assertEquals(listOf(Pixel(-10f, 20f), Pixel(-5f, 35f)), steps)
        assertFalse(drag.rightClick)

        // Two-finger parallel drag continues scrolling remote content even while zoomed in.
        val zoomedDrag = TwoFingerGesture(Viewport(source, host, 2f), first, second, 8f, true)
        val zoomedSteps = mutableListOf<Pixel>()
        zoomedDrag.move(Pixel(380f, 250f), Pixel(580f, 250f), { x, y -> zoomedSteps.add(Pixel(x, y)) }, noZoom)
        assertEquals(listOf(Pixel(0f, -50f)), zoomedSteps)
        assertFalse(zoomedDrag.rightClick)
    }

    @Test fun trackpadEdgeMotionPansZoomedViewportToFollowCursor() {
        val zoomed = Viewport(source, host, 2f)
        val (cursor, panned) = zoomed.trackpadMoveWithPan(Pixel(1440f, 900f), 800f, 0f, 1f)
        assertTrue(panned.panX < 0f)
        assertTrue(cursor.x > 2160f)
    }

    @Test fun pinchNeverTurnsIntoScrollOrClickEvenWhenReturningToFit() {
        val pinch = TwoFingerGesture(base, first, second, 8f, true)
        val states = mutableListOf<ZoomState>()
        val zoom: (Viewport) -> Unit = { states.add(it.transform) }
        pinch.move(Pixel(280f, 300f), Pixel(680f, 300f), noScroll, zoom)
        pinch.move(Pixel(30f, 300f), Pixel(930f, 300f), noScroll, zoom)
        pinch.move(Pixel(390f, 310f), Pixel(600f, 310f), noScroll, zoom)
        pinch.move(first, second, noScroll, zoom)
        assertEquals(listOf(ZoomState(2f), ZoomState(4f), ZoomState(), ZoomState()), states)
        assertFalse(pinch.rightClick)
    }

    @Test fun imeKeepsVideoFullSizeAndShiftsFocusedBottomInputAboveKeyboard() {
        // Landscape 2297x1080 host with a 635px soft keyboard covering y=445..1080.
        val land = Dimensions(2297, 1080)
        val normal = Viewport(source, land)
        val imeBottom = Viewport(source, land, imeInset = 635, imeFocusY = 1650f)
        // Video size MUST NOT shrink when the keyboard opens.
        assertEquals(normal.width, imeBottom.width)
        assertEquals(normal.height, imeBottom.height)
        assertTrue(imeBottom.top < normal.top)
        // Focused input near the bottom of the remote window is lifted above y=445.
        val screenFocus = imeBottom.screenAt(Pixel(1440f, 1650f))
        assertTrue("expected focus above keyboard: ${screenFocus.y}", screenFocus.y < 445f)
        // Touch projection remains exact after the shift.
        assertEquals(Pixel(1440f, 1650f), imeBottom.sourceAt(screenFocus.x, screenFocus.y))
        // Focus already above the keyboard does not shift unnecessarily.
        val imeTop = Viewport(source, land, imeInset = 635, imeFocusY = 200f)
        assertEquals(normal.top, imeTop.top)
        // Never shifts so far up that the bottom of the video rises above the keyboard edge.
        val imeExtreme = Viewport(source, land, imeInset = 635, imeFocusY = 1799f)
        assertTrue(imeExtreme.top + imeExtreme.height >= 1080 - 635)
    }
}

package io.lanremoteapp.android

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class DisplayTouchTest {
    private val target = VideoTarget(1, 1, Dimensions(2560, 1600))
    private val window = RemoteWindow(target, "屏幕扩展", true, "desktop")
    private val extension = DisplayExtensionState(DisplayExtensionMode(2560, 1600, 2), true, 7)
    private val live = RemoteState(epoch = 3, connected = true, status = null,
        windows = listOf(window), selected = 1, picture = target, extension = extension)
    private val revoked = live.copy(extension = extension.copy(inputEnabled = false, generation = 8))
    private val restored = live.copy(extension = extension.copy(generation = 9))
    // 1280×800 image centered in 1600×800, 160 physical host pixels of black at each side.
    private val area = Viewport(target.size, Dimensions(1600, 800))
    private val center = Pixel(800f, 400f)
    private val sourceCenter = Pixel(1280f, 800f)
    private val sent = mutableListOf<DisplayPointer>()
    private val toolbar = mutableListOf<ToolbarTap>()
    private val touch = DisplayTouch(8f, 20f) { origin, pointer ->
        assertTrue(origin.canTouchDisplay)
        sent.add(pointer)
    }

    private fun tap(at: Pixel) {
        touch.down(at)
        touch.up(at, true)?.let(toolbar::add)
    }

    @Test fun singleAndDoubleTapsUsePhysicalPixelsEvenWithHiDpi() {
        touch.bind(live, area, false)
        repeat(2) { tap(center) }
        val down = DisplayPointer(sourceCenter, 1, true)
        val up = down.copy(pressed = false)
        assertEquals(listOf(down, up, down, up), sent)
        assertTrue(toolbar.isEmpty())
        val body = down.command()
        assertEquals("send_pointer", body.getString("op"))
        assertEquals(1, body.get("window_id"))
        assertEquals(1280, body.get("x"))
        assertEquals(800, body.get("y"))
        assertEquals(true, body.get("pressed"))
        tap(Pixel(160f, 0f))
        tap(Pixel(1439.99f, 799.99f))
        assertEquals(Pixel(0f, 0f), sent[4].pixel)
        assertEquals(Pixel(2559f, 1599f), sent[6].pixel)
    }

    @Test fun tapsStartingInBarsOnlyRevealControlsAndMixedPairsAreIgnored() {
        touch.bind(live, area, false)
        tap(Pixel(159.99f, 400f))
        tap(Pixel(1440f, 400f))
        touch.down(center)
        touch.secondDown(center, Pixel(1500f, 400f))
        touch.move(center, Pixel(1100f, 400f))
        touch.up(center, true)
        touch.bind(live, Viewport(target.size, Dimensions(1280, 1000)), false)
        tap(Pixel(640f, 99.9f))
        tap(Pixel(640f, 900f))
        assertEquals(List(4) { ToolbarTap.SHOW }, toolbar)
        assertTrue(sent.isEmpty())
    }

    @Test fun pureDisplayLocalLockMissingPictureAndDisconnectCanOnlyToggleControls() {
        for ((state, locked) in listOf(revoked to false, live to true, live.copy(picture = null) to false,
            live.copy(connected = false) to false, live.copy(extension = null) to false)) {
            touch.bind(state, area, locked)
            tap(center)
            assertFalse(touch.down(center))
            touch.longPress()
            touch.move(Pixel(900f, 400f))
            touch.up(center, false)
            touch.down(center)
            touch.secondDown(center, Pixel(900f, 400f))
            touch.move(Pixel(800f, 600f), Pixel(900f, 600f))
            touch.up(center, true)
        }
        assertEquals(List(5) { ToolbarTap.TOGGLE }, toolbar)
        assertTrue(sent.isEmpty())
    }

    @Test fun longPressDragsAndCancellationBalancesTheLastPhysicalPositionOnce() {
        touch.bind(live, area, false)
        touch.down(center)
        touch.longPress()
        touch.move(Pixel(900f, 600f))
        touch.move(Pixel(1500f, 900f))
        touch.cancel()
        touch.cancel()
        touch.up(center, true)
        assertEquals(listOf(
            DisplayPointer(sourceCenter, 1, true),
            DisplayPointer(Pixel(1480f, 1200f), 0, false),
            DisplayPointer(Pixel(2559f, 1599f), 0, false),
            DisplayPointer(Pixel(2559f, 1599f), 1, false),
        ), sent)
        sent.clear()
        touch.down(center)
        touch.move(Pixel(820f, 410f))
        touch.longPress()
        touch.up(center, true)
        assertTrue(sent.isEmpty())
    }

    @Test fun revokeDisconnectAndLocalLockLiftOnceAndNeverResumeAnOldGesture() {
        for ((next, locked) in listOf(revoked to false, live to true, RemoteState() to false,
            restored to false, live.copy(epoch = 4) to false, live.copy(presentation = 2) to false)) {
            sent.clear()
            touch.bind(live, area, false)
            touch.down(center)
            touch.longPress()
            touch.bind(next, area, locked)
            touch.bind(restored, area, false)
            touch.longPress()
            touch.move(Pixel(850f, 400f))
            touch.up(center, true)
            assertEquals(listOf(DisplayPointer(sourceCenter, 1, true), DisplayPointer(sourceCenter, 1, false)), sent)
            tap(center)
            assertEquals(4, sent.size)
        }
    }

    @Test fun onlyTheCurrentGrantCanSendAndRevokedUpsAreLocalOnly() {
        val down = DisplayPointer(sourceCenter, 1, true)
        val up = down.copy(pressed = false)
        assertTrue(live.acceptsDisplayPointer(live, down))
        assertFalse(live.copy(picture = null).acceptsDisplayPointer(live, down))
        assertTrue(live.copy(picture = null).acceptsDisplayPointer(live, up))
        for (next in listOf(revoked, restored, live.copy(epoch = 4), RemoteState())) {
            assertFalse(next.acceptsDisplayPointer(live, down))
            assertFalse(next.acceptsDisplayPointer(live, up))
        }
        val window = JSONObject("""{"width":1920,"height":1080}""")
        assertFalse(DisplayExtensionState(window, 1).inputEnabled)
        assertFalse(DisplayExtensionState(window.put("input_enabled", "true"), 1).inputEnabled)
        assertTrue(DisplayExtensionState(window.put("input_enabled", true), 1).inputEnabled)
    }

    @Test fun twoFingerTapUsesMidpointAndScrollNeverEndsWithAnExtraClick() {
        val a = Pixel(750f, 400f)
        val b = Pixel(850f, 400f)
        touch.bind(live, area, false)
        touch.down(a)
        touch.secondDown(a, b)
        touch.secondUp(a, b, b)
        touch.up(b, true)
        assertEquals(listOf(DisplayPointer(sourceCenter, 3, true), DisplayPointer(sourceCenter, 3, false)), sent)
        sent.clear()
        touch.down(a)
        touch.secondDown(a, b)
        touch.move(a.copy(y = 440f), b.copy(y = 440f))
        touch.move(a, b)
        touch.move(a.copy(x = 730f), b.copy(x = 830f))
        touch.secondUp(a, b, a)
        touch.up(a, true)
        assertEquals(listOf(4, 4, 5, 5, 7, 6), sent.map { it.button })
        assertTrue(sent.all { it.pressed })
        assertEquals(Pixel(1280f, 880f), sent.first().pixel)
    }

    @Test fun threeFingerTapTogglesControlsWithoutSendingPointerEvents() {
        val a = Pixel(700f, 400f)
        val b = Pixel(800f, 400f)
        val c = Pixel(900f, 400f)
        touch.bind(live, area, false)
        touch.down(a)
        touch.secondDown(a, b)
        touch.thirdDown(listOf(a, b, c))
        assertTrue(touch.isThreeTap)
        // Lift the first finger first, then the second, then the last.
        touch.threeUp(listOf(a, b, c), 0)
        touch.threeUp(listOf(b, c), 0)
        assertEquals(ToolbarTap.TOGGLE, touch.up(c, true))
        assertFalse(touch.isThreeTap)
        assertTrue(sent.isEmpty())
    }

    @Test fun threeFingerSwipeAndThirdFingerDuringDragCancelCleanly() {
        val a = Pixel(700f, 400f)
        val b = Pixel(800f, 400f)
        val c = Pixel(900f, 400f)
        touch.bind(live, area, false)
        touch.down(a)
        touch.secondDown(a, b)
        touch.thirdDown(listOf(a, b, c))
        touch.threeMove(listOf(a, b.copy(y = 440f), c))
        assertFalse(touch.isThreeTap)
        assertNull(touch.up(c, true))
        assertTrue(sent.isEmpty())

        // A third finger during an active drag must lift the held button and not toggle controls.
        touch.down(center)
        touch.longPress()
        touch.thirdDown(listOf(center, b, c))
        assertFalse(touch.isThreeTap)
        assertNull(touch.up(c, true))
        assertEquals(listOf(
            DisplayPointer(sourceCenter, 1, true),
            DisplayPointer(sourceCenter, 1, false),
        ), sent)
    }
}

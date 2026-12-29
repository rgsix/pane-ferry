package io.lanremoteapp.android

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class WindowInputTest {
    private val main = RemoteWindow(VideoTarget(7, 1, Dimensions(800, 600)), "main", true, "toplevel")
    private val origin = RemoteState(epoch = 3, connected = true, windows = listOf(main), selected = main.id,
        picture = main.video, presentation = 4)

    private fun pointer(button: Int, pressed: Boolean) = op("send_pointer")
        .put("x", 700).put("y", 500).put("button", button).put("pressed", pressed)

    @Test fun delayedLayoutFollowsMetadataButCannotCrossWindowsLifetimesOrReconnects() {
        val layout = AdaptiveWindows().snapshot(JSONObject("""{"mode":"app","windows":[{"window_id":7}]}"""), true)
            .connected(JSONObject("""{"adaptive_window":true}"""))
        val app = origin.copy(adaptive = layout)
        val dialog = RemoteWindow(VideoTarget(8, 1, main.video.size), "dialog", true, "dialog")
        val replacement = app.withWindows(listOf(RemoteWindow(main.video, main.title, true, main.role)))
        assertNull(replacement.picture)
        assertFalse(replacement.acceptsLayout(app))
        assertFalse(app.withWindows(listOf(main, dialog), dialog.id).acceptsLayout(app))
        assertFalse(app.copy(epoch = 5).acceptsLayout(app))
        assertFalse(app.copy(authorization = "paused").acceptsLayout(app))
        assertTrue(app.withWindows(listOf(main.copy(video = main.video.copy(revision = 2)))).acceptsLayout(app))
    }

    @Test fun onlyReleaseMayFollowADialogSwitchAndItAlwaysTargetsTheOriginalWindow() {
        val dialog = RemoteWindow(VideoTarget(8, 1, main.video.size), "dialog", true, "dialog")
        val state = origin.withWindows(listOf(main, dialog), dialog.id).copy(picture = dialog.video)
        assertEquals(7, state.windowInput(origin, pointer(1, false))!!.getInt("window_id"))
        assertEquals(7, state.windowInput(origin, op("send_key").put("pressed", false))!!.getInt("window_id"))
        assertNull(state.windowInput(origin, pointer(0, false)))
        assertNull(state.windowInput(origin, pointer(1, true)))
        assertNull(state.windowInput(origin, pointer(5, true)))
        assertNull(state.windowInput(origin, pointer(5, false)))
        assertNull(state.windowInput(origin, op("commit_text").put("text", "x")))
    }

    @Test fun resizeClampsFinalReleaseAndANewPresentationDropsOldMovement() {
        val smaller = main.copy(video = VideoTarget(7, 2, Dimensions(400, 300)))
        val updated = origin.withWindows(listOf(smaller))
        assertFalse(updated.canInput)
        val up = updated.windowInput(origin, pointer(3, false))!!
        assertEquals(399, up.getInt("x"))
        assertEquals(299, up.getInt("y"))
        assertNull(updated.windowInput(origin, pointer(1, true)))
        assertNull(origin.copy(presentation = 5).windowInput(origin, pointer(4, true)))
        assertNotNull(origin.windowInput(origin, pointer(4, true)))
    }

    @Test fun revokedReconnectedAndReusedWindowIdsNeverReceiveStaleInputEvenForReleases() {
        val replacement = RemoteWindow(main.video, main.title, true, main.role)
        for (state in listOf(
            origin.copy(connected = false), origin.copy(authorization = "paused"), origin.copy(epoch = 4),
            origin.withWindows(emptyList()), origin.withWindows(listOf(main.copy(visible = false))),
            origin.withWindows(listOf(replacement)),
        )) {
            assertNull(state.windowInput(origin, pointer(1, false)))
            assertNull(state.windowInput(origin, pointer(1, true)))
        }
    }
}

package io.lanremoteapp.android

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import kotlin.math.abs

class DisplayExtensionModeTest {
    @Test fun landscapeRequestsUsePhysicalPixelsAndHiDpiNeedsBothSizeAndDensity() {
        assertEquals(DisplayExtensionMode(2400, 1080, 2), DisplayExtensionMode.forScreen(1080, 2400, 3f))
        assertEquals(DisplayExtensionMode(2560, 1600, 2), DisplayExtensionMode.forScreen(2560, 1600, 2f))
        assertEquals(DisplayExtensionMode(2560, 1440, 2), DisplayExtensionMode.forScreen(3840, 2160, 2.5f))
        assertEquals(DisplayExtensionMode(1920, 1080, 1), DisplayExtensionMode.forScreen(1920, 1080, 1.99f))
        assertEquals(DisplayExtensionMode(1280, 720, 1), DisplayExtensionMode.forScreen(720, 1280, 3f))
        assertEquals(2, DisplayExtensionMode.forScreen(1600, 900, 2f).scale)
        assertEquals(1, DisplayExtensionMode.forScreen(1599, 900, 2f).scale)
    }

    @Test fun clampingKeepsBothAxesEvenAndTheSameScaleWithinTwoPixels() {
        for ((w, h) in listOf(2401 to 1081, 2732 to 2048, 3840 to 2160, 5120 to 1440, 3441 to 1441,
            1365 to 767, 301 to 201, 3000 to 3000, Int.MAX_VALUE to Int.MAX_VALUE)) {
            val mode = DisplayExtensionMode.forScreen(w, h, 3f)
            assertEquals(mode, DisplayExtensionMode.forScreen(h, w, 3f))
            assertEquals(0, mode.width % 2)
            assertEquals(0, mode.height % 2)
            assertTrue(mode.width in (640 * mode.scale)..2560)
            assertTrue(mode.height in (360 * mode.scale)..1600)
            assertTrue(mode.width.toLong() * mode.height <= 8_000_000)
            assertTrue(abs(mode.width.toDouble() * h / w - mode.height) <= 2)
        }
    }

    @Test fun invitationHintIsStrictlyBooleanAndNeverSentInAttach() {
        fun overview(extension: String) = Overview(JSONObject("""{"extension":$extension}"""))
        assertFalse(overview("null").allowInput)
        assertFalse(overview("""{"offer":"screen"}""").allowInput)
        assertFalse(overview("""{"allow_input":true}""").allowInput)
        assertFalse(overview("""{"offer":"screen","allow_input":"true"}""").allowInput)
        val invitation = overview("""{"offer":"screen","allow_input":true}""")
        assertTrue(invitation.allowInput)
        val request = Launch.Display("peer", invitation.offer!!, DisplayExtensionMode(2560, 1600, 2)).request()
        assertEquals(4, request.length())
        assertEquals("screen", request.getString("offer"))
        assertEquals(2560, request.get("width"))
        assertEquals(1600, request.get("height"))
        assertEquals(2, request.get("scale"))
    }

    @Test fun badgeAndLogicalSizeFollowTheSnapshotIncludingLegacyFallback() {
        val retina = DisplayExtensionMode.fromWindow(JSONObject(
            """{"width":2560,"height":1600,"scale":2,"logical_width":1280,"logical_height":800}"""))
        assertEquals(Dimensions(1280, 800), retina.logicalSize)
        assertEquals("2560×1600 · HiDPI 2×", retina.label)
        val legacy = DisplayExtensionMode.fromWindow(JSONObject("""{"width":1920,"height":1080}"""))
        assertEquals(Dimensions(1920, 1080), legacy.logicalSize)
        assertEquals("1920×1080", legacy.label)
    }
}

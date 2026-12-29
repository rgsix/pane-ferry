package io.lanremoteapp.android

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import kotlin.math.abs

class AdaptiveWindowTest {
    private val portrait = AdaptiveViewport(Dimensions(1080, 2400), 3f)
    private val landscape = AdaptiveViewport(Dimensions(2400, 1080), 3f)
    private val snapshot = JSONObject("""{"mode":"app","windows":[{"window_id":7},{"window_id":8}]}""")
    private val capable = JSONObject("""{"type":"mobile.state","state":"connected","adaptive_window":true}""")
    private val ready = AdaptiveWindows().snapshot(snapshot, true).connected(capable)
    private val enabled = ready.plan(7, portrait, AdaptiveAction.Enable)!!.next

    @Test fun physicalTargetsRotateAndLargerTextShowsLessContent() {
        val standard = portrait.target(FieldDensity.STANDARD)
        assertEquals(Dimensions(720, 1600), standard)
        assertEquals(Dimensions(576, 1280), portrait.target(FieldDensity.LARGE))
        assertEquals(Dimensions(846, 1882), portrait.target(FieldDensity.COMPACT))
        assertEquals(standard, AdaptiveViewport(Dimensions(720, 1600), 2f).target(FieldDensity.STANDARD))
        for (preset in FieldDensity.entries) {
            val vertical = portrait.target(preset)
            assertEquals(Dimensions(vertical.height, vertical.width), landscape.target(preset))
        }
        assertEquals(FieldDensity.STANDARD, FieldDensity.from(99))
    }

    @Test fun targetsRespectBothEncoderLimitsAndRoundDownToEvenPixels() {
        val hosts = listOf(Dimensions(1179, 2555), Dimensions(189, 379), Dimensions(4001, 2603),
            Dimensions(110, 220), Dimensions(6000, 6000), Dimensions(9137, 1099), Dimensions(100, 10000))
        for (host in hosts) for (preset in FieldDensity.entries) for (density in listOf(1f, 2.625f, 4f)) {
            val size = AdaptiveViewport(host, density).target(preset)
            assertTrue(size.width in 2..4096 && size.height in 2..4096)
            assertEquals(0, (size.width or size.height) and 1)
            assertTrue(size.width * size.height <= 8_000_000)
            val ratioError = abs(host.width * size.height - host.height * size.width)
            assertTrue("$host -> $size", ratioError < 2 * maxOf(host.width, host.height))
            if (maxOf(host.width, host.height) <= 8 * minOf(host.width, host.height)) {
                assertTrue(minOf(size.width, size.height) >= 480)
            }
        }
        assertEquals(Dimensions(480, 960), AdaptiveViewport(Dimensions(110, 220), 4f).target(FieldDensity.LARGE))
        assertEquals(4096, AdaptiveViewport(Dimensions(100, 10000), 1f).target(FieldDensity.COMPACT).height)
    }

    @Test fun imeNeverCompressesTheRemoteWindowAndRotationStillChangesTheTarget() {
        assertNull(stableHost(null, Dimensions(1, 1), false))
        var host = stableHost(null, portrait.host, false)
        for (height in listOf(2400, 2150, 1050, 500, 1800, 2400)) {
            host = stableHost(host, Dimensions(1080, height), true)
            assertEquals(portrait.host, host)
            assertNull(enabled.plan(7, AdaptiveViewport(host!!, 3f), AdaptiveAction.Follow))
        }
        assertEquals(landscape.host, stableHost(host, landscape.host, true))
        assertEquals(Dimensions(1080, 900), stableHost(host, Dimensions(1080, 900), false))
    }

    @Test fun requiresAnAppSnapshotAndAnExplicitBooleanOnEveryAttachment() {
        val desktop = JSONObject("""{"mode":"desktop","windows":[{"window_id":7}]}""")
        val fixed = JSONObject("""{"mode":"app","windows":[{"window_id":7,"surface_type":"session"}]}""")
        val screen = JSONObject("""{"windows":[{"window_id":7,"role":"desktop"}]}""")
        val reconnect = enabled.disconnected().snapshot(snapshot, true)
        for (unsupported in listOf(
            enabled.disconnected(), reconnect, reconnect.connected(JSONObject()),
            reconnect.connected(JSONObject("""{"adaptive_window":"true"}""")),
            enabled.snapshot(snapshot, false).connected(capable), enabled.snapshot(fixed, true).connected(capable),
            enabled.snapshot(desktop, true).connected(capable), enabled.snapshot(screen, true).connected(capable),
        )) {
            assertFalse(unsupported.supported)
            for (action in listOf(AdaptiveAction.Enable, AdaptiveAction.Follow, AdaptiveAction.Refit, AdaptiveAction.Restore)) {
                assertNull(unsupported.plan(7, portrait, action))
            }
        }
        val fresh = reconnect.connected(capable.put("state", "reconnected"))
        assertFalse(fresh.plan(7, portrait, AdaptiveAction.Follow)!!.command.has("force"))
    }

    @Test fun activeDoesNotFeedBackIntoResizeAndOnlyAChangedTargetNeedsFollowing() {
        assertNull(ready.plan(7, portrait, AdaptiveAction.Follow))
        assertNull(ready.plan(7, portrait, AdaptiveAction.Density(FieldDensity.LARGE)))
        val active = enabled.event(7, "active")
        assertEquals(AdaptiveStatus.ACTIVE, active.states[7L])
        assertNull(active.plan(7, portrait, AdaptiveAction.Follow))
        assertNull(active.plan(7, portrait, AdaptiveAction.Refit))
        val rotate = active.plan(7, landscape, AdaptiveAction.Follow)!!
        assertEquals("resize", rotate.command.getString("op"))
        assertEquals(7L, rotate.command.getLong("window_id"))
        assertTrue(rotate.command.getBoolean("adaptive"))
        assertFalse(rotate.command.has("force"))
        assertEquals(1600, rotate.command.getInt("width"))
        val large = rotate.next.plan(7, landscape, AdaptiveAction.Density(FieldDensity.LARGE))!!
        assertEquals(FieldDensity.LARGE, large.next.preset)
        assertEquals(576, large.command.getInt("height"))
        assertNull(large.next.plan(7, landscape, AdaptiveAction.Follow))
    }

    @Test fun localTakeoverPersistsAcrossSwitchAndReconnectUntilExplicitForce() {
        val paused = enabled.event(7, "paused_local")
        val other = paused.plan(8, landscape, AdaptiveAction.Follow)!!
        assertEquals(8L, other.command.getLong("window_id"))
        assertFalse(other.command.has("force"))
        val reconnect = other.next.disconnected().snapshot(snapshot, true).connected(capable)
        for (state in listOf(paused, other.next, reconnect)) {
            assertEquals(AdaptiveStatus.PAUSED, state.states[7L])
            assertNull(state.plan(7, landscape, AdaptiveAction.Follow))
            assertNull(state.plan(7, landscape, AdaptiveAction.Density(FieldDensity.COMPACT)))
            assertNull(state.plan(7, portrait, AdaptiveAction.Enable))
            val refit = state.plan(7, landscape, AdaptiveAction.Refit)!!
            assertTrue(refit.command.getBoolean("adaptive"))
            assertTrue(refit.command.getBoolean("force"))
            assertNull(refit.next.plan(7, portrait, AdaptiveAction.Follow))
            val active = refit.next.event(7, "active")
            assertNull(active.plan(7, landscape, AdaptiveAction.Follow))
            assertFalse(active.plan(7, portrait, AdaptiveAction.Follow)!!.command.has("force"))
        }
    }

    @Test fun fullscreenBlocksEvenForceButDoesNotPoisonOtherOrReusedIds() {
        val full = enabled.event(7, "unsupported_fullscreen")
        assertEquals(AdaptiveStatus.FULLSCREEN, full.states[7L])
        assertNull(full.plan(7, landscape, AdaptiveAction.Follow))
        assertNull(full.plan(7, portrait, AdaptiveAction.Refit))
        assertNotNull(full.plan(8, portrait, AdaptiveAction.Follow))
        assertNotNull(full.forget(7).plan(7, portrait, AdaptiveAction.Follow))
        assertNotNull(full.event(7, "active").plan(7, landscape, AdaptiveAction.Follow))
    }

    @Test fun restoreStopsAllChildrenAndAStaleActiveCannotReenableThePreference() {
        val two = enabled.plan(8, portrait, AdaptiveAction.Follow)!!.next.event(7, "paused_local")
        val restored = two.event(8, "restored")
        assertEquals(AdaptiveStatus.RESTORED, restored.states[8L])
        assertFalse(restored.enabledFor(8))
        assertNull(restored.plan(8, landscape, AdaptiveAction.Follow))
        val stop = restored.plan(7, portrait, AdaptiveAction.Restore)!!
        assertEquals("restore_window", stop.command.getString("op"))
        assertFalse(stop.command.has("window_id"))
        assertFalse(stop.next.enabled)
        assertNull(stop.next.event(8, "active").plan(8, landscape, AdaptiveAction.Follow))
        assertNotNull(stop.next.plan(7, portrait, AdaptiveAction.Enable))
    }
}

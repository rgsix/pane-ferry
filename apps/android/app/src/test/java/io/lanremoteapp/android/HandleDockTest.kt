package io.lanremoteapp.android

import org.junit.Assert.*
import org.junit.Test

class HandleDockTest {
    private val original = HandleDock()

    @Test fun restoredValuesStayClearOfTheTitleBarAndBottomEdge() {
        assertEquals("right", original.side)
        assertEquals(0.35f, original.fraction, 0f)
        assertEquals(original, HandleDock.restore("unknown", Float.NaN))
        assertEquals(original, HandleDock.restore(null, Float.POSITIVE_INFINITY))
        assertEquals(0.15f, HandleDock.restore("left", -1f).fraction, 0f)
        assertEquals(0.85f, HandleDock.restore("right", 2f).fraction, 0f)
    }

    @Test fun nearestEdgeUsesThePillCenterAndClampsTheReleasedHeight() {
        val area = HandleBounds(360, 800, 100, 50)
        val left = area.snap(129f, -25f, original)
        val right = area.snap(130f, 800f, left)
        assertEquals(HandleDock(true, 0.15f), left)
        assertEquals(HandleDock(false, 0.85f), right)
        assertEquals(0f, area.x(left), 0f)
        assertEquals(260f, area.x(right), 0f)
        assertEquals(HandleDock(true, 0.5f), area.snap(-10f, 375f, original))
    }

    @Test fun rotationAndExtraBadgesRecomputeTheRemainingTravel() {
        val portrait = HandleBounds(360, 800, 100, 50)
        val landscape = HandleBounds(740, 328, 180, 48)
        val dock = portrait.snap(250f, 300f, original)
        assertEquals(560f, landscape.x(dock), 0f)
        assertEquals(112f, landscape.y(dock), 0.001f)
        assertEquals(dock, landscape.snap(landscape.x(dock), landscape.y(dock), original))
    }

    @Test fun noRoomToTravelKeepsTheSavedDockWithoutDividingByZero() {
        val area = HandleBounds(80, 24, 120, 48)
        val dock = HandleDock(true, 0.6f)
        assertEquals(0f, area.x(original), 0f)
        assertEquals(0f, area.y(dock), 0f)
        assertEquals(dock, area.snap(50f, 50f, dock))
    }
}

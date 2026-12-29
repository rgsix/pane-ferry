package io.lanremoteapp.android

import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.runBlocking
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.TestTimeSource

class WorkbenchRefreshTest {
    private fun inventory(enabled: Boolean) = Overview(JSONObject("""{
        "concurrent_window":$enabled, "windows":[{"id":"window-42-17-1"}]
    }"""))

    @Test fun resumeAndRefreshReadCurrentPolicyWithoutReconnecting() = runBlocking {
        val clock = TestTimeSource()
        var enabled = false
        val reads = mutableListOf<String>()
        val refresh = WorkbenchRefresh(clock) { peer -> reads += peer; inventory(enabled) }
        assertFalse(refresh.read("mac").windows.single().canAttachIsolated)
        enabled = true
        clock += 500.milliseconds
        val resumed = async(start = CoroutineStart.UNDISPATCHED) { refresh.read("mac") }
        assertTrue(resumed.isCompleted)
        assertTrue(resumed.await().windows.single().canAttachIsolated)
        assertEquals("并发隔离", isolationName(resumed.await().concurrentWindow))

        // Resume and manual refresh can arrive together. A superseded read
        // must not query the old policy, but the last one must still run.
        clock += 100.milliseconds
        val duplicate = async(start = CoroutineStart.UNDISPATCHED) { refresh.read("mac") }
        assertFalse(duplicate.isCompleted)
        duplicate.cancelAndJoin()
        enabled = false
        assertFalse(refresh.read("mac").windows.single().canAttachIsolated)
        assertEquals(listOf("mac", "mac", "mac"), reads)
    }

    @Test fun aDifferentPeerNeverWaitsForThePreviousPeer() = runBlocking {
        val refresh = WorkbenchRefresh(TestTimeSource()) { peer -> inventory(peer == "mac") }
        assertTrue(refresh.read("mac").concurrentWindow)
        val switched = async(start = CoroutineStart.UNDISPATCHED) { refresh.read("other") }
        assertTrue(switched.isCompleted)
        assertFalse(switched.await().concurrentWindow)
    }
}

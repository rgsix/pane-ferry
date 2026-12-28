package io.lanremoteapp.android

import org.junit.Assert.*
import org.junit.Test
import java.util.concurrent.CancellationException

class StreamingWifiLockTest {
    @Test fun holdsOnlyDuringTheSession() {
        val lock = Any()
        val calls = mutableListOf<String>()
        withStreamingWifiLock(
            acquire = { calls.add("acquire"); lock },
            release = { assertSame(lock, it); calls.add("release") },
        ) { calls.add("stream") }
        assertEquals(listOf("acquire", "stream", "release"), calls)
    }

    @Test fun deniedOrMissingWifiStillStreamsWithoutReleasingAnUnheldLock() {
        var sessions = 0
        for (failure in listOf(null, SecurityException(), IllegalStateException())) {
            withStreamingWifiLock<Any>(
                acquire = { if (failure != null) throw failure else null },
                release = { fail("no lock was acquired") },
            ) { sessions++ }
        }
        assertEquals(3, sessions)
    }

    @Test fun cancellationReleasesOnceAndSurvivesWifiServiceFailure() {
        var releases = 0
        val cancelled = CancellationException()
        val result = assertThrows(CancellationException::class.java) {
            withStreamingWifiLock(
                acquire = { Any() },
                release = { releases++; throw SecurityException() },
            ) { throw cancelled }
        }
        assertSame(cancelled, result)
        assertEquals(1, releases)
    }
}

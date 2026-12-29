package io.lanremoteapp.android

import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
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

    @Test fun audioHoldsLockThroughPauseAndReleasesAfterNativeClose() = runBlocking {
        val calls = mutableListOf<String>()
        val commands = AudioCommands()
        val lock = Any()
        commands.pause(true) // May happen before start when focus is already lost.
        commands.setMode(AudioMode.TAKEOVER)
        commands.pause(false)
        val player = launch(start = CoroutineStart.UNDISPATCHED) {
            commands.play(
                acquire = { calls.add("acquire"); lock },
                release = { assertSame(lock, it); calls.add("release") },
                open = { calls.add("open"); 42L },
                send = { handle, command ->
                    assertEquals(42L, handle)
                    val op = command.getString("op")
                    calls.add(when (op) {
                        "set_audio_paused" -> "pause " + command.getBoolean("paused")
                        "set_audio_mode" -> "mode " + command.getString("mode")
                        else -> error("unexpected command")
                    })
                },
                closeHandle = { assertEquals(42L, it); calls.add("close") },
            )
        }
        assertTrue(player.isActive)
        assertEquals(listOf("acquire", "open", "pause true", "mode takeover", "pause false"), calls)
        commands.close()
        commands.close()
        player.join()
        assertEquals(listOf("acquire", "open", "pause true", "mode takeover", "pause false", "close", "release"), calls)
    }

    @Test fun audioOpenWithoutAValidHandleReleasesWifiImmediately() {
        var releases = 0
        assertThrows(IllegalStateException::class.java) {
            runBlocking {
                AudioCommands().play(
                    acquire = { Any() },
                    release = { releases++ },
                    open = { 0L },
                    send = { _, _ -> fail("no active audio handle") },
                    closeHandle = { fail("no active audio handle") },
                )
            }
        }
        assertEquals(1, releases)
    }

    @Test fun audioReleasesOnceOnOpenCommandOrCloseFailure() {
        for (stage in listOf("open", "command", "close")) {
            val calls = mutableListOf<String>()
            val failure = IllegalStateException()
            val commands = AudioCommands()
            commands.pause(true)
            val thrown = assertThrows(IllegalStateException::class.java) {
                runBlocking {
                    commands.play(
                        acquire = { calls.add("acquire"); Any() },
                        release = { calls.add("release") },
                        open = {
                            calls.add("open")
                            if (stage == "open") throw failure
                            42L
                        },
                        send = { _, _ ->
                            calls.add("command")
                            if (stage == "command") throw failure
                            commands.close()
                        },
                        closeHandle = {
                            calls.add("close")
                            if (stage == "close") throw failure
                        },
                    )
                }
            }
            assertSame(failure, thrown)
            assertEquals(if (stage == "open") listOf("acquire", "open", "release")
                else listOf("acquire", "open", "command", "close", "release"), calls)
        }
    }

    @Test fun cancellingActiveAudioReleasesNativeHandleBeforeWifiLock() = runBlocking {
        val calls = mutableListOf<String>()
        val player = launch(start = CoroutineStart.UNDISPATCHED) {
            AudioCommands().play(
                acquire = { calls.add("acquire"); Any() },
                release = { calls.add("release") },
                open = { calls.add("open"); 42L },
                send = { _, _ -> fail("unexpected command") },
                closeHandle = { calls.add("close") },
            )
        }
        player.cancel()
        player.join()
        assertEquals(listOf("acquire", "open", "close", "release"), calls)
    }
}

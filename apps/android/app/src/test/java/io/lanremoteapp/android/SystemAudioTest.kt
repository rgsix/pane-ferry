package io.lanremoteapp.android

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class SystemAudioTest {
    private class Focus : MediaFocus {
        var allowed = true
        var requests = 0
        var releases = 0
        lateinit var pause: (Boolean) -> Unit
        lateinit var stop: () -> Unit

        override fun acquire(pause: (Boolean) -> Unit, stop: () -> Unit): Boolean {
            requests++
            this.pause = pause
            this.stop = stop
            return allowed
        }
        override fun release() { releases++ }
    }

    private class Stream(val report: (AudioPhase) -> Unit) : AudioStream {
        var starts = 0
        var closes = 0
        var paused = false

        override fun start() { starts++ }
        override fun close() { closes++ }
        override fun pause(paused: Boolean) { this.paused = paused }
    }

    private val focus = Focus()
    private val streams = mutableListOf<Stream>()
    private val warnings = mutableListOf<String>()
    private val audio = SystemAudio(focus, warnings::add) { _, report -> Stream(report).also(streams::add) }
    private val sources get() = audio.sources.value

    @Test fun capabilityRequiresLiteralTrueAndDiscoveryNeverStartsAudio() {
        assertTrue(Overview(JSONObject().put("system_audio", true)).systemAudio)
        assertFalse(Overview(JSONObject()).systemAudio)
        for (bad in listOf(false, "true", 1, JSONObject.NULL)) {
            val overview = Overview(JSONObject().put("system_audio", bad))
            assertFalse(overview.systemAudio)
            audio.enable("a", "Windows", overview.systemAudio)
        }
        assertTrue(sources.isEmpty())
        assertTrue(streams.isEmpty())
        assertEquals(0, focus.requests)
    }

    @Test fun switchingComputersDoesNotMoveAudioAndRevocationOnlyStopsItsOwner() {
        audio.enable("a", "Windows", true)
        audio.enable("a", "Windows", true)
        assertEquals(1, streams.single().starts)
        assertEquals(AudioPhase.CONNECTING, sources.single().phase)
        streams.single().report(AudioPhase.PLAYING)
        assertEquals("正在接收 Windows 的系统声音", sources.single().label)
        assertTrue(sources.none { it.id == "b" })
        audio.enable("b", "Ubuntu", true)
        assertEquals(1, focus.requests)
        assertEquals(listOf("a", "b"), sources.map { it.id })
        audio.keepPaired(setOf("b"))
        assertEquals(1, streams[0].closes)
        assertEquals(0, streams[1].closes)
        assertEquals("b", sources.single().id)
        assertEquals(0, focus.releases)
        audio.stop("b")
        audio.stop("b")
        assertEquals(1, streams[1].closes)
        assertEquals(1, focus.releases)
        assertTrue(sources.isEmpty())
    }

    @Test fun reconnectionIsVisibleAndStaleCallbacksCannotStopAReplacement() {
        audio.enable("a", "Ubuntu", true)
        val old = streams.single()
        old.report(AudioPhase.RECONNECTING)
        assertTrue(sources.single().label.contains("断开，正在重连"))
        old.report(AudioPhase.PLAYING)
        assertEquals(AudioPhase.PLAYING, sources.single().phase)
        audio.stop("a")
        audio.enable("a", "Ubuntu", true)
        old.report(AudioPhase.FAILED)
        assertEquals(AudioPhase.CONNECTING, sources.single().phase)
        assertTrue(warnings.isEmpty())
        streams.last().report(AudioPhase.UNSUPPORTED)
        assertTrue(sources.isEmpty())
        assertTrue(warnings.single().contains("不支持"))
        assertEquals(1, streams.last().closes)
    }

    @Test fun focusLossStopsAllAndTransientPauseRetainsTheLatestNetworkState() {
        audio.enable("a", "Windows", true)
        focus.pause(true)
        streams.first().report(AudioPhase.RECONNECTING)
        audio.enable("b", "Ubuntu", true)
        assertTrue(streams.all { it.paused })
        assertTrue(sources.all { it.phase == AudioPhase.PAUSED })
        focus.pause(false)
        assertTrue(streams.none { it.paused })
        assertEquals(AudioPhase.RECONNECTING, sources.first().phase)
        focus.stop()
        audio.stopAll()
        assertTrue(streams.all { it.closes == 1 })
        assertEquals(1, focus.releases)
        assertTrue(sources.isEmpty())
        focus.pause(false)
        assertTrue(sources.isEmpty())
    }

    @Test fun focusDenialStartsNothingAndOutputFailureReleasesFocus() {
        focus.allowed = false
        audio.enable("a", "Windows", true)
        assertTrue(warnings.single().contains("焦点"))
        assertTrue(streams.isEmpty())
        focus.allowed = true
        audio.enable("a", "Windows", true)
        streams.single().report(AudioPhase.FAILED)
        assertTrue(sources.isEmpty())
        assertEquals(1, streams.single().closes)
        assertEquals(1, focus.releases)
        assertTrue(warnings.last().contains("已停止"))
    }

    @Test fun smallSchedulingJitterDoesNotInsertSilenceOrAccumulateWaitTime() {
        val clock = PcmClock(100)
        var now = 100L
        for (arrival in listOf(112L, 120L, 131L, 143L, 151L)) {
            assertTrue(arrival <= now + clock.waitForNext(now))
            now = arrival
        }
        // Miss the next packet, then wake one millisecond late during silence.
        val silenceAt = now + clock.waitForNext(now)
        assertEquals(165L, silenceAt)
        assertEquals(9L, clock.waitForNext(silenceAt + 1))
        assertEquals(0L, clock.waitForNext(300))
        repeat(8) { assertTrue(clock.waitForNext(300) <= 15) }
    }

    @Test fun queueKeepsNewestFortyMillisecondsAndUsesSilenceForUnderruns() {
        val queue = PcmQueue()
        queue.offer(ByteArray(1919))
        queue.offer(ByteArray(1921))
        assertNull(queue.poll())
        repeat(40) { n -> queue.offer(ByteArray(1920) { n.toByte() }) }
        for (n in 36..39) assertArrayEquals(ByteArray(1920) { n.toByte() }, queue.next())
        assertArrayEquals(ByteArray(1920), queue.next())
        queue.offer(ByteArray(1920) { 1 })
        queue.clear()
        assertNull(queue.poll())
    }
}

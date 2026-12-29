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

    private class Stream(val request: JSONObject, val update: (AudioUpdate) -> Unit) : AudioStream {
        var starts = 0
        var closes = 0
        var paused = false
        val commands = mutableListOf<JSONObject>()

        fun report(phase: AudioPhase) = update(AudioUpdate(phase))
        fun event(data: String) = update(audioUpdate(JSONObject(data).put("type", "mobile.audio"))!!)
        override fun start() { starts++ }
        override fun setMode(mode: AudioMode) { commands.add(mode.command()) }
        override fun close() { closes++ }
        override fun pause(paused: Boolean) { this.paused = paused }
    }

    private val focus = Focus()
    private val streams = mutableListOf<Stream>()
    private val warnings = mutableListOf<String>()
    private val timers = mutableListOf<() -> Unit>()
    private val audio = SystemAudio(focus, warnings::add, schedule = { delay, task ->
        assertEquals(4000L, delay)
        timers.add(task)
    }) { request, report -> Stream(JSONObject(request), report).also(streams::add) }
    private val sources get() = audio.sources.value
    private fun JSONObject.fields() = keys().asSequence().associateWith { get(it) }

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
        assertEquals("正在收听 Windows 声音", sources.single().label)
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

    @Test fun takeoverNeedsBothCapabilitiesAndLegacyAudioAlwaysListens() {
        val caps = JSONObject().put("audio_takeover", true)
        assertFalse(Overview(caps).audioTakeover)
        assertFalse(RemoteState().onConnected(caps, false).audioTakeover)
        caps.put("system_audio", true)
        assertTrue(Overview(caps).audioTakeover)
        val active = RemoteState().onConnected(caps, false)
        assertTrue(active.audioTakeover)
        assertFalse(active.onConnected(caps, true).audioTakeover)
        for (value in listOf(null, false, 1, "true", JSONObject.NULL)) {
            caps.put("audio_takeover", value)
            assertFalse(Overview(caps).audioTakeover)
            assertFalse(active.onConnected(caps, false).audioTakeover)
        }
        audio.enable("a", "Windows", true, mode = AudioMode.TAKEOVER)
        val stream = streams.single()
        assertEquals("listen", stream.request.getString("mode"))
        stream.event("""{"state":"connected"}""")
        assertEquals(AudioMode.LISTEN, sources.single().mode)
        assertFalse(sources.single().canSwitch)
        audio.setMode("a", AudioMode.TAKEOVER)
        assertTrue(stream.commands.isEmpty())
    }

    @Test fun modeIsConfirmedByTheHostAndSwitchesOnTheSameStream() {
        audio.enable("a", "Mac", true, true)
        val stream = streams.single()
        assertEquals(mapOf("peer_id" to "a", "mode" to "listen"), stream.request.fields())
        stream.event("""{"state":"connected","mode":"listen","takeover_supported":true,"reason":null}""")
        audio.setMode("a", AudioMode.TAKEOVER)
        assertEquals(mapOf("op" to "set_audio_mode", "mode" to "takeover"), stream.commands.single().fields())
        assertEquals(AudioMode.LISTEN, sources.single().mode)
        stream.event("""{"state":"mode_changed","mode":"takeover","takeover_supported":true,"reason":null}""")
        assertEquals("已接管 Mac 声音", sources.single().label)
        assertEquals("接管中 · 电脑静音", sources.single().statusLabel)
        audio.setMode("a", AudioMode.LISTEN)
        assertEquals(mapOf("op" to "set_audio_mode", "mode" to "listen"), stream.commands.last().fields())
        stream.event("""{"state":"mode_changed","mode":"listen","takeover_supported":true,"reason":null}""")
        assertEquals(AudioMode.LISTEN, sources.single().mode)
        assertEquals(1, stream.starts)
        assertEquals(0, stream.closes)
        assertNull(sources.single().notice)
    }

    @Test fun hostDowngradesExplainWhyAndNeverRetakeOrClearANewerNotice() {
        audio.enable("a", "Mac", true, true, AudioMode.TAKEOVER)
        val stream = streams.single()
        assertEquals("takeover", stream.request.getString("mode"))
        stream.event("""{"state":"connected","mode":"takeover","takeover_supported":true}""")
        for ((reason, expected) in mapOf(
            "local_override" to "电脑端已恢复本机外放，已切回双端收听",
            "reclaimed" to "电脑端已收回扬声器，已切回双端收听",
            "busy" to "已有其他设备接管此电脑声音，当前为双端收听",
            "unsupported" to "此电脑暂不支持静音接管，当前为双端收听",
        )) {
            stream.event("""{"state":"mode_changed","mode":"listen","takeover_supported":true,"reason":"$reason"}""")
            if (timers.size > 1) timers.removeAt(0)()
            assertEquals(AudioMode.LISTEN, sources.single().mode)
            assertEquals(expected, sources.single().notice)
            assertEquals(reason != "unsupported", sources.single().canSwitch)
        }
        timers.single()()
        assertNull(sources.single().notice)
        assertTrue(stream.commands.isEmpty())
        assertEquals(0, stream.closes)
        stream.event("""{"state":"reconnecting"}""")
        assertEquals(AudioPhase.RECONNECTING, sources.single().phase)
        stream.event("""{"state":"reconnected","mode":"listen","takeover_supported":true,"reason":"busy"}""")
        assertNotNull(sources.single().notice)
        audio.setMode("a", AudioMode.TAKEOVER)
        assertNull(sources.single().notice)
        stream.event("""{"state":"stopped","code":null}""")
        timers.last()()
        assertTrue(sources.isEmpty())
        assertEquals(1, stream.closes)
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

    @Test fun connectedDiagnosticsAcceptBothBackendsAndDoNotLogPeerOrArbitraryFields() {
        val event = JSONObject().put("type", "mobile.audio").put("state", "connected")
            .put("mode", "takeover").put("takeover_supported", true)
            .put("backend", "aaudio").put("frame_samples", 240)
            .put("buffer_frames", 384).put("burst_frames", 192)
            .put("peer_id", "private").put("data", "private")
        assertEquals(AudioUpdate(AudioPhase.PLAYING, AudioMode.TAKEOVER, true), audioUpdate(event))
        assertEquals("connected backend=aaudio frame_samples=240 buffer_frames=384 burst_frames=192",
            audioDiagnostics(event))
        event.put("state", "reconnected").put("backend", "callback").put("frame_samples", 480)
        event.remove("buffer_frames")
        event.remove("burst_frames")
        assertEquals("reconnected backend=callback frame_samples=480 buffer_frames=0 burst_frames=0",
            audioDiagnostics(event))
        event.put("backend", "private").put("frame_samples", "private")
        assertFalse(audioDiagnostics(event)!!.contains("private"))
        assertNull(audioDiagnostics(event.put("state", "mode_changed")))
    }

    @Test fun compactTrackRequestsTwoBurstsAndAtLeastTwoWholeBlocks() {
        assertEquals(1920, compactBufferBytes(192, 960))
        assertEquals(3840, compactBufferBytes(192, 1920))
        assertEquals(4096, compactBufferBytes(512, 960))
        for (invalid in listOf(null, 0, -1, Int.MAX_VALUE)) {
            assertEquals(1920, compactBufferBytes(invalid, 960))
        }
    }

    @Test fun fallbackQueueAcceptsOnlyWholeBlocksAndKeepsTheNewestFour() {
        val queue = PcmQueue()
        for (size in listOf(0, 959, 961, 1919, 1921)) assertFalse(queue.offer(ByteArray(size)))
        assertNull(queue.poll())
        val frames = List(40) { n -> ByteArray(if (n % 2 == 0) 960 else 1920) { n.toByte() } }
        frames.forEach { assertTrue(queue.offer(it)) }
        frames.takeLast(4).forEach { assertSame(it, queue.poll()) }
        assertNull(queue.poll())
        queue.offer(ByteArray(960))
        queue.clear()
        assertNull(queue.poll())
    }

    @Test fun savedDefaultAudioModeRestoresTakeoverAndFallsBackToListen() {
        assertEquals(AudioMode.LISTEN, AudioMode.saved(null))
        assertEquals(AudioMode.LISTEN, AudioMode.saved("listen"))
        assertEquals(AudioMode.LISTEN, AudioMode.saved("unknown"))
        assertEquals(AudioMode.TAKEOVER, AudioMode.saved("takeover"))

        audio.enable("mac", "MacBook", supported = true, takeoverSupported = true, mode = AudioMode.TAKEOVER)
        assertEquals("takeover", streams.last().request.getString("mode"))
        audio.enable("win", "Windows", supported = true, takeoverSupported = false, mode = AudioMode.TAKEOVER)
        assertEquals("listen", streams.last().request.getString("mode"))
    }
}

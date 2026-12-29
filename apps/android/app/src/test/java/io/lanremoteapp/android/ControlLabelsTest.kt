package io.lanremoteapp.android

import org.junit.Assert.assertEquals
import org.junit.Test

class ControlLabelsTest {
    @Test fun gestureTitlesKeepExistingModeIdentities() {
        assertEquals("单指滑动", GestureMode.SCROLL.title)
        assertEquals("触控板", GestureMode.TRACKPAD.title)
        assertEquals("直触", GestureMode.DIRECT.title)
    }

    @Test fun compactAudioStatusDoesNotReportPausedOrConnectingSourcesAsPlaying() {
        val source = AudioSource("id", "电脑", AudioPhase.PLAYING)
        assertEquals("收听中", source.statusLabel)
        assertEquals("连接中", source.copy(phase = AudioPhase.CONNECTING).statusLabel)
        assertEquals("重连中", source.copy(phase = AudioPhase.RECONNECTING).statusLabel)
        assertEquals("已暂停", source.copy(phase = AudioPhase.PAUSED).statusLabel)
    }

    @Test fun layoutTileReflectsTheSelectedWindowIncludingACommittedRestore() {
        val layout = AdaptiveWindows(enabled = true, supported = true, preset = FieldDensity.COMPACT)
            .event(1, "paused_local").event(2, "unsupported_fullscreen").event(3, "restored")
        assertEquals("已暂停", layout.description(1))
        assertEquals("原生全屏", layout.description(2))
        assertEquals("原尺寸", layout.description(3))
        assertEquals("自适应 · 85%", layout.description(4))
        assertEquals("原尺寸", layout.disconnected().description(4))
    }
}

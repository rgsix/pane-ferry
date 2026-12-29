package io.lanremoteapp.android.nativebridge

import androidx.annotation.Keep

@Keep
object NativeBridge {
    init { System.loadLibrary("paneferry_mobile") }

    @Keep
    interface Callbacks {
        @Keep fun onEvent(eventJson: String)
        @Keep fun onVideoFrame(metaJson: String, annexB: ByteArray)
    }

    @Keep
    interface AudioCallbacks {
        @Keep fun onEvent(eventJson: String)
        @Keep fun onAudioFrame(pcm: ByteArray)
    }

    @Keep external fun nativeCreate(stateDir: String, deviceName: String): Long
    @Keep external fun nativeClient(client: Long, requestJson: String): String
    @Keep external fun nativeOpenWindow(client: Long, requestJson: String, callbacks: Callbacks): Long
    @Keep external fun nativeOpenDisplay(client: Long, peerId: String, offer: String, callbacks: Callbacks): Long
    @Keep external fun nativeOpenAudio(client: Long, peerId: String, callbacks: AudioCallbacks): Long
    @Keep external fun nativeCommand(session: Long, requestJson: String): String
    @Keep external fun nativeClose(handle: Long)
}

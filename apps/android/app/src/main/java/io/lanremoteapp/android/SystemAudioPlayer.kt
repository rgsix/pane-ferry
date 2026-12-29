package io.lanremoteapp.android

import android.app.Application
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRouting
import android.media.AudioTrack
import android.net.wifi.WifiManager
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.os.SystemClock
import android.util.Log
import io.lanremoteapp.android.nativebridge.NativeBridge
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit

/** One IO owner for native open, focus and mode commands, and close. */
internal class AudioCommands {
    // Focus and mode changes are independent. Conflation could swallow a pause.
    private val pending = Channel<JSONObject>(Channel.UNLIMITED)

    fun setMode(mode: AudioMode) { pending.trySend(mode.command()) }
    fun pause(paused: Boolean) { pending.trySend(op("set_audio_paused").put("paused", paused)) }
    fun close() = pending.cancel()

    suspend fun <L : Any> play(
        acquire: () -> L?,
        release: (L) -> Unit,
        open: () -> Long,
        send: (Long, JSONObject) -> Unit,
        closeHandle: (Long) -> Unit,
    ) {
        withStreamingWifiLock(acquire, release) {
            val handle = open()
            check(handle > 0L) { "audio_open_failed" }
            try {
                while (true) {
                    val command = pending.receiveCatching().getOrNull() ?: break
                    send(handle, command)
                }
            } finally {
                closeHandle(handle)
            }
        }
    }
}

/** JNI fallback only. Keep complete 5 or 10 ms blocks and never wait on the driver here. */
internal class PcmQueue {
    private val blocks = ArrayBlockingQueue<ByteArray>(4)

    fun offer(pcm: ByteArray): Boolean {
        if (pcm.size != 960 && pcm.size != 1920) return false
        while (!blocks.offer(pcm)) blocks.poll()
        return true
    }

    fun poll(waitMs: Long = 0): ByteArray? = blocks.poll(waitMs, TimeUnit.MILLISECONDS)
    fun clear() = blocks.clear()
}

internal fun compactBufferBytes(burstFrames: Int?, blockBytes: Int): Int {
    val burst = burstFrames?.takeIf { it in 1..Int.MAX_VALUE / 8 } ?: 192
    return maxOf(2 * burst * 4, 2 * blockBytes)
}

internal fun audioDiagnostics(event: JSONObject): String? {
    if (event.optString("type") != "mobile.audio") return null
    val state = event.optString("state")
    if (state != "connected" && state != "reconnected") return null
    val backend = when (event.optString("backend")) {
        "aaudio" -> "aaudio"
        "callback" -> "callback"
        else -> "unknown"
    }
    return "$state backend=$backend frame_samples=${event.optInt("frame_samples")}" +
        " buffer_frames=${event.optInt("buffer_frames")} burst_frames=${event.optInt("burst_frames")}"
}

internal class SystemAudioPlayer(
    private val app: Application,
    private val request: String,
    private val attributes: AudioAttributes,
    private val report: (AudioUpdate) -> Unit,
) : AudioStream, NativeBridge.AudioCallbacks {
    private val main = Handler(Looper.getMainLooper())
    private val commands = AudioCommands()
    @Volatile private var fallback: PcmQueue? = null
    @Volatile private var paused = false
    @Volatile private var closed = false

    override fun start() {
        CoroutineScope(Dispatchers.IO).launch {
            if (closed) return@launch
            try {
                commands.play(
                    acquire = { acquireStreamingWifiLock(app) },
                    release = WifiManager.WifiLock::release,
                    open = { PaneFerryClient.openAudioOnIo(app, request, this@SystemAudioPlayer) },
                    send = { handle, command -> PaneFerryClient.commandOnIo(handle, command) },
                    closeHandle = PaneFerryClient::closeOnIo,
                )
            } catch (_: Exception) {
                if (!closed) main.post { report(AudioUpdate(AudioPhase.FAILED)) }
            } finally {
                close()
            }
        }
    }

    override fun setMode(mode: AudioMode) = commands.setMode(mode)

    @Synchronized
    override fun close() {
        if (closed) return
        closed = true
        commands.close()
        invalidate()
    }

    @Synchronized
    override fun pause(paused: Boolean) {
        if (closed) return
        this.paused = paused
        commands.pause(paused)
        invalidate()
    }

    @Synchronized
    private fun invalidate(queue: PcmQueue? = fallback) {
        if (fallback !== queue) return
        fallback = null
        queue?.clear()
    }

    // AAudio has no PCM callbacks. Create neither a Java queue nor a writer
    // until native output actually falls back, even on a mid-stream reroute.
    @Synchronized
    override fun onAudioFrame(pcm: ByteArray) {
        if (closed || paused) return
        val queue = fallback ?: PcmQueue()
        if (!queue.offer(pcm) || fallback != null) return
        fallback = queue
        val blockBytes = pcm.size
        try {
            Thread({ run(queue, blockBytes) }, "PaneFerry-AudioTrack").start()
        } catch (_: RuntimeException) {
            failOutput(queue)
        }
    }

    override fun onEvent(eventJson: String) {
        if (closed) return
        val event = JSONObject(eventJson)
        val update = audioUpdate(event) ?: return
        audioDiagnostics(event)?.let { Log.i("PaneFerryAudio", it) }
        when (update.phase) {
            AudioPhase.RECONNECTING -> invalidate()
            AudioPhase.FAILED, AudioPhase.UNSUPPORTED -> close()
            else -> Unit // Mode changes preserve both the track and queued PCM.
        }
        main.post { report(update) }
    }

    private fun run(queue: PcmQueue, blockBytes: Int) {
        try {
            if (fallback !== queue) return
            try {
                Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO)
            } catch (_: SecurityException) {
                // Devices may restrict scheduling priority for ordinary apps.
            }
            play(queue, blockBytes)
        } catch (_: Exception) {
            failOutput(queue)
        }
    }

    @Synchronized
    private fun failOutput(queue: PcmQueue) {
        if (fallback !== queue) return
        close()
        main.post { report(AudioUpdate(AudioPhase.FAILED)) }
    }

    private fun track(blockBytes: Int): AudioTrack {
        val stereo = AudioFormat.CHANNEL_OUT_STEREO
        val pcm = AudioFormat.ENCODING_PCM_16BIT
        val format = AudioFormat.Builder().setSampleRate(48000).setChannelMask(stereo).setEncoding(pcm).build()
        val burst = app.getSystemService(AudioManager::class.java)
            ?.getProperty(AudioManager.PROPERTY_OUTPUT_FRAMES_PER_BUFFER)?.toIntOrNull()
        fun builder(bytes: Int) = AudioTrack.Builder()
            .setAudioAttributes(attributes)
            .setAudioFormat(format)
            .setTransferMode(AudioTrack.MODE_STREAM)
            .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            .setBufferSizeInBytes(bytes)

        val compact = builder(compactBufferBytes(burst, blockBytes))
        return try {
            compact.build()
        } catch (_: RuntimeException) {
            val minimum = AudioTrack.getMinBufferSize(48000, stereo, pcm)
            check(minimum > 0)
            builder(maxOf(minimum, 2 * blockBytes)).build()
        }
    }

    // A queue belongs to one output generation. Invalidating it discards
    // pending PCM and the next frame builds a track for the current route.
    private fun play(queue: PcmQueue, blockBytes: Int) {
        val track = track(blockBytes)
        var deviceId: Int? = null
        val routing = AudioRouting.OnRoutingChangedListener { route ->
            val next = route.routedDevice?.id
            if (deviceId != null && deviceId != next) invalidate(queue)
            deviceId = next
        }
        try {
            check(track.state == AudioTrack.STATE_INITIALIZED)
            if (fallback !== queue) return
            track.addOnRoutingChangedListener(routing, main)
            track.play()
            while (fallback === queue) {
                // Wake on arrival, with a short timeout only to observe teardown.
                val frame = queue.poll(5) ?: continue
                var offset = 0
                val deadline = SystemClock.elapsedRealtime() + 100
                while (offset < frame.size && fallback === queue) {
                    val count = track.write(frame, offset, frame.size - offset, AudioTrack.WRITE_NON_BLOCKING)
                    when {
                        count == AudioTrack.ERROR_DEAD_OBJECT -> {
                            invalidate(queue)
                            return
                        }
                        count < 0 -> error("audio_output_failed")
                        count == 0 -> {
                            check(SystemClock.elapsedRealtime() < deadline)
                            Thread.sleep(2)
                        }
                        else -> offset += count
                    }
                }
            }
        } finally {
            try {
                track.removeOnRoutingChangedListener(routing)
                if (track.playState == AudioTrack.PLAYSTATE_PLAYING) {
                    track.pause()
                    track.flush()
                }
            } finally {
                track.release()
            }
        }
    }
}

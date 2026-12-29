package io.lanremoteapp.android

import android.app.Application
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioRouting
import android.media.AudioTrack
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.os.SystemClock
import io.lanremoteapp.android.nativebridge.NativeBridge
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

// The track holds at least two 10 ms blocks. Allow half a block of JNI
// scheduling jitter before inserting silence. A timeout must not shift every
// subsequent deadline, and draining a burst must not build up a long wait.
internal class PcmClock(startMs: Long) {
    private var deadlineMs = startMs + 5

    fun waitForNext(nowMs: Long): Long {
        deadlineMs = (deadlineMs + 10).coerceIn(nowMs, nowMs + 15)
        return deadlineMs - nowMs
    }
}

/** JNI delivers complete 10 ms blocks. Never wait on a slow audio device in that callback. */
internal class PcmQueue {
    companion object {
        const val BYTES = 480 * 2 * 2
        private val silence = ByteArray(BYTES)
    }

    private val blocks = ArrayBlockingQueue<ByteArray>(4)

    fun offer(pcm: ByteArray) {
        if (pcm.size != BYTES) return
        while (!blocks.offer(pcm)) blocks.poll()
    }

    fun poll(waitMs: Long = 0): ByteArray? = blocks.poll(waitMs, TimeUnit.MILLISECONDS)
    fun next(waitMs: Long = 0): ByteArray = poll(waitMs) ?: silence
    fun clear() = blocks.clear()
}

internal class SystemAudioPlayer(
    private val app: Application,
    private val request: String,
    private val attributes: AudioAttributes,
    private val report: (AudioUpdate) -> Unit,
) : AudioStream, NativeBridge.AudioCallbacks {
    private val main = Handler(Looper.getMainLooper())
    private val queue = PcmQueue()
    private val modes = Channel<AudioMode>(Channel.CONFLATED)
    private val revision = AtomicLong()
    @Volatile private var paused = false
    @Volatile private var closed = false

    override fun start() {
        // One IO owner serializes open, mode changes and close. Callbacks can
        // precede open's return, and close must not wait on the output driver.
        CoroutineScope(Dispatchers.IO).launch {
            var handle = 0L
            try {
                if (closed) return@launch
                handle = PaneFerryClient.openAudioOnIo(app, request, this@SystemAudioPlayer)
                if (closed) return@launch
                Thread(::run, "PaneFerry-AudioTrack").start()
                for (mode in modes) {
                    if (closed) break
                    PaneFerryClient.commandOnIo(handle, mode.command())
                }
            } catch (_: Exception) {
                if (!closed) main.post { report(AudioUpdate(AudioPhase.FAILED)) }
            } finally {
                close()
                if (handle != 0L) PaneFerryClient.closeOnIo(handle)
            }
        }
    }

    override fun setMode(mode: AudioMode) {
        modes.trySend(mode)
    }

    @Synchronized
    override fun close() {
        if (closed) return
        closed = true
        modes.cancel()
        invalidate()
    }

    @Synchronized
    override fun pause(paused: Boolean) {
        this.paused = paused
        invalidate()
    }

    private fun invalidate() {
        revision.incrementAndGet()
        queue.clear()
    }

    @Synchronized
    override fun onAudioFrame(pcm: ByteArray) {
        if (!closed && !paused) queue.offer(pcm)
    }

    override fun onEvent(eventJson: String) {
        if (closed) return
        val update = audioUpdate(JSONObject(eventJson)) ?: return
        when (update.phase) {
            AudioPhase.RECONNECTING -> invalidate()
            AudioPhase.FAILED, AudioPhase.UNSUPPORTED -> close()
            else -> Unit // Mode changes preserve both the track and queued PCM.
        }
        main.post { report(update) }
    }

    private fun run() {
        try {
            if (closed) return
            try {
                Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO)
            } catch (_: SecurityException) {
                // Devices may restrict scheduling priority for ordinary apps.
            }
            while (!closed) {
                val generation = revision.get()
                val first = queue.poll(20) ?: continue
                if (paused || generation != revision.get()) continue
                play(generation, first)
            }
        } catch (_: Exception) {
            if (!closed) main.post { report(AudioUpdate(AudioPhase.FAILED)) }
        } finally {
            close()
        }
    }

    private fun track(): AudioTrack {
        val stereo = AudioFormat.CHANNEL_OUT_STEREO
        val pcm = AudioFormat.ENCODING_PCM_16BIT
        val minimum = AudioTrack.getMinBufferSize(48000, stereo, pcm)
        check(minimum > 0)
        val format = AudioFormat.Builder().setSampleRate(48000).setChannelMask(stereo).setEncoding(pcm).build()
        return AudioTrack.Builder()
            .setAudioAttributes(attributes)
            .setAudioFormat(format)
            .setTransferMode(AudioTrack.MODE_STREAM)
            .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            .setBufferSizeInBytes(maxOf(minimum, 2 * PcmQueue.BYTES))
            .build()
    }

    // Only this thread touches the track. A route change discards old PCM and
    // rebuilds against the new default output without reopening the QUIC stream.
    private fun play(generation: Long, first: ByteArray) {
        val track = track()
        var deviceId: Int? = null
        val routing = AudioRouting.OnRoutingChangedListener { route ->
            if (generation == revision.get()) {
                val next = route.routedDevice?.id
                if (deviceId != null && deviceId != next) invalidate()
                deviceId = next
            }
        }
        try {
            check(track.state == AudioTrack.STATE_INITIALIZED)
            track.addOnRoutingChangedListener(routing, main)
            track.play()
            val clock = PcmClock(SystemClock.elapsedRealtime())
            var frame = first
            while (!closed && generation == revision.get()) {
                var offset = 0
                val deadline = SystemClock.elapsedRealtime() + 100
                while (offset < frame.size && !closed && generation == revision.get()) {
                    // Even a stalled driver cannot hold the native handle indefinitely.
                    val count = track.write(frame, offset, frame.size - offset, AudioTrack.WRITE_NON_BLOCKING)
                    when {
                        count == AudioTrack.ERROR_DEAD_OBJECT -> {
                            invalidate()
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
                if (generation == revision.get()) frame = queue.next(clock.waitForNext(SystemClock.elapsedRealtime()))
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

package io.lanremoteapp.android

import android.app.Application
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.widget.Toast
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow

internal enum class AudioPhase { CONNECTING, PLAYING, RECONNECTING, PAUSED, FAILED, UNSUPPORTED }

internal data class AudioSource(val id: String, val name: String, val phase: AudioPhase) {
    val label get() = when (phase) {
        AudioPhase.CONNECTING -> "正在连接 ${name} 的系统声音"
        AudioPhase.PLAYING -> "正在接收 ${name} 的系统声音"
        AudioPhase.RECONNECTING -> "${name} 的系统声音已断开，正在重连"
        AudioPhase.PAUSED -> "${name} 的系统声音已暂停"
        else -> "${name} 的系统声音不可用"
    }
}

internal interface AudioStream {
    fun start()
    fun pause(paused: Boolean)
    fun close()
}

internal interface MediaFocus {
    fun acquire(pause: (Boolean) -> Unit, stop: () -> Unit): Boolean
    fun release()
}

/** Main-thread owner. Changing the selected computer or video window is not a playback command. */
internal class SystemAudio(
    private val focus: MediaFocus,
    private val warn: (String) -> Unit,
    private val create: (String, (AudioPhase) -> Unit) -> AudioStream,
) {
    private class Playing(var source: AudioSource) {
        lateinit var stream: AudioStream
    }

    private val players = linkedMapOf<String, Playing>()
    private val current = MutableStateFlow<List<AudioSource>>(emptyList())
    val sources = current.asStateFlow()
    private var paused = false

    fun enable(id: String, name: String, supported: Boolean) {
        if (!supported || id in players) return
        if (players.isEmpty() && !focus.acquire(::pause, ::stopAll)) {
            warn("无法取得音频焦点，请稍后重试")
            return
        }
        val player = Playing(AudioSource(id, name, AudioPhase.CONNECTING))
        player.stream = create(id) { phase ->
            // A closing worker may report stopped after the same peer was re-enabled.
            if (players[id] === player) {
                if (phase == AudioPhase.FAILED || phase == AudioPhase.UNSUPPORTED) {
                    stop(id)
                    warn(if (phase == AudioPhase.UNSUPPORTED) "电脑暂不支持系统声音，请刷新工作台"
                        else "电脑声音已停止，请检查网络和播放设备后重试")
                } else {
                    player.source = player.source.copy(phase = phase)
                    publish()
                }
            }
        }
        players[id] = player
        publish()
        if (paused) player.stream.pause(true)
        player.stream.start()
    }

    fun stop(id: String) {
        val player = players.remove(id) ?: return
        player.stream.close()
        if (players.isEmpty()) {
            paused = false
            focus.release()
        }
        publish()
    }

    fun stopAll() = players.keys.toList().forEach(::stop)

    fun keepPaired(ids: Set<String>) = players.keys.filterNot(ids::contains).forEach(::stop)

    private fun pause(value: Boolean) {
        if (paused == value || players.isEmpty()) return
        paused = value
        players.values.forEach { it.stream.pause(value) }
        publish()
    }

    private fun publish() {
        current.value = players.values.map {
            if (paused) it.source.copy(phase = AudioPhase.PAUSED) else it.source
        }
    }
}

class PaneFerryApplication : Application(), DefaultLifecycleObserver {
    internal val audio by lazy {
        val attributes = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()
        SystemAudio(AndroidMediaFocus(this, attributes),
            { Toast.makeText(this, it, Toast.LENGTH_SHORT).show() },
        ) { id, report -> SystemAudioPlayer(this, id, attributes, report) }
    }

    override fun onCreate() {
        super<Application>.onCreate()
        ProcessLifecycleOwner.get().lifecycle.addObserver(this)
    }

    // Process lifecycle survives rotation and moving between activities. There
    // is no background audio service or persisted permission to resume listening.
    override fun onStop(owner: LifecycleOwner) = audio.stopAll()
}

internal val Context.systemAudio get() = (applicationContext as PaneFerryApplication).audio

private class AndroidMediaFocus(
    private val app: Application,
    private val attributes: AudioAttributes,
) : MediaFocus {
    private val manager = app.getSystemService(AudioManager::class.java)
    private var request: AudioFocusRequest? = null
    private var receiver: BroadcastReceiver? = null

    override fun acquire(pause: (Boolean) -> Unit, stop: () -> Unit): Boolean {
        val audio = manager ?: return false
        lateinit var next: AudioFocusRequest
        val listener = AudioManager.OnAudioFocusChangeListener { change ->
            if (request === next) when (change) {
                AudioManager.AUDIOFOCUS_LOSS -> stop()
                AudioManager.AUDIOFOCUS_LOSS_TRANSIENT, AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> pause(true)
                AudioManager.AUDIOFOCUS_GAIN -> pause(false)
            }
        }
        next = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(attributes)
            .setWillPauseWhenDucked(true)
            .setOnAudioFocusChangeListener(listener, Handler(Looper.getMainLooper()))
            .build()
        val noisy = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                // Do not let private audio spill onto the speaker after unplugging a headset.
                if (request === next && intent.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY) stop()
            }
        }
        return try {
            if (audio.requestAudioFocus(next) != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) return false
            request = next
            val filter = IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY)
            if (Build.VERSION.SDK_INT >= 33) app.registerReceiver(noisy, filter, Context.RECEIVER_NOT_EXPORTED)
            else app.registerReceiver(noisy, filter)
            receiver = noisy
            true
        } catch (_: RuntimeException) {
            release()
            false
        }
    }

    override fun release() {
        val old = request
        request = null
        receiver?.let { runCatching { app.unregisterReceiver(it) } }
        receiver = null
        if (old != null) runCatching { manager?.abandonAudioFocusRequest(old) }
    }
}

package io.lanremoteapp.android

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.util.JsonReader
import android.view.Surface
import android.view.SurfaceHolder
import java.io.StringReader
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread

/** All codec access, including release and output draining, belongs to one background thread. */
internal class H264SurfaceDecoder(private val listener: Listener) : SurfaceHolder.Callback {
    interface Listener {
        fun acknowledge(frameId: Long, generation: CodecGeneration)
        fun requestKeyframe(windowId: Long)
        fun picture(target: VideoTarget?)
        fun failed(code: String)
        fun ready()
    }

    private val inbox = FrameQueue(capacity = 12)
    private val stopped = AtomicBoolean()
    private val attached = AtomicReference<Surface?>(null)
    private var surface: Surface? = null
    private var target: VideoTarget? = null
    private var gate: FrameGate? = null
    private var codec: MediaCodec? = null
    private val output = MediaCodec.BufferInfo()
    private val outputs = CodecOutputs()
    private var pts = 0L
    private var visible = false
    private var failures = 0
    private var lowLatency = true
    private var requestSent = false

    fun current(generation: CodecGeneration) =
        outputs.generation === generation && generation.queueEpoch == inbox.generation

    init {
        thread(name = "PaneFerry-AVC") {
            try {
                while (!stopped.get()) {
                    when (val item = inbox.poll(if (outputs.pendingCount == 0) 250 else 3)) {
                        is FrameQueue.Control -> item.action()
                        is FrameQueue.Frame -> if (item.generation == inbox.generation) decode(item)
                        FrameQueue.Loss -> recover()
                        null -> Unit
                    }
                    if (outputs.pendingCount > 0) {
                        try {
                            drain()
                        } catch (_: RuntimeException) {
                            brokenCodec()
                        }
                    }
                }
            } catch (_: Exception) {
                listener.failed("invalid_protocol")
            } finally {
                release()
            }
        }
    }

    fun enqueue(meta: String, bytes: ByteArray) {
        if (!stopped.get() && !inbox.offer(meta, bytes)) listener.failed("input_queue_full")
    }

    fun post(action: () -> Unit) {
        if (!stopped.get() && !inbox.post(action)) listener.failed("input_queue_full")
    }

    fun invalidate() {
        inbox.invalidate()
    }

    fun stop() {
        stopped.set(true)
        attached.set(null)
        invalidate()
        inbox.post {}
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        val next = holder.surface
        attached.set(next)
        post {
            if (attached.get() !== next) return@post
            surface = next
            listener.ready()
            refresh()
        }
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) = Unit

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        if (!attached.compareAndSet(holder.surface, null)) return
        invalidate()
        post {
            surface = null
            reset()
        }
    }

    // Called on this worker from an ordered control event, before any frame of the new geometry.
    fun select(next: VideoTarget?, forceRefresh: Boolean = false) {
        if (next == target && !forceRefresh) return
        target = next
        reset()
        if (forceRefresh) refresh()
    }

    private fun reset() {
        release()
        gate = target?.let(::FrameGate)
        requestSent = false
        failures = 0
        visible = false
        listener.picture(null)
    }

    private fun refresh() {
        val window = target ?: return
        if (!requestSent && surface != null && attached.get() === surface) {
            requestSent = true
            listener.requestKeyframe(window.windowId)
        }
    }

    private fun recover() {
        gate?.lost()
        // A same-stream IDR can reuse the flushed codec, but must start a
        // fresh feedback generation after the queue invalidated its backlog.
        outputs.reset()
        val active = codec
        if (active != null) {
            try {
                active.flush()
            } catch (_: RuntimeException) {
                release()
            }
        }
        // The frame lost during congestion may itself have been the requested IDR.
        requestSent = false
        refresh()
    }

    private fun brokenCodec() {
        lowLatency = false
        release()
        recover()
        if (surface?.isValid == true && ++failures >= 3) listener.failed("decoder_failed")
    }

    private fun release() {
        outputs.reset()
        val old = codec
        codec = null
        try {
            old?.release()
        } catch (_: IllegalStateException) {
            // The codec service may have disconnected during a surface transition.
        }
    }

    private fun create(size: Dimensions, destination: Surface, packet: ByteArray, fast: Boolean): MediaCodec {
        val format = MediaFormat.createVideoFormat("video/avc", size.encodedWidth, size.encodedHeight)
        format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxOf(1024 * 1024, packet.size))
        if (fast) {
            if (Build.VERSION.SDK_INT >= 30) format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            format.setInteger(MediaFormat.KEY_PRIORITY, 0)
            format.setInteger(MediaFormat.KEY_OPERATING_RATE, 120)
            // Qualcomm legacy OMX AVC decoders ignore KEY_LOW_LATENCY without these vendor hints
            // and otherwise hold 8+ frames in the DPB reorder buffer.
            format.setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
            format.setInteger("vendor.qti-ext-dec-picture-order.enable", 1)
        }
        parameterSets(packet).forEach { (key, data) -> format.setByteBuffer(key, data) }
        val decoder = MediaCodec.createDecoderByType("video/avc")
        try {
            decoder.configure(format, destination, null, 0)
            decoder.start()
            return decoder
        } catch (e: Exception) {
            decoder.release()
            throw e
        }
    }

    private fun start(size: Dimensions, destination: Surface, packet: ByteArray): MediaCodec {
        if (lowLatency) {
            try {
                return create(size, destination, packet, true)
            } catch (_: Exception) {
                lowLatency = false
            }
        }
        return create(size, destination, packet, false)
    }

    private fun decode(frame: FrameQueue.Frame) {
        val destination = surface ?: return
        if (attached.get() !== destination || !destination.isValid) return
        val gate = gate ?: return
        val meta = FrameMeta(frame.meta)
        val size = meta.stream.target.size
        if (meta.stream.target != target || meta.encodedWidth != size.encodedWidth ||
            meta.encodedHeight != size.encodedHeight) return
        val next = meta.stream
        val key = meta.key
        val changed = gate.stream != next
        if (!gate.accept(next, key)) {
            if (gate.needsKeyframe) refresh()
            return
        }
        if (changed) release()
        if (key) requestSent = false
        try {
            val decoder = codec ?: start(size, destination, frame.bytes).also { codec = it }
            drain()
            val slot = decoder.dequeueInputBuffer(10_000)
            val buffer = if (slot >= 0) decoder.getInputBuffer(slot) else null
            if (buffer == null || buffer.capacity() < frame.bytes.size || outputs.pendingCount >= 32) {
                recover()
                return
            }
            if (frame.generation != inbox.generation || attached.get() !== destination) {
                recover()
                return
            }
            buffer.clear()
            buffer.put(frame.bytes)
            pts += 16_667
            decoder.queueInputBuffer(slot, 0, frame.bytes.size, pts, if (key) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0)
            outputs.submitted(pts, meta.frameId, frame.generation)
            drain()
        } catch (_: Exception) {
            brokenCodec()
        }
    }

    private fun drain() {
        val decoder = codec ?: return
        val token = outputs.generation ?: return
        while (true) {
            val index = decoder.dequeueOutputBuffer(output, 0)
            if (index == MediaCodec.INFO_TRY_AGAIN_LATER) break
            if (index < 0) continue // Format or buffer set changed.
            outputs.dequeued(index, output.presentationTimeUs, output.size, output.flags)
        }
        if (!outputs.hasReady) return
        val rendered = outputs.releaseBatch(
            current = { current(token) && attached.get() === surface && surface?.isValid == true },
            release = decoder::releaseOutputBuffer,
            acknowledge = { listener.acknowledge(it, token) },
        )
        if (rendered) {
            if (!visible) listener.picture(target)
            failures = 0
            visible = true
        }
    }
}

/**
 * Match decoder output by PTS, even for streams without feedback IDs.
 * Only the codec thread mutates the batch. The command loop checks generation.
 */
internal class CodecOutputs {
    private class Buffer(val index: Int, val picture: Boolean, val frameId: Long?)
    private val pending = mutableMapOf<Long, Long?>()
    private val ready = ArrayList<Buffer>(4)
    val pendingCount get() = pending.size
    val hasReady get() = ready.isNotEmpty()
    @Volatile var generation: CodecGeneration? = null
        private set

    fun reset() {
        generation = null
        pending.clear()
        ready.clear()
    }

    fun submitted(pts: Long, frameId: Long?, epoch: Long) {
        if (generation == null) generation = CodecGeneration(epoch)
        pending[pts] = frameId
    }

    fun dequeued(index: Int, pts: Long, size: Int, flags: Int) {
        // Config buffers can share a PTS with a later picture. An empty
        // output for an actual input retires it without claiming a picture.
        val matched = flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG == 0 && pending.containsKey(pts)
        val id = if (matched) pending.remove(pts) else null
        ready.add(Buffer(index, matched && size > 0, if (size > 0) id else null))
    }

    fun releaseBatch(current: () -> Boolean, release: (Int, Boolean) -> Unit, acknowledge: (Long) -> Unit): Boolean {
        val newest = ready.lastOrNull { it.picture }
        var rendered = false
        for (buffer in ready) {
            val render = buffer === newest && current()
            release(buffer.index, render)
            if (render) rendered = true
        }
        // Release to the Surface before sending feedback for the whole batch.
        // Surface destruction or reconnection can invalidate it during release.
        val presented = rendered && current()
        if (presented) for (buffer in ready) buffer.frameId?.let(acknowledge)
        ready.clear()
        return presented
    }
}

// Android's JSONObject parses overflowing integers as doubles. Read the numeric lexeme
// directly so two distinct UInt64 stream IDs never collapse to Long.MAX_VALUE.
private class FrameMeta(json: String) {
    val stream: Stream
    var frameId: Long? = null
    var key = false
    var encodedWidth = 0
    var encodedHeight = 0

    init {
        var id = 0L
        var revision = 0L
        var streamId = 0L
        var width = 0
        var height = 0
        JsonReader(StringReader(json)).use { reader ->
            reader.beginObject()
            while (reader.hasNext()) {
                when (reader.nextName()) {
                    "window_id" -> id = reader.nextLong()
                    "geometry_revision" -> revision = reader.nextLong()
                    "stream_id" -> streamId = streamBits(reader.nextString())
                    "frame_id" -> frameId = reader.nextLong()
                    "key_frame" -> key = reader.nextBoolean()
                    "width" -> width = reader.nextInt()
                    "height" -> height = reader.nextInt()
                    "encoded_width" -> encodedWidth = reader.nextInt()
                    "encoded_height" -> encodedHeight = reader.nextInt()
                    else -> reader.skipValue()
                }
            }
            reader.endObject()
        }
        stream = Stream(VideoTarget(id, revision, Dimensions(width, height)), streamId)
    }
}

// The Rust receiver has validated the Annex B access unit and bounded each parameter set.
// Give AVC decoders separate, four-byte-prefixed codec-specific data even with 3-byte start codes.
internal fun parameterSets(packet: ByteArray): Map<String, ByteBuffer> {
    val result = mutableMapOf<String, ByteBuffer>()
    var start = -1
    var i = 0
    while (i <= packet.size) {
        val end = i == packet.size
        if (end || (i + 2 < packet.size && packet[i] == 0.toByte() &&
                packet[i + 1] == 0.toByte() && packet[i + 2] == 1.toByte())) {
            if (start >= 0 && start < i) {
                val kind = packet[start].toInt() and 31
                if (kind == 7 || kind == 8) {
                    val limit = if (packet[i - 1] == 0.toByte()) i - 1 else i
                    val bytes = ByteBuffer.allocate(4 + limit - start)
                    bytes.putInt(1).put(packet, start, limit - start)
                    bytes.flip()
                    result["csd-${kind - 7}"] = bytes
                }
            }
            if (end || result.size == 2) break
            start = i + 3
            if (start < packet.size && packet[start].toInt() and 31 in 1..5) break
            i = start
        } else {
            i++
        }
    }
    return result
}

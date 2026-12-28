package io.lanremoteapp.android

import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.Semaphore
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

internal data class VideoTarget(val windowId: Long, val revision: Long, val size: Dimensions)
internal data class Stream(val target: VideoTarget, val streamId: Long)

// Use identity equality for codec lifetimes, even if a publisher reuses all of the IDs.
internal class CodecGeneration(val queueEpoch: Long)

// macOS uses random UInt64 stream IDs. Preserve the entire bit pattern, including the sign bit.
internal fun streamBits(decimal: String): Long = decimal.toULong().toLong()

/** One instance per connection/selected window. The codec thread owns this state. */
internal class FrameGate(private val target: VideoTarget) {
    var stream: Stream? = null
        private set
    var needsKeyframe = true
        private set
    private val retired = LinkedHashSet<Long>()

    fun lost() {
        needsKeyframe = true
    }

    fun accept(next: Stream, key: Boolean): Boolean {
        if (next.target != target || next.streamId in retired) return false
        val previous = stream
        if (next != previous) {
            if (!key) return false
            if (previous != null) {
                retired.add(previous.streamId)
                if (retired.size > 32) retired.remove(retired.first())
            }
            stream = next
        }
        if (needsKeyframe && !key) return false
        needsKeyframe = false
        return true
    }
}

/**
 * Keep control events ordered with the frames they describe, but reserve space for them
 * even at video saturation. Never block a JNI producer or keep an unbounded byte array list.
 */
internal class FrameQueue(capacity: Int = 16) {
    sealed interface Item
    class Frame(val meta: String, val bytes: ByteArray, val generation: Long) : Item
    class Control(val action: () -> Unit) : Item
    object Loss : Item

    private val queue = LinkedBlockingQueue<Item>(128 + capacity)
    private val slots = Semaphore(capacity)
    private val epoch = AtomicLong(0)
    private val lossQueued = AtomicBoolean()
    val generation get() = epoch.get()

    fun post(action: () -> Unit) = queue.offer(Control(action))
    fun invalidate() = epoch.incrementAndGet()

    fun offer(meta: String, bytes: ByteArray): Boolean {
        if (slots.tryAcquire()) {
            if (queue.offer(Frame(meta, bytes, generation))) return true
            slots.release()
        }
        invalidate()
        return !lossQueued.compareAndSet(false, true) || queue.offer(Loss)
    }

    fun poll(timeoutMs: Long): Item? {
        val item = queue.poll(timeoutMs, TimeUnit.MILLISECONDS)
        if (item is Frame) slots.release()
        if (item === Loss) lossQueued.set(false)
        return item
    }
}

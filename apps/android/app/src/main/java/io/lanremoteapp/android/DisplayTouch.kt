package io.lanremoteapp.android

import kotlin.math.abs
import kotlin.math.hypot

internal data class DisplayPointer(val pixel: Pixel, val button: Int, val pressed: Boolean) {
    fun command() = op("send_pointer").put("window_id", 1)
        .put("x", pixel.x.toInt()).put("y", pixel.y.toInt())
        .put("button", button).put("pressed", pressed)
}

internal enum class ToolbarTap { SHOW, TOGGLE }

// A disappearing Surface may still need a final up. Never transfer that up,
// or any other part of the gesture, to another connection or touch grant.
internal fun RemoteState.acceptsDisplayPointer(origin: RemoteState, pointer: DisplayPointer): Boolean {
    if (!origin.canTouchDisplay || !connected || epoch != origin.epoch || extension?.inputEnabled != true ||
        extension.generation != origin.extension?.generation || selected != 1L) return false
    if (pointer.button in 1..3 && !pointer.pressed) return true
    return canTouchDisplay && video == origin.video && presentation == origin.presentation
}

/** Only the adapter knows about Android timers and MotionEvents. All positions
 * here are in the same local coordinate system as the rendered VideoStage. */
internal class DisplayTouch(
    private val slop: Float,
    private val scrollStep: Float,
    private val send: (RemoteState, DisplayPointer) -> Unit,
) {
    private enum class Gesture { IDLE, CONTROLS, SINGLE, DRAG, PAIR, PAIR_END, THREE_TAP }

    private var owner = RemoteState()
    private var area: Viewport? = null
    private var enabled = false
    private var gesture = Gesture.IDLE
    private var start = Pixel(0f, 0f)
    private var second = start
    private var cursor = start
    private var center = start
    private var moved = false
    private var wheelX = 0f
    private var wheelY = 0f
    private var threeFingers: List<Pixel> = emptyList()

    val isThreeTap get() = gesture == Gesture.THREE_TAP

    fun bind(state: RemoteState, viewport: Viewport?, localTouchLocked: Boolean) {
        val active = state.canTouchDisplay && !localTouchLocked && viewport != null
        if (active != enabled || viewport !== area || state.epoch != owner.epoch ||
            state.extension != owner.extension || state.presentation != owner.presentation) cancel()
        owner = state
        area = viewport
        enabled = active
    }

    private fun Pixel.project(clamp: Boolean = false) = area?.sourceAt(x, y, clamp)
    private fun Pixel.farFrom(other: Pixel) = hypot(x - other.x, y - other.y) > slop
    private fun Pixel.midpoint(other: Pixel) = Pixel((x + other.x) / 2f, (y + other.y) / 2f)

    private fun emit(button: Int, pressed: Boolean) {
        if (enabled) send(owner, DisplayPointer(cursor, button, pressed))
    }

    private fun click(button: Int) {
        emit(button, true)
        emit(button, false)
    }

    fun cancel() {
        if (gesture == Gesture.DRAG) emit(1, false)
        gesture = Gesture.IDLE
        threeFingers = emptyList()
    }

    // Return true only when a timer could start a drag.
    fun down(point: Pixel): Boolean {
        cancel()
        start = point
        val pixel = point.project()
        if (!enabled || pixel == null) {
            gesture = Gesture.CONTROLS
            return false
        }
        cursor = pixel
        gesture = Gesture.SINGLE
        return true
    }

    fun longPress() {
        if (gesture != Gesture.SINGLE) return
        gesture = Gesture.DRAG
        emit(1, true)
    }

    fun secondDown(a: Pixel, b: Pixel) {
        if (gesture != Gesture.SINGLE || a.farFrom(start) || a.project() == null || b.project() == null) {
            cancel()
            return
        }
        gesture = Gesture.PAIR
        start = a
        second = b
        center = a.midpoint(b)
        cursor = center.project() ?: return cancel()
        moved = false
        wheelX = 0f
        wheelY = 0f
    }

    fun move(a: Pixel, b: Pixel? = null) {
        when (gesture) {
            Gesture.IDLE, Gesture.THREE_TAP -> Unit
            Gesture.CONTROLS, Gesture.SINGLE, Gesture.PAIR_END -> if (a.farFrom(start)) cancel()
            Gesture.DRAG -> {
                val next = a.project(clamp = true) ?: return cancel()
                if (next != cursor) {
                    cursor = next
                    emit(0, false)
                }
            }
            Gesture.PAIR -> {
                if (b == null || a.project() == null || b.project() == null) return cancel()
                if (!moved && !a.farFrom(start) && !b.farFrom(second)) return
                moved = true
                val next = a.midpoint(b)
                cursor = next.project() ?: return cancel()
                wheelY = scroll(wheelY + (next.y - center.y) / scrollStep, 4, 5)
                wheelX = scroll(wheelX + (next.x - center.x) / scrollStep, 6, 7)
                center = next
            }
        }
    }

    private fun scroll(delta: Float, positive: Int, negative: Int): Float {
        val steps = delta.toInt().coerceIn(-6, 6)
        repeat(abs(steps)) { emit(if (steps > 0) positive else negative, true) }
        return delta - delta.toInt()
    }

    fun secondUp(a: Pixel, b: Pixel, remaining: Pixel) {
        if (gesture != Gesture.PAIR) return cancel()
        move(a, b)
        if (gesture != Gesture.PAIR || moved) return cancel()
        gesture = Gesture.PAIR_END
        start = remaining
    }

    fun thirdDown(points: List<Pixel>) {
        if (points.size != 3) return cancel()
        val eligible = when (gesture) {
            Gesture.PAIR -> !moved && !points[0].farFrom(start) && !points[1].farFrom(second)
            Gesture.CONTROLS -> !points[0].farFrom(start)
            else -> false
        }
        if (!eligible) return cancel()
        gesture = Gesture.THREE_TAP
        threeFingers = points
    }

    fun threeMove(points: List<Pixel>) {
        if (gesture != Gesture.THREE_TAP) return
        if (points.size != threeFingers.size || points.indices.any { points[it].farFrom(threeFingers[it]) }) {
            cancel()
        }
    }

    fun threeUp(points: List<Pixel>, lifted: Int) {
        if (gesture != Gesture.THREE_TAP) return
        threeMove(points)
        if (gesture != Gesture.THREE_TAP) return
        threeFingers = points.filterIndexed { i, _ -> i != lifted }
    }

    fun up(point: Pixel, shortTap: Boolean): ToolbarTap? {
        var toolbar: ToolbarTap? = null
        if (gesture == Gesture.DRAG) {
            cursor = point.project(clamp = true) ?: cursor
        } else if (gesture == Gesture.THREE_TAP) {
            if (shortTap && threeFingers.size == 1 && !point.farFrom(threeFingers[0])) {
                toolbar = ToolbarTap.TOGGLE
            }
        } else if (shortTap && !point.farFrom(start)) {
            when (gesture) {
                Gesture.CONTROLS -> toolbar = if (enabled) ToolbarTap.SHOW else ToolbarTap.TOGGLE
                Gesture.SINGLE -> point.project()?.let {
                    cursor = it
                    click(1)
                }
                Gesture.PAIR_END -> if (point.project() != null) click(3)
                else -> Unit
            }
        }
        cancel()
        return toolbar
    }
}

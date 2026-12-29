package io.lanremoteapp.android

import kotlin.math.abs
import kotlin.math.hypot

private fun Pixel.distance(other: Pixel) = hypot(x - other.x, y - other.y)
private fun Pixel.midpoint(other: Pixel) = Pixel((x + other.x) / 2f, (y + other.y) / 2f)

/** Keep the initial geometry for the entire gesture, even across video recompositions. */
internal class TwoFingerGesture(
    private val start: Viewport,
    private val first: Pixel,
    private val second: Pixel,
    private val slop: Float,
    private val allowRightClick: Boolean,
    private val panWhenZoomed: Boolean = false,
) {
    private enum class Mode { UNDECIDED, SCROLL, PINCH }

    private val origin = first.midpoint(second)
    private val span = first.distance(second).coerceAtLeast(1f)
    private val pinchSlop = maxOf(slop * 2.5f, 36f)
    private var previous = origin
    private var mode = Mode.UNDECIDED
    var moved = false
        private set
    val rightClick get() = allowRightClick && !moved

    fun move(a: Pixel, b: Pixel, scroll: (Float, Float) -> Unit, transform: (Viewport) -> Unit) {
        val center = a.midpoint(b)
        val distance = a.distance(b)
        val spanDelta = abs(distance - span)
        val moveDelta = origin.distance(center)
        if (spanDelta > slop || moveDelta > slop || first.distance(a) > slop || second.distance(b) > slop) {
            moved = true
        }
        if (mode == Mode.UNDECIDED) {
            mode = when {
                spanDelta > pinchSlop && spanDelta > moveDelta * 1.1f -> Mode.PINCH
                // One finger can stay planted during a slow pinch. Wait for the span threshold
                // before treating its moving midpoint as a pan or a remote wheel gesture.
                panWhenZoomed && spanDelta > moveDelta * 1.1f -> return
                moveDelta > slop -> Mode.SCROLL
                else -> return
            }
        }
        when (mode) {
            Mode.PINCH -> {
                val zoom = start.zoom * distance / span
                transform(start.zoomAt(if (zoom < 1.06f) 1f else zoom, origin, center))
            }
            Mode.SCROLL -> if (panWhenZoomed && start.zoom > 1f) {
                transform(start.zoomAt(start.zoom, origin, center))
            } else scroll(previous.x - center.x, center.y - previous.y)
            Mode.UNDECIDED -> return
        }
        previous = center
    }
}

internal enum class GestureMode(val label: String) {
    SCROLL("单指滚动"), TRACKPAD("触控板"), DIRECT("直触");

    companion object {
        fun saved(value: String?, legacyDirect: Boolean) = entries.firstOrNull { it.name == value }
            ?: if (legacyDirect) DIRECT else TRACKPAD
    }
}

internal enum class TapAction { NONE, PRIMARY, CONTROLS }

/** Touch state and wheel deltas are independent of Android's clocks and MotionEvent objects.
 * Coordinates stay in local screen pixels until they are projected through the current viewport. */
internal class PointerGestures(
    private val slop: Float,
    private val step: Float,
    private val doubleTapSlop: Float,
    private val doubleTapTimeout: Long,
    private val send: (Pixel, Int, Boolean) -> Unit,
    private val startFling: (Pixel) -> Unit,
    private val stopFling: () -> Unit,
) {
    private enum class Contact { IDLE, PRESS, HELD, DRAG, MOVE, SCROLL, PAIR, THREE, END, CONSUMED }

    private var contact = Contact.IDLE
    private var cursor = Pixel(0f, 0f)
    private var viewport: Viewport? = null
    private var mode = GestureMode.TRACKPAD
    private var sensitivity = 1f
    private var onZoom: (ZoomState) -> Unit = {}
    private var down = cursor
    private var previous = down
    private var lastTap: Long? = null
    private var lastTapAt = down
    private var repeatClick: Pixel? = null
    private var outside = false
    private var canTap = false
    private var pair: TwoFingerGesture? = null
    private var panStart: Viewport? = null
    private var fingers = emptyList<Pixel>()
    private var threeTap = false
    private var mouseButtons = emptySet<Int>()
    private var mouseVisible = false
    private var wheelX = 0f
    private var wheelY = 0f
    private var flingPosition: Pixel? = null
    val flinging get() = flingPosition != null
    val scrolling get() = contact == Contact.SCROLL
    val trackVelocity get() = mode == GestureMode.SCROLL && !outside
    val available get() = viewport != null

    /** Return true when the adapter must discard its timer and velocity history too. */
    fun update(area: Viewport?, mode: GestureMode, rate: Float, reset: Boolean, onZoom: (ZoomState) -> Unit): Boolean {
        val changed = reset || this.mode != mode || viewport?.host != area?.host || viewport?.source != area?.source ||
            viewport?.transform != area?.transform
        if (changed) cancel()
        if (area != null && (reset || viewport == null)) {
            cursor = Pixel((area.source.width - 1) / 2f, (area.source.height - 1) / 2f)
        }
        if (area != null && mode == GestureMode.TRACKPAD) cursor = area.visibleCursor(cursor)
        this.mode = mode
        this.onZoom = onZoom
        sensitivity = rate
        viewport = area
        return changed
    }

    fun marker() = if (mode == GestureMode.TRACKPAD && !mouseVisible) viewport?.screenAt(cursor) else null
    fun screenAt(point: Pixel) = viewport?.screenAt(point)

    private fun click(button: Int) {
        send(cursor, button, true)
        send(cursor, button, false)
    }

    fun primaryClick() = click(1)

    private fun releaseDrag() {
        if (contact == Contact.DRAG) send(cursor, 1, false)
    }

    private fun stopMotion() {
        if (flinging) {
            flingPosition = null
            stopFling()
        }
        wheelX = 0f
        wheelY = 0f
    }

    fun cancel() {
        stopMotion()
        releaseDrag()
        buttons(emptySet())
        contact = Contact.IDLE
        pair = null
        panStart = null
        lastTap = null
        fingers = emptyList()
        canTap = false
    }

    private fun setCursor(point: Pixel) {
        cursor = point
        send(cursor, 0, false)
    }

    private fun scroll(dx: Float, dy: Float) {
        // Preserve the remainder in pixels across MotionEvents and animation frames. Do not
        // replay a backlog of wheel ticks after a slow frame.
        fun axis(pixels: Float, positive: Int, negative: Int): Float {
            val steps = (pixels / step).toInt()
            repeat(abs(steps.coerceIn(-6, 6))) { click(if (steps > 0) positive else negative) }
            return pixels - steps * step
        }
        wheelY = axis(wheelY + dy, 4, 5)
        wheelX = axis(wheelX + dx, 7, 6)
    }

    // A finger moving down/right reveals earlier content. Use the same signs during the fling.
    private fun scrollFrom(from: Pixel, to: Pixel) = scroll(from.x - to.x, to.y - from.y)

    fun flingFrame(position: Pixel, finished: Boolean) {
        val from = flingPosition ?: return
        scrollFrom(from, position)
        flingPosition = if (finished) null else position
    }

    private fun buttons(next: Set<Int>) {
        for (button in 1..3) {
            if ((button in next) != (button in mouseButtons)) send(cursor, button, button in next)
        }
        mouseButtons = next
    }

    fun mouse(point: Pixel, pressed: Set<Int>?, wheel: Pixel?) {
        val area = viewport ?: return
        if (flinging || contact != Contact.IDLE) cancel()
        val pixel = area.sourceAt(point.x, point.y, clamp = mouseButtons.isNotEmpty()) ?: return
        mouseVisible = true
        setCursor(pixel)
        if (wheel != null) scroll(wheel.x * step, wheel.y * step)
        if (pressed != null) buttons(pressed)
    }

    /** A down that stops a fling may start a new swipe, but can never become a click or hold. */
    fun down(point: Pixel, time: Long): Boolean {
        val area = viewport ?: return false
        canTap = !flinging
        stopMotion()
        releaseDrag()
        buttons(emptySet())
        mouseVisible = false
        contact = Contact.PRESS
        down = point
        previous = point
        threeTap = false
        repeatClick = null
        val absolute = area.sourceAt(point.x, point.y)
        outside = mode != GestureMode.TRACKPAD && absolute == null
        val twice = canTap && lastTap?.let { time - it in 0..doubleTapTimeout } == true &&
            point.distance(lastTapAt) <= doubleTapSlop
        lastTap = null
        if (mode == GestureMode.TRACKPAD) {
            if (twice) {
                contact = Contact.DRAG
                send(cursor, 1, true)
            }
            return false
        }
        if (absolute == null) return false // Still allow pinch starting on the letterbox.
        if (mode == GestureMode.SCROLL && twice && point.distance(lastTapAt) <= 2 * slop) {
            repeatClick = cursor // Keep a double-click on the exact same remote pixel.
        }
        cursor = absolute
        return canTap
    }

    /** True requests Android's long-press haptic. Wait for movement before pressing the left button. */
    fun longPress(): Boolean {
        if (!canTap || outside || contact != Contact.PRESS) return false
        when (mode) {
            GestureMode.SCROLL -> contact = Contact.HELD
            GestureMode.DIRECT -> {
                contact = Contact.CONSUMED
                click(3)
            }
            GestureMode.TRACKPAD -> return false
        }
        return mode == GestureMode.SCROLL
    }

    fun move(point: Pixel) {
        val area = viewport ?: return
        if (contact == Contact.END) {
            if (fingers.size != 1 || fingers.first().distance(point) > slop) canTap = false
            return
        }
        if (outside) return
        if (contact == Contact.PRESS || contact == Contact.HELD) {
            if (down.distance(point) <= slop) return
            contact = when {
                mode == GestureMode.TRACKPAD -> Contact.MOVE
                mode == GestureMode.SCROLL && contact == Contact.PRESS -> Contact.SCROLL
                else -> {
                    send(cursor, 1, true)
                    Contact.DRAG
                }
            }
        }
        when (contact) {
            Contact.SCROLL -> scrollFrom(previous, point)
            Contact.MOVE, Contact.DRAG -> if (mode == GestureMode.TRACKPAD) {
                val (next, panned) = area.trackpadMoveWithPan(cursor, point.x - previous.x,
                    point.y - previous.y, sensitivity)
                if (panned !== area) applyViewport(panned)
                setCursor(next)
            } else {
                val next = area.sourceAt(point.x, point.y, clamp = true)!!
                if (next != cursor) setCursor(next)
            }
            else -> return
        }
        previous = point
    }

    private fun applyViewport(next: Viewport) {
        viewport = next
        cursor = next.visibleCursor(cursor)
        onZoom(next.transform)
    }

    private fun List<Pixel>.center() = Pixel(sumOf { it.x.toDouble() }.toFloat() / size,
        sumOf { it.y.toDouble() }.toFloat() / size)

    private fun shifted(points: List<Pixel>) = points.size != fingers.size ||
        points.indices.any { points[it].distance(fingers[it]) > slop }

    fun pointerDown(points: List<Pixel>) {
        val area = viewport ?: return
        if (contact == Contact.IDLE) return
        releaseDrag()
        if (points.size == 2 && contact != Contact.END) {
            val a = points[0]
            val b = points[1]
            canTap = canTap && contact == Contact.PRESS && down.distance(a) <= slop
            val mid = a.midpoint(b)
            if (mode != GestureMode.TRACKPAD) cursor = area.sourceAt(mid.x, mid.y, clamp = true)!!
            val right = canTap && (mode == GestureMode.TRACKPAD ||
                mode == GestureMode.SCROLL && !outside && area.sourceAt(b.x, b.y) != null)
            pair = TwoFingerGesture(area, a, b, slop, right, panWhenZoomed = mode == GestureMode.SCROLL)
            contact = Contact.PAIR
            wheelX = 0f
            wheelY = 0f
        } else if (points.size == 3 && contact == Contact.PAIR) {
            canTap = canTap && pair?.moved == false && !shifted(points.take(2))
            threeTap = true
            pair = null
            panStart = area
            contact = Contact.THREE
        } else {
            cancel()
            return
        }
        fingers = points
    }

    fun multiMove(points: List<Pixel>) {
        when (contact) {
            Contact.PAIR -> if (points.size == 2) {
                pair?.move(points[0], points[1], ::scroll, ::applyViewport)
            }
            Contact.THREE -> if (points.size == 3 && (!canTap || shifted(points))) {
                canTap = false
                panStart?.let { start ->
                    if (start.zoom > 1f) applyViewport(start.zoomAt(start.zoom, fingers.center(), points.center()))
                }
            }
            Contact.END -> if (shifted(points)) canTap = false
            else -> Unit
        }
    }

    fun pointerUp(points: List<Pixel>, lifted: Int) {
        multiMove(points)
        when (contact) {
            Contact.PAIR -> canTap = pair?.rightClick == true
            Contact.THREE, Contact.END -> Unit
            else -> return
        }
        fingers = points.filterIndexed { i, _ -> i != lifted }
        contact = Contact.END
        pair = null
        panStart = null
    }

    fun up(point: Pixel, time: Long, shortTap: Boolean, velocity: Pixel?): TapAction {
        val area = viewport ?: return TapAction.NONE
        if (contact == Contact.END || (mode == GestureMode.SCROLL && point != previous)) move(point)
        val ending = contact
        releaseDrag()
        contact = Contact.IDLE
        when (ending) {
            Contact.SCROLL -> if (velocity != null) {
                flingPosition = Pixel(0f, 0f)
                startFling(velocity)
            }
            Contact.HELD -> click(3)
            Contact.END -> if (shortTap && canTap) {
                if (threeTap) return TapAction.CONTROLS
                click(3)
            }
            Contact.PRESS -> if (shortTap && canTap && !outside && down.distance(point) <= slop) {
                if (mode != GestureMode.TRACKPAD) {
                    cursor = repeatClick ?: area.sourceAt(point.x, point.y) ?: return TapAction.NONE
                }
                lastTap = time
                lastTapAt = point
                return TapAction.PRIMARY
            }
            else -> Unit
        }
        return TapAction.NONE
    }
}

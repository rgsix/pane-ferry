package io.lanremoteapp.android

import android.view.InputDevice
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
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
    allowRightClick: Boolean,
) {
    private enum class Mode { UNDECIDED, SCROLL, PINCH }

    private val origin = first.midpoint(second)
    private val span = first.distance(second).coerceAtLeast(1f)
    private val pinchSlop = maxOf(slop * 2.5f, 36f)
    private var previous = origin
    private var mode = Mode.UNDECIDED
    var rightClick = allowRightClick
        private set

    fun move(a: Pixel, b: Pixel, scroll: (Float, Float) -> Unit, transform: (Viewport) -> Unit) {
        val center = a.midpoint(b)
        val distance = a.distance(b)
        val spanDelta = abs(distance - span)
        val moveDelta = origin.distance(center)
        if (spanDelta > slop || moveDelta > slop || first.distance(a) > slop || second.distance(b) > slop) {
            rightClick = false
        }
        if (mode == Mode.UNDECIDED) {
            mode = when {
                spanDelta > pinchSlop && spanDelta > moveDelta * 1.1f -> Mode.PINCH
                moveDelta > slop -> Mode.SCROLL
                else -> return
            }
        }
        when (mode) {
            Mode.PINCH -> {
                val zoom = start.zoom * distance / span
                transform(start.zoomAt(if (zoom < 1.06f) 1f else zoom, origin, center))
            }
            Mode.SCROLL -> scroll(previous.x - center.x, center.y - previous.y)
            Mode.UNDECIDED -> return
        }
        previous = center
    }
}

internal class PointerController(
    private val view: View,
    private val send: (Pixel, Int, Boolean) -> Unit,
) {
    private val config = ViewConfiguration.get(view.context)
    private val slop = config.scaledTouchSlop
    private val step = 14f * view.resources.displayMetrics.density
    private var cursor = Pixel(0f, 0f)
    private var viewport: Viewport? = null
    private var direct = false
    private var sensitivity = 1f
    private var down = Pixel(0f, 0f)
    private var previous = down
    private var lastTap = 0L
    private var lastTapAt = down
    private var tracking = false
    private var moved = false
    private var multiple = false
    private var gesture: TwoFingerGesture? = null
    private var panStart: Pair<Viewport, Pixel>? = null
    private var outside = false
    private var onZoom: (ZoomState) -> Unit = {}
    private var longPressed = false
    private var dragging = false
    private var mouseButtons = 0
    private var mouseVisible = false
    private var wheelX = 0f
    private var wheelY = 0f
    private val longPress = Runnable {
        if (direct && tracking && !multiple && !moved) {
            longPressed = true
            click(3)
        }
    }

    fun update(area: Viewport?, direct: Boolean, rate: Float, reset: Boolean, onZoom: (ZoomState) -> Unit) {
        if (reset || this.direct != direct || viewport?.host != area?.host || viewport?.source != area?.source) cancel()
        if (area != null && (reset || viewport == null)) {
            cursor = Pixel((area.source.width - 1) / 2f, (area.source.height - 1) / 2f)
        }
        this.onZoom = onZoom
        if (area != null && !direct) cursor = area.visibleCursor(cursor)
        viewport = area
        this.direct = direct
        sensitivity = rate
        view.invalidate()
    }

    fun marker(): Pixel? = if (direct || mouseVisible) null else viewport?.screenAt(cursor)
    fun screenAt(point: Pixel) = viewport?.screenAt(point)

    private fun click(button: Int) {
        send(cursor, button, true)
        send(cursor, button, false)
    }

    fun primaryClick() = click(1)

    private fun releaseDrag() {
        if (dragging) send(cursor, 1, false)
        dragging = false
    }

    fun cancel() {
        view.removeCallbacks(longPress)
        releaseDrag()
        buttons(0)
        tracking = false
        gesture = null
        panStart = null
        lastTap = 0
        wheelX = 0f
        wheelY = 0f
    }

    private fun setCursor(point: Pixel) {
        cursor = point
        send(cursor, 0, false)
        view.invalidate()
    }

    private fun scroll(dx: Float, dy: Float) {
        wheelX = (wheelX + dx).coerceIn(-6f, 6f)
        wheelY = (wheelY + dy).coerceIn(-6f, 6f)
        while (abs(wheelY) >= 1f) {
            click(if (wheelY > 0) 4 else 5)
            wheelY += if (wheelY > 0) -1f else 1f
        }
        while (abs(wheelX) >= 1f) {
            click(if (wheelX > 0) 7 else 6)
            wheelX += if (wheelX > 0) -1f else 1f
        }
    }

    private fun buttons(next: Int) {
        for ((mask, button) in mouseMap) {
            if ((next xor mouseButtons) and mask != 0) send(cursor, button, next and mask != 0)
        }
        mouseButtons = next
    }

    fun mouse(event: MotionEvent): Boolean {
        val area = viewport ?: return false
        if (!event.isFromSource(InputDevice.SOURCE_MOUSE) && event.getToolType(0) != MotionEvent.TOOL_TYPE_MOUSE) return false
        if (event.actionMasked == MotionEvent.ACTION_CANCEL) {
            cancel()
            return true
        }
        val point = area.sourceAt(event.x, event.y, clamp = mouseButtons != 0)
        if (point == null) return true
        mouseVisible = true
        setCursor(point)
        when (event.actionMasked) {
            MotionEvent.ACTION_SCROLL -> scroll(event.getAxisValue(MotionEvent.AXIS_HSCROLL),
                event.getAxisValue(MotionEvent.AXIS_VSCROLL))
            MotionEvent.ACTION_UP -> buttons(0)
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE,
            MotionEvent.ACTION_MOVE -> buttons(event.buttonState)
        }
        return true
    }

    private fun MotionEvent.point(index: Int) = Pixel(getX(index), getY(index))

    private fun MotionEvent.centroid(): Pixel {
        var sumX = 0f
        var sumY = 0f
        for (i in 0 until pointerCount) {
            sumX += getX(i)
            sumY += getY(i)
        }
        return Pixel(sumX / pointerCount, sumY / pointerCount)
    }

    private fun applyViewport(next: Viewport) {
        viewport = next
        cursor = next.visibleCursor(cursor)
        onZoom(next.transform)
        view.invalidate()
    }

    private fun movePair(event: MotionEvent) {
        gesture?.move(event.point(0), event.point(1), { dx, dy -> scroll(dx / step, dy / step) }, ::applyViewport)
    }

    fun touch(event: MotionEvent, primaryClick: () -> Unit): Boolean {
        val area = viewport ?: return false
        if (mouse(event)) return true
        val point = Pixel(event.x, event.y)
        val elapsed = event.eventTime - event.downTime
        val tapTimeout = ViewConfiguration.getLongPressTimeout()
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                mouseVisible = false
                val absolute = area.sourceAt(point.x, point.y)
                // A pinch may start on a letterbox. Never turn that contact into a direct click.
                outside = direct && absolute == null
                tracking = true
                moved = false
                multiple = false
                gesture = null
                panStart = null
                longPressed = false
                down = point
                previous = point
                if (direct) {
                    if (absolute != null) {
                        cursor = absolute
                        view.postDelayed(longPress, tapTimeout.toLong())
                    }
                } else if (lastTap != 0L && event.eventTime - lastTap <= ViewConfiguration.getDoubleTapTimeout() &&
                    hypot(point.x - lastTapAt.x, point.y - lastTapAt.y) <= config.scaledDoubleTapSlop) {
                    dragging = true
                    send(cursor, 1, true)
                }
                lastTap = 0
                view.invalidate()
            }
            MotionEvent.ACTION_CANCEL -> cancel()
            else -> {
                if (!tracking) return true
                when (event.actionMasked) {
                    MotionEvent.ACTION_POINTER_DOWN -> {
                        view.removeCallbacks(longPress)
                        if (!multiple && event.pointerCount == 2) {
                            val a = event.point(0)
                            val b = event.point(1)
                            if (direct) {
                                val mid = a.midpoint(b)
                                cursor = area.sourceAt(mid.x, mid.y, clamp = true)!!
                                outside = false
                            }
                            gesture = TwoFingerGesture(area, a, b, slop.toFloat(),
                                !direct && !moved && !dragging && !longPressed)
                            panStart = null
                        } else if (event.pointerCount == 3 && area.zoom > 1.02f) {
                            gesture = null
                            panStart = area to event.centroid()
                        } else {
                            gesture = null
                            panStart = null
                        }
                        releaseDrag()
                        multiple = true
                        wheelX = 0f
                        wheelY = 0f
                    }
                    MotionEvent.ACTION_POINTER_UP -> if (event.pointerCount == 2) {
                        movePair(event)
                        down = event.point(1 - event.actionIndex)
                    } else if (event.pointerCount == 3) {
                        panStart = null
                    }
                    MotionEvent.ACTION_MOVE -> {
                        if (multiple) {
                            when {
                                event.pointerCount == 2 -> movePair(event)
                                event.pointerCount == 3 -> panStart?.let { (startView, origin) ->
                                    applyViewport(startView.zoomAt(startView.zoom, origin, event.centroid()))
                                }
                                event.pointerCount == 1 && down.distance(point) > slop -> moved = true
                            }
                        } else if (!longPressed && !outside) {
                            if (hypot(point.x - down.x, point.y - down.y) > slop) moved = true
                            if (moved || dragging) {
                                view.removeCallbacks(longPress)
                                if (direct && !dragging) {
                                    dragging = true
                                    send(cursor, 1, true)
                                }
                                val next = if (direct) {
                                    area.sourceAt(point.x, point.y, clamp = true)!!
                                } else {
                                    val (movedCursor, nextView) = area.trackpadMoveWithPan(
                                        cursor, point.x - previous.x, point.y - previous.y, sensitivity,
                                    )
                                    if (nextView !== area) {
                                        viewport = nextView
                                        onZoom(nextView.transform)
                                    }
                                    movedCursor
                                }
                                setCursor(next)
                                previous = point
                            }
                        }
                    }
                    MotionEvent.ACTION_UP -> {
                        view.removeCallbacks(longPress)
                        tracking = false
                        when {
                            dragging -> releaseDrag()
                            moved || longPressed || elapsed >= tapTimeout -> Unit
                            multiple -> if (gesture?.rightClick == true && down.distance(point) <= slop) click(3)
                            outside -> Unit
                            else -> {
                                if (direct) cursor = area.sourceAt(point.x, point.y) ?: return true
                                primaryClick()
                                lastTap = event.eventTime
                                lastTapAt = point
                            }
                        }
                    }
                }
            }
        }
        return true
    }

    private companion object {
        val mouseMap = listOf(
            MotionEvent.BUTTON_PRIMARY to 1,
            MotionEvent.BUTTON_TERTIARY to 2,
            MotionEvent.BUTTON_SECONDARY to 3,
        )
    }
}

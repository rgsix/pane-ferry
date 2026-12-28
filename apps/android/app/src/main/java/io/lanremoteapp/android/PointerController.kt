package io.lanremoteapp.android

import android.view.InputDevice
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import kotlin.math.abs
import kotlin.math.hypot

internal class PointerController(
    private val view: View,
    private val send: (Pixel, Int, Boolean) -> Unit,
) {
    private val config = ViewConfiguration.get(view.context)
    private val slop = config.scaledTouchSlop
    private val step = 26f * view.resources.displayMetrics.density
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
    private var allowRightClick = false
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

    fun update(area: Viewport?, direct: Boolean, rate: Float, reset: Boolean) {
        if (reset || this.direct != direct || viewport !== area) cancel()
        if (area != null && (reset || viewport == null)) {
            cursor = Pixel((area.source.width - 1) / 2f, (area.source.height - 1) / 2f)
        }
        viewport = area
        this.direct = direct
        sensitivity = rate
        view.invalidate()
    }

    fun marker(): Pixel? = if (direct || mouseVisible) null else viewport?.screenAt(cursor)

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

    private fun center(event: MotionEvent) = Pixel(
        (event.getX(0) + event.getX(1)) / 2f,
        (event.getY(0) + event.getY(1)) / 2f,
    )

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
                if (direct && absolute == null) return false
                tracking = true
                moved = false
                multiple = false
                longPressed = false
                down = point
                previous = point
                if (direct) {
                    cursor = requireNotNull(absolute)
                    view.postDelayed(longPress, tapTimeout.toLong())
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
                        releaseDrag()
                        multiple = true
                        allowRightClick = !direct && event.pointerCount == 2 && !moved
                        down = center(event)
                        previous = down
                        wheelX = 0f
                        wheelY = 0f
                    }
                    MotionEvent.ACTION_MOVE -> {
                        if (multiple) {
                            if (event.pointerCount != 2) return true
                            val now = center(event)
                            if (hypot(now.x - down.x, now.y - down.y) > slop) moved = true
                            if (moved) {
                                scroll((previous.x - now.x) / step, (now.y - previous.y) / step)
                                previous = now
                            }
                        } else if (!longPressed) {
                            if (hypot(point.x - down.x, point.y - down.y) > slop) moved = true
                            if (moved || dragging) {
                                view.removeCallbacks(longPress)
                                if (direct && !dragging) {
                                    dragging = true
                                    send(cursor, 1, true)
                                }
                                val next = if (direct) area.sourceAt(point.x, point.y, clamp = true)!!
                                    else area.source.move(cursor, point.x - previous.x, point.y - previous.y, sensitivity)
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
                            multiple -> if (allowRightClick) click(3)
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

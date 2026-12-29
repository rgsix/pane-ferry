package io.lanremoteapp.android

import android.os.SystemClock
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.MotionEvent
import android.view.VelocityTracker
import android.view.View
import android.view.ViewConfiguration
import android.widget.OverScroller
import kotlin.math.abs
import kotlin.math.roundToInt

/** Android adapter. The display's frame clock drives the fling, including on 120 Hz screens. */
internal class PointerController(
    private val view: View,
    private val discardScroll: () -> Unit,
    send: (Pixel, Int, Boolean) -> Unit,
) {
    private val config = ViewConfiguration.get(view.context)
    private val scroller = OverScroller(view.context)
    private var tracker: VelocityTracker? = null
    private val gestures = PointerGestures(
        config.scaledTouchSlop.toFloat(), 14f * view.resources.displayMetrics.density,
        config.scaledDoubleTapSlop.toFloat(), ViewConfiguration.getDoubleTapTimeout().toLong(),
        send, ::startFling, ::stopFling,
    )
    private val longPress = Runnable {
        if (gestures.longPress()) view.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
    }
    private val frame = object : Runnable {
        override fun run() {
            if (!gestures.flinging) return
            val advanced = scroller.computeScrollOffset()
            gestures.flingFrame(Pixel(scroller.currX.toFloat(), scroller.currY.toFloat()),
                finished = !advanced || scroller.isFinished)
            if (gestures.flinging) view.postOnAnimation(this)
        }
    }

    private fun startFling(velocity: Pixel) {
        scroller.fling(0, 0, velocity.x.roundToInt(), velocity.y.roundToInt(),
            Int.MIN_VALUE, Int.MAX_VALUE, Int.MIN_VALUE, Int.MAX_VALUE)
        view.postOnAnimation(frame)
    }

    private fun stopFling() {
        view.removeCallbacks(frame)
        scroller.forceFinished(true)
        discardScroll()
    }

    private fun releaseTracker() {
        tracker?.recycle()
        tracker = null
    }

    private fun velocity(): Pixel? {
        val samples = tracker ?: return null
        samples.computeCurrentVelocity(1000, config.scaledMaximumFlingVelocity.toFloat())
        fun axis(speed: Float) = if (abs(speed) >= config.scaledMinimumFlingVelocity) speed else 0f
        return Pixel(axis(samples.xVelocity), axis(samples.yVelocity)).takeIf { it.x != 0f || it.y != 0f }
    }

    private fun clearTouch() {
        view.removeCallbacks(longPress)
        releaseTracker()
    }

    fun update(area: Viewport?, mode: GestureMode, rate: Float, reset: Boolean, onZoom: (ZoomState) -> Unit) {
        if (gestures.update(area, mode, rate, reset, onZoom)) clearTouch()
        view.invalidate()
    }

    fun marker() = gestures.marker()
    fun screenAt(point: Pixel) = gestures.screenAt(point)
    fun primaryClick() = gestures.primaryClick()

    fun cancel() {
        clearTouch()
        if (!gestures.flinging) discardScroll()
        gestures.cancel()
    }

    fun mouse(event: MotionEvent): Boolean {
        if (!gestures.available) return false
        if (!event.isFromSource(InputDevice.SOURCE_MOUSE) && event.getToolType(0) != MotionEvent.TOOL_TYPE_MOUSE) return false
        clearTouch()
        if (event.actionMasked == MotionEvent.ACTION_CANCEL) {
            cancel()
            return true
        }
        val pressed: Set<Int>? = when (event.actionMasked) {
            MotionEvent.ACTION_UP -> emptySet()
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE,
            MotionEvent.ACTION_MOVE -> buildSet {
                if (event.buttonState and MotionEvent.BUTTON_PRIMARY != 0) add(1)
                if (event.buttonState and MotionEvent.BUTTON_TERTIARY != 0) add(2)
                if (event.buttonState and MotionEvent.BUTTON_SECONDARY != 0) add(3)
            }
            else -> null
        }
        val wheel = if (event.actionMasked == MotionEvent.ACTION_SCROLL) {
            Pixel(event.getAxisValue(MotionEvent.AXIS_HSCROLL), event.getAxisValue(MotionEvent.AXIS_VSCROLL))
        } else null
        gestures.mouse(Pixel(event.x, event.y), pressed, wheel)
        view.invalidate()
        return true
    }

    fun touch(event: MotionEvent, primaryClick: () -> Unit, toggleControls: () -> Unit): Boolean {
        if (!gestures.available) return false
        if (mouse(event)) return true
        val timeout = ViewConfiguration.getLongPressTimeout().toLong()
        fun point() = Pixel(event.x, event.y)
        fun points() = List(event.pointerCount) { Pixel(event.getX(it), event.getY(it)) }
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                clearTouch()
                if (gestures.down(point(), event.eventTime)) {
                    val remaining = event.downTime + timeout - SystemClock.uptimeMillis()
                    view.postDelayed(longPress, remaining.coerceAtLeast(0L))
                }
                if (gestures.trackVelocity) tracker = VelocityTracker.obtain().also { it.addMovement(event) }
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                clearTouch()
                gestures.pointerDown(points())
            }
            MotionEvent.ACTION_MOVE -> {
                if (event.pointerCount == 1) {
                    tracker?.addMovement(event)
                    gestures.move(point())
                } else gestures.multiMove(points())
            }
            MotionEvent.ACTION_POINTER_UP -> gestures.pointerUp(points(), event.actionIndex)
            MotionEvent.ACTION_UP -> {
                tracker?.addMovement(event)
                val velocity = if (gestures.scrolling) velocity() else null
                clearTouch()
                when (gestures.up(point(), event.eventTime, event.eventTime - event.downTime < timeout, velocity)) {
                    TapAction.PRIMARY -> primaryClick()
                    TapAction.CONTROLS -> toggleControls()
                    TapAction.NONE -> Unit
                }
            }
            MotionEvent.ACTION_CANCEL -> cancel()
        }
        view.invalidate()
        return true
    }
}

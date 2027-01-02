package io.lanremoteapp.android

import android.content.Context
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration

/** Transparent layer sharing the SurfaceView's parent coordinates. */
internal class DisplayTouchView(context: Context) : View(context) {
    var onPointer: (RemoteState, DisplayPointer) -> Unit = { _, _ -> }
    private var controls: (Boolean) -> Unit = {}
    private val touch = DisplayTouch(
        ViewConfiguration.get(context).scaledTouchSlop.toFloat(),
        14f * resources.displayMetrics.density,
    ) { origin, pointer -> onPointer(origin, pointer) }
    private val longPress = Runnable { touch.longPress() }
    private var firstId = 0

    init {
        isClickable = true
        contentDescription = "副屏控制栏"
    }

    fun bind(state: RemoteState, area: Viewport?, locked: Boolean, onControls: (Boolean) -> Unit) {
        controls = onControls
        touch.bind(state, area, locked)
    }

    fun cancel() {
        removeCallbacks(longPress)
        touch.cancel()
    }

    override fun onDetachedFromWindow() {
        cancel()
        super.onDetachedFromWindow()
    }

    override fun performClick(): Boolean {
        super.performClick()
        controls(false)
        return true
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        fun point(i: Int) = Pixel(event.getX(i), event.getY(i))
        fun points() = List(event.pointerCount) { point(it) }
        val timeout = ViewConfiguration.getLongPressTimeout().toLong()
        if (event.actionMasked != MotionEvent.ACTION_MOVE) removeCallbacks(longPress)
        when {
            event.actionMasked == MotionEvent.ACTION_CANCEL || event.pointerCount > 3 -> cancel()
            event.actionMasked == MotionEvent.ACTION_DOWN -> {
                firstId = event.getPointerId(0)
                if (touch.down(point(0))) postDelayed(longPress, timeout)
            }
            touch.isThreeTap -> when (event.actionMasked) {
                MotionEvent.ACTION_POINTER_DOWN -> cancel()
                MotionEvent.ACTION_MOVE -> touch.threeMove(points())
                MotionEvent.ACTION_POINTER_UP -> touch.threeUp(points(), event.actionIndex)
                MotionEvent.ACTION_UP -> {
                    when (touch.up(point(0), event.eventTime - event.downTime < timeout)) {
                        ToolbarTap.TOGGLE -> performClick()
                        ToolbarTap.SHOW -> controls(true)
                        null -> Unit
                    }
                }
            }
            event.pointerCount == 3 -> when (event.actionMasked) {
                MotionEvent.ACTION_POINTER_DOWN -> touch.thirdDown(points())
                else -> cancel()
            }
            event.pointerCount == 2 -> {
                val index = event.findPointerIndex(firstId)
                if (index < 0) {
                    cancel()
                    return true
                }
                val a = point(index)
                val b = point(1 - index)
                when (event.actionMasked) {
                    MotionEvent.ACTION_POINTER_DOWN -> touch.secondDown(a, b)
                    MotionEvent.ACTION_MOVE -> touch.move(a, b)
                    MotionEvent.ACTION_POINTER_UP -> touch.secondUp(a, b, point(1 - event.actionIndex))
                }
            }
            event.actionMasked == MotionEvent.ACTION_MOVE -> touch.move(point(0))
            event.actionMasked == MotionEvent.ACTION_UP -> {
                when (touch.up(point(0), event.eventTime - event.downTime < timeout)) {
                    ToolbarTap.TOGGLE -> performClick()
                    ToolbarTap.SHOW -> controls(true)
                    null -> Unit
                }
            }
        }
        return true
    }
}

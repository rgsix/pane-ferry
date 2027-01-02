package io.lanremoteapp.android

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.os.Build
import android.os.SystemClock
import android.text.InputType
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.graphics.withTranslation
import kotlin.math.roundToInt

/** Transparent touch/IME layer above the SurfaceView. No editable text or saved view state. */
internal class RemoteInputView(context: Context, private val session: RemoteSession) : View(context) {
    private val ime = context.getSystemService(InputMethodManager::class.java)
    private var owner: RemoteState? = null
    private var toggleControls: () -> Unit = {}
    private var editorGeneration = 0
    private val held = mutableSetOf<Int>()
    var sticky by mutableStateOf(emptySet<Int>())
        private set
    var lastPointerY by mutableStateOf<Float?>(null)
        private set
    private var tap: Pixel? = null
    private var tappedAt = 0L
    private val pointer = PointerController(this, session::stopScroll) { point, button, pressed ->
        owner?.let {
            if (pressed && button in 1..3) {
                lastPointerY = point.y
                tap = point
                tappedAt = SystemClock.uptimeMillis()
                postInvalidateOnAnimation()
            } else if (button == 0) {
                lastPointerY = point.y
            }
            session.input(it, op("send_pointer").put("x", point.x.roundToInt()).put("y", point.y.roundToInt())
                .put("button", button).put("pressed", pressed))
        }
    }
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { strokeWidth = 2f; strokeJoin = Paint.Join.ROUND }
    private val arrow = Path().apply {
        moveTo(0f, 0f)
        lineTo(0f, 20f)
        lineTo(5f, 15f)
        lineTo(9f, 23f)
        lineTo(13f, 21f)
        lineTo(9f, 13f)
        lineTo(16f, 13f)
        close()
    }

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        isSaveEnabled = false
        importantForAutofill = IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        if (Build.VERSION.SDK_INT >= 30) importantForContentCapture = IMPORTANT_FOR_CONTENT_CAPTURE_NO_EXCLUDE_DESCENDANTS
    }

    fun bind(
        state: RemoteState, area: Viewport?, mode: GestureMode, rate: Float,
        onControls: () -> Unit, onZoom: (ZoomState) -> Unit,
    ) {
        toggleControls = onControls
        val next = state.takeIf { it.canInput }
        val reset = next?.video != owner?.video || next?.epoch != owner?.epoch ||
            next?.presentation != owner?.presentation || next?.current?.lifetime !== owner?.current?.lifetime
        if (reset) {
            releaseInput()
            lastPointerY = null
            owner = next
            if (hasFocus()) ime?.restartInput(this)
        }
        // Local magnification remains available while waiting for input authorization.
        // Only a canInput target can send pointer events or show a remote cursor.
        pointer.update(area?.takeIf { state.connected && state.picture == state.video }, mode, rate, reset, onZoom)
    }

    override fun onDraw(canvas: Canvas) {
        if (owner == null) return
        val density = resources.displayMetrics.density
        tap?.let { pointer.screenAt(it) }?.let { center ->
            val progress = (SystemClock.uptimeMillis() - tappedAt) / 280f
            if (progress < 1f) {
                val radius = (7f + 22f * progress) * density
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = 3.5f * density
                paint.color = Color.BLACK
                paint.alpha = (140 * (1f - progress)).roundToInt()
                canvas.drawCircle(center.x, center.y, radius, paint)
                paint.strokeWidth = 2f * density
                paint.color = accent
                paint.alpha = (255 * (1f - progress)).roundToInt()
                canvas.drawCircle(center.x, center.y, radius, paint)
                postInvalidateOnAnimation()
            } else tap = null
        }
        val point = pointer.marker() ?: return
        canvas.withTranslation(point.x, point.y) {
            scale(density, density)
            paint.strokeWidth = 2.5f
            paint.color = Color.BLACK
            paint.style = Paint.Style.STROKE
            drawPath(arrow, paint)
            paint.style = Paint.Style.FILL
            paint.color = Color.WHITE
            drawPath(arrow, paint)
            paint.color = Color.BLACK
            drawCircle(0f, 0f, 3.5f, paint)
            paint.color = accent
            drawCircle(0f, 0f, 2.25f, paint)
        }
    }

    override fun onHoverEvent(event: MotionEvent) = pointer.mouse(event) || super.onHoverEvent(event)
    override fun onGenericMotionEvent(event: MotionEvent) = pointer.mouse(event) || super.onGenericMotionEvent(event)
    override fun onTouchEvent(event: MotionEvent) = pointer.touch(event, { performClick() }, toggleControls)

    override fun performClick(): Boolean {
        super.performClick()
        pointer.primaryClick()
        return true
    }

    private fun key(code: Int, pressed: Boolean): Boolean {
        val origin = owner ?: return false
        val key = remoteKey(code) ?: return false
        session.input(origin, op("send_key").put("keysym", key.keysym)
            .put("logical_key", key.logical).put("pressed", pressed))
        return true
    }

    fun tap(code: Int) {
        if (key(code, true)) key(code, false)
    }

    fun toggle(code: Int) {
        val down = code !in sticky
        if (code !in held) key(code, down)
        sticky = if (down) sticky + code else sticky - code
    }

    fun hardware(event: KeyEvent): Boolean {
        val code = event.keyCode
        if (owner == null || remoteKey(code) == null) return false
        return when (event.action) {
            KeyEvent.ACTION_DOWN -> {
                held.add(code)
                if (code !in sticky) key(code, true)
                true
            }
            KeyEvent.ACTION_UP -> {
                if (held.remove(code) && code !in sticky) key(code, false)
                true
            }
            else -> false
        }
    }

    fun releaseInput() {
        tap = null
        pointer.cancel()
        (held + sticky).forEach { key(it, false) }
        held.clear()
        sticky = emptySet()
        editorGeneration++
    }

    private companion object {
        val accent = Color.rgb(87, 239, 223)
    }

    override fun onDetachedFromWindow() {
        releaseInput()
        owner = null
        super.onDetachedFromWindow()
    }

    fun keyboard() {
        if (owner != null && requestFocus()) {
            ime?.restartInput(this)
            ime?.showSoftInput(this, InputMethodManager.SHOW_IMPLICIT)
        }
    }

    override fun onCheckIsTextEditor() = true

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        // Keep IME candidate selection available for Chinese input. Do not enable learning.
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT
        outAttrs.imeOptions = EditorInfo.IME_ACTION_NONE or EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_FULLSCREEN or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        outAttrs.initialSelStart = 0
        outAttrs.initialSelEnd = 0
        val generation = ++editorGeneration
        return object : BaseInputConnection(this, true) {
            private fun active() = generation == editorGeneration && owner != null && hasWindowFocus()

            // setComposingText is deliberately left to the local BaseInputConnection.
            override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
                val origin = owner ?: return false
                if (!active()) return false
                editable?.clear()
                val value = text?.toString().orEmpty()
                when {
                    value.isEmpty() -> Unit
                    value == "\n" || value == "\r" -> tap(KeyEvent.KEYCODE_ENTER)
                    value == "\t" -> tap(KeyEvent.KEYCODE_TAB)
                    sticky.isNotEmpty() && value.length == 1 && value[0].lowercaseChar() in 'a'..'z' ->
                        tap(KeyEvent.KEYCODE_A + (value[0].lowercaseChar() - 'a'))
                    !validText(value) -> session.notice(messageFor("invalid_text"))
                    else -> session.input(origin, op("commit_text").put("text", value))
                }
                return true
            }

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                if (!active()) return false
                if (!editable.isNullOrEmpty()) return super.deleteSurroundingText(beforeLength, afterLength)
                repeat(beforeLength.coerceIn(0, 16)) { tap(KeyEvent.KEYCODE_DEL) }
                repeat(afterLength.coerceIn(0, 16)) { tap(KeyEvent.KEYCODE_FORWARD_DEL) }
                return true
            }

            override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int) =
                deleteSurroundingText(beforeLength, afterLength)

            override fun performEditorAction(actionCode: Int): Boolean {
                if (!active()) return false
                tap(KeyEvent.KEYCODE_ENTER)
                return true
            }

            override fun sendKeyEvent(event: KeyEvent): Boolean = active() && hardware(event)
        }
    }
}

package io.lanremoteapp.android

import android.os.Bundle
import android.view.SurfaceView
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.viewmodel.initializer
import androidx.lifecycle.viewmodel.viewModelFactory
import kotlinx.coroutines.delay

internal abstract class SessionActivity : ComponentActivity() {
    protected val session by viewModels<RemoteSession> {
        viewModelFactory {
            initializer { RemoteSession(application, Handoff.take(intent)) }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE or WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        if (session.expired || session.display != (this is DisplayExtensionActivity)) {
            finish()
            return
        }
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() = leave()
        })
    }

    protected open fun leave() {
        session.finish()
        finish()
    }
}

@Composable
internal fun VideoStage(
    session: RemoteSession,
    state: RemoteState,
    modifier: Modifier,
    transform: ZoomState = ZoomState(),
    imeInset: Int = 0,
    imeFocusY: Float? = null,
    overlay: @Composable BoxScope.(Dimensions, Viewport?) -> Unit,
) {
    var host by remember { mutableStateOf(Dimensions(1, 1)) }
    val viewport = remember(state.video, host, transform, imeInset, imeFocusY) {
        state.video?.let { Viewport(it.size, host, transform.zoom, transform.panX, transform.panY, imeInset, imeFocusY) }
    }
    Box(modifier.clipToBounds().background(Color.Black).onSizeChanged {
        if (it.width > 0 && it.height > 0) host = Dimensions(it.width, it.height)
    }) {
        Layout(
            content = {
                AndroidView(factory = { context ->
                    SurfaceView(context).apply {
                        setSecure(true)
                        holder.addCallback(session.decoder)
                    }
                })
            },
            modifier = Modifier.fillMaxSize(),
        ) { children, constraints ->
            val w = constraints.maxWidth
            val h = constraints.maxHeight
            val child = children.single().measure(Constraints.fixed(viewport?.paddedWidth ?: w, viewport?.paddedHeight ?: h))
            layout(w, h) { child.place(viewport?.left ?: 0, viewport?.top ?: 0) }
        }
        // SurfaceView scales all encoded pixels. Mask the extra row/column outside the
        // source rectangle, including when one source pixel spans several screen pixels.
        Canvas(Modifier.fillMaxSize()) {
            if (viewport == null || state.picture != state.video) {
                drawRect(Color.Black)
            } else {
                val right = (viewport.left + viewport.width).toFloat().coerceIn(0f, size.width)
                val bottom = (viewport.top + viewport.height).toFloat().coerceIn(0f, size.height)
                if (right < size.width) drawRect(Color.Black, Offset(right, 0f), Size(size.width - right, size.height))
                if (bottom < size.height) drawRect(Color.Black, Offset(0f, bottom), Size(size.width, size.height - bottom))
            }
        }
        overlay(host, viewport)
        val text = state.notice ?: state.message
        if (text != null) {
            Surface(Modifier.align(Alignment.TopCenter).statusBarsPadding().padding(12.dp),
                shape = RoundedCornerShape(20.dp), color = FloatingNavy, border = FloatingBorder, contentColor = PaneDark.onSurface) {
                Text(text, Modifier.padding(16.dp, 9.dp))
            }
        }
        LaunchedEffect(state.notice) {
            if (state.notice != null) {
                delay(3200)
                session.notice(null)
            }
        }
    }
}

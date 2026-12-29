package io.lanremoteapp.android

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Size
import android.view.HapticFeedbackConstants
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import java.util.UUID
import java.util.concurrent.Executors

// Main thread only. Even if Android queues an Activity result across recreation,
// the Intent carries just a random handle. Unclaimed results expire in memory.
internal object ScanHandoff {
    private var pending: Pair<String, PairFields>? = null

    fun put(fields: PairFields): Intent {
        val key = UUID.randomUUID().toString()
        pending = key to fields
        Handler(Looper.getMainLooper()).postDelayed({
            if (pending?.first == key) pending = null
        }, 30_000)
        return Intent().putExtra("scan", key)
    }

    fun take(result: Intent?): PairFields? {
        val item = pending?.takeIf { it.first == result?.getStringExtra("scan") } ?: return null
        pending = null
        return item.second
    }
}

class QrScanActivity : ComponentActivity() {
    companion object {
        const val NO_CAMERA = RESULT_FIRST_USER
        const val CAMERA_FAILED = RESULT_FIRST_USER + 1
        const val MANUAL = RESULT_FIRST_USER + 2
    }

    private val executor = Executors.newSingleThreadExecutor()
    private val decoder = PairQrDecoder()
    private var analysis: ImageAnalysis? = null
    private var invalidCode by mutableStateOf(false)
    private var nextFrame = 0L
    private var recognized = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        enableEdgeToEdge()
        if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            complete(CAMERA_FAILED)
            return
        }
        val viewfinder = PreviewView(this).apply { implementationMode = PreviewView.ImplementationMode.COMPATIBLE }
        setContent {
            PaneTheme(dark = true) {
                Box(Modifier.fillMaxSize().background(Color.Black)) {
                    AndroidView(factory = { viewfinder }, modifier = Modifier.matchParentSize())
                    Column(Modifier.fillMaxSize().safeDrawingPadding()) {
                        val shade = Color.Black.copy(alpha = 0.65f)
                        Row(Modifier.fillMaxWidth().background(shade).padding(horizontal = 8.dp),
                            verticalAlignment = Alignment.CenterVertically) {
                            TextButton({ finish() }) { Text("返回") }
                            Text("扫描电脑端「生成本机邀请」二维码", color = Color.White)
                        }
                        AudioBanners(Modifier.padding(horizontal = 8.dp))
                        BoxWithConstraints(Modifier.fillMaxWidth().weight(1f), contentAlignment = Alignment.Center) {
                            Box(Modifier.size(minOf(maxWidth * 0.8f, maxHeight * 0.92f))
                                .border(3.dp, MaterialTheme.colorScheme.primary, RoundedCornerShape(16.dp)))
                        }
                        Row(Modifier.fillMaxWidth().background(shade).padding(horizontal = 12.dp, vertical = 6.dp),
                            verticalAlignment = Alignment.CenterVertically) {
                            Text(if (invalidCode) "未识别到有效邀请，请换用窗渡配对二维码。" else "请将完整二维码对准框内，扫描后再确认配对。",
                                Modifier.weight(1f), color = Color.White)
                            TextButton({ complete(MANUAL) }) { Text("手动输入") }
                        }
                    }
                }
            }
        }
        startCamera(viewfinder)
    }

    private fun startCamera(viewfinder: PreviewView) {
        val future = try {
            ProcessCameraProvider.getInstance(this)
        } catch (_: Exception) {
            complete(CAMERA_FAILED)
            return
        }
        future.addListener({
            if (isFinishing || isDestroyed) return@addListener
            try {
                val provider = future.get()
                val camera = listOf(CameraSelector.DEFAULT_BACK_CAMERA, CameraSelector.DEFAULT_FRONT_CAMERA)
                    .firstOrNull { provider.hasCamera(it) } ?: return@addListener complete(NO_CAMERA)
                val preview = Preview.Builder().build().apply { setSurfaceProvider(viewfinder.surfaceProvider) }
                // The certificate makes invitations dense. Request enough pixels for a full QR.
                val resolution = ResolutionSelector.Builder().setResolutionStrategy(ResolutionStrategy(
                    Size(1280, 960), ResolutionStrategy.FALLBACK_RULE_CLOSEST_LOWER_THEN_HIGHER,
                )).build()
                val frames = ImageAnalysis.Builder().setResolutionSelector(resolution)
                    .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST).build()
                analysis = frames
                frames.setAnalyzer(executor, ::analyze)
                val bound = provider.bindToLifecycle(this, camera, preview, frames)
                bound.cameraInfo.cameraState.observe(this) { state ->
                    if (state.error != null) complete(CAMERA_FAILED)
                }
            } catch (_: Exception) {
                complete(CAMERA_FAILED)
            }
        }, ContextCompat.getMainExecutor(this))
    }

    private fun analyze(image: ImageProxy) {
        try {
            val now = SystemClock.elapsedRealtime()
            if (recognized || now < nextFrame) return
            nextFrame = now + 125
            val y = image.planes.firstOrNull() ?: return
            val text = decoder.decode(y.buffer, image.width, image.height, y.rowStride, y.pixelStride) ?: return
            val fields = pastedFields(text)
            if (fields == null) {
                runOnUiThread { invalidCode = true }
                return
            }
            recognized = true
            runOnUiThread { complete(RESULT_OK, fields) }
        } catch (_: RuntimeException) {
            // A bad frame or malformed QR must never reach Logcat or a crash reporter.
            runOnUiThread { invalidCode = true }
        } finally {
            image.close()
        }
    }

    private fun complete(result: Int, fields: PairFields? = null) {
        if (isFinishing || isDestroyed) return
        analysis?.clearAnalyzer()
        if (fields != null) window.decorView.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
        setResult(result, fields?.let(ScanHandoff::put))
        finish()
    }

    override fun onDestroy() {
        analysis?.clearAnalyzer()
        executor.shutdown()
        super.onDestroy()
    }
}

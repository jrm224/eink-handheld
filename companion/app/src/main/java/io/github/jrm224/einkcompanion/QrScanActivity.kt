package io.github.jrm224.einkcompanion

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.ImageFormat
import android.graphics.SurfaceTexture
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.media.ImageReader
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.view.Gravity
import android.view.Surface
import android.view.TextureView
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.FrameLayout
import android.widget.TextView
import android.widget.Toast
import com.google.zxing.PlanarYUVLuminanceSource
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Lightweight native Camera2 live QR scanner (no Play Services / CameraX needed).
 * Returns [EXTRA_QR_TEXT] with [Activity.RESULT_OK] as soon as a QR code is decoded.
 */
class QrScanActivity : Activity() {
    companion object {
        private const val TAG = "EInkQrScan"
        private const val REQ_CAMERA = 301
        const val EXTRA_QR_TEXT = "qr_text"
    }

    private lateinit var textureView: TextureView
    private var bgThread: HandlerThread? = null
    private var bgHandler: Handler? = null
    private var camera: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var reader: ImageReader? = null
    private val decoding = AtomicBoolean(false)
    private val finished = AtomicBoolean(false)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val root = FrameLayout(this).apply { setBackgroundColor(Color.BLACK) }

        textureView = TextureView(this)
        root.addView(textureView, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))

        val dp = resources.displayMetrics.density
        val prompt = TextView(this).apply {
            text = "Nakieruj aparat na kod QR"
            textSize = 17f
            setTextColor(Color.WHITE)
            setBackgroundColor(0x99000000.toInt())
            val p = (12 * dp).toInt()
            setPadding(p, p, p, p)
            gravity = Gravity.CENTER
        }
        root.addView(
            prompt,
            FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.TOP),
        )

        // Subtle square guide reticle in the center of the preview.
        val boxPx = (240 * dp).toInt()
        val reticle = android.view.View(this).apply {
            background = android.graphics.drawable.GradientDrawable().apply {
                setColor(Color.TRANSPARENT)
                setStroke((3 * dp).toInt(), Color.WHITE)
                cornerRadius = 12 * dp
            }
        }
        root.addView(reticle, FrameLayout.LayoutParams(boxPx, boxPx, Gravity.CENTER))

        val cancel = Button(this).apply {
            text = "Anuluj"
            setOnClickListener {
                setResult(RESULT_CANCELED)
                finish()
            }
        }
        root.addView(
            cancel,
            FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL).apply {
                bottomMargin = (28 * dp).toInt()
            },
        )
        setContentView(root)
    }

    override fun onResume() {
        super.onResume()
        startBg()
        if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(Manifest.permission.CAMERA), REQ_CAMERA)
            return
        }
        if (textureView.isAvailable) {
            openCamera()
        } else {
            textureView.surfaceTextureListener = surfaceListener
        }
    }

    override fun onPause() {
        closeCamera()
        stopBg()
        super.onPause()
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == REQ_CAMERA) {
            if (grantResults.firstOrNull() == PackageManager.PERMISSION_GRANTED) {
                if (textureView.isAvailable) openCamera() else textureView.surfaceTextureListener = surfaceListener
            } else {
                Toast.makeText(this, "Brak uprawnień do aparatu", Toast.LENGTH_SHORT).show()
                setResult(RESULT_CANCELED)
                finish()
            }
        }
    }

    private val surfaceListener = object : TextureView.SurfaceTextureListener {
        override fun onSurfaceTextureAvailable(surface: SurfaceTexture, width: Int, height: Int) {
            openCamera()
        }
        override fun onSurfaceTextureSizeChanged(surface: SurfaceTexture, width: Int, height: Int) = Unit
        override fun onSurfaceTextureDestroyed(surface: SurfaceTexture) = true
        override fun onSurfaceTextureUpdated(surface: SurfaceTexture) = Unit
    }

    private fun startBg() {
        if (bgThread != null) return
        bgThread = HandlerThread("QrCamera").apply { start() }
        bgHandler = Handler(bgThread!!.looper)
    }

    private fun stopBg() {
        bgThread?.quitSafely()
        runCatching { bgThread?.join(500) }
        bgThread = null
        bgHandler = null
    }

    @SuppressLint("MissingPermission")
    private fun openCamera() {
        if (camera != null || finished.get()) return
        val mgr = getSystemService(CameraManager::class.java)
        val camId = mgr.cameraIdList.firstOrNull { id ->
            mgr.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_BACK
        } ?: mgr.cameraIdList.firstOrNull()
        if (camId == null) {
            Toast.makeText(this, "Brak aparatu w telefonie", Toast.LENGTH_SHORT).show()
            finish()
            return
        }
        runCatching {
            mgr.openCamera(
                camId,
                object : CameraDevice.StateCallback() {
                    override fun onOpened(dev: CameraDevice) {
                        camera = dev
                        startPreview(dev)
                    }
                    override fun onDisconnected(dev: CameraDevice) {
                        dev.close()
                        camera = null
                    }
                    override fun onError(dev: CameraDevice, error: Int) {
                        Log.w(TAG, "camera error $error")
                        dev.close()
                        camera = null
                        runOnUiThread {
                            Toast.makeText(this@QrScanActivity, "Błąd aparatu ($error)", Toast.LENGTH_SHORT).show()
                            finish()
                        }
                    }
                },
                bgHandler,
            )
        }.onFailure { e ->
            Log.w(TAG, "openCamera failed", e)
            Toast.makeText(this, "Nie można otworzyć aparatu", Toast.LENGTH_SHORT).show()
            finish()
        }
    }

    private fun startPreview(dev: CameraDevice) {
        val st = textureView.surfaceTexture ?: return
        st.setDefaultBufferSize(1280, 720)
        val previewSurface = Surface(st)

        val imgReader = ImageReader.newInstance(640, 480, ImageFormat.YUV_420_888, 2).apply {
            setOnImageAvailableListener({ r ->
                val img = r.acquireLatestImage() ?: return@setOnImageAvailableListener
                if (finished.get() || !decoding.compareAndSet(false, true)) {
                    img.close()
                    return@setOnImageAvailableListener
                }
                try {
                    val w = img.width
                    val h = img.height
                    val plane = img.planes[0]
                    val rowStride = plane.rowStride
                    val buf = plane.buffer
                    val yBytes = ByteArray(w * h)
                    if (rowStride == w) {
                        buf.get(yBytes, 0, w * h)
                    } else {
                        val row = ByteArray(rowStride)
                        for (rIdx in 0 until h) {
                            val toRead = minOf(rowStride, buf.remaining())
                            buf.get(row, 0, toRead)
                            System.arraycopy(row, 0, yBytes, rIdx * w, w)
                        }
                    }
                    val decoded = decodeYPlane(yBytes, w, h)
                    if (decoded != null && finished.compareAndSet(false, true)) {
                        runOnUiThread {
                            setResult(RESULT_OK, Intent().putExtra(EXTRA_QR_TEXT, decoded))
                            finish()
                        }
                    }
                } catch (e: Exception) {
                    Log.d(TAG, "frame decode error: ${e.message}")
                } finally {
                    img.close()
                    decoding.set(false)
                }
            }, bgHandler)
        }
        reader = imgReader

        runCatching {
            @Suppress("DEPRECATION")
            dev.createCaptureSession(
                listOf(previewSurface, imgReader.surface),
                object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(s: CameraCaptureSession) {
                        if (finished.get() || camera == null) return
                        session = s
                        val req = dev.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                            addTarget(previewSurface)
                            addTarget(imgReader.surface)
                            set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE)
                            set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
                        }
                        runCatching { s.setRepeatingRequest(req.build(), null, bgHandler) }
                    }
                    override fun onConfigureFailed(s: CameraCaptureSession) {
                        Log.w(TAG, "capture session configure failed")
                    }
                },
                bgHandler,
            )
        }.onFailure { Log.w(TAG, "createCaptureSession failed", it) }
    }

    private fun decodeYPlane(y: ByteArray, w: Int, h: Int): String? {
        val src = PlanarYUVLuminanceSource(y, w, h, 0, 0, w, h, false)
        QrCodes.decodeSource(src)?.let { return it }
        // Try 90° clockwise rotation for portrait-held phone sensors.
        val rot = ByteArray(w * h)
        for (r in 0 until h) {
            val dstCol = h - 1 - r
            for (c in 0 until w) {
                rot[c * h + dstCol] = y[r * w + c]
            }
        }
        return QrCodes.decodeSource(PlanarYUVLuminanceSource(rot, h, w, 0, 0, h, w, false))
    }

    private fun closeCamera() {
        runCatching { session?.close() }
        session = null
        runCatching { camera?.close() }
        camera = null
        runCatching { reader?.close() }
        reader = null
    }
}

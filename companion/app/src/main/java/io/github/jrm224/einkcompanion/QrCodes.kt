package io.github.jrm224.einkcompanion

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.EncodeHintType
import com.google.zxing.LuminanceSource
import com.google.zxing.RGBLuminanceSource
import com.google.zxing.common.GlobalHistogramBinarizer
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel
import com.google.zxing.qrcode.encoder.Encoder
import java.net.URI

/** One saved QR code synced to the handheld's offline NVS wallet (`qr1`). */
data class QrEntry(
    val label: String,
    val text: String,
    val size: Int,
    val hexBits: String,
)

/**
 * QR encoding, image/screenshot decoding, and BLE sync lines (`QC` / `QA`)
 * for the handheld's offline QR code wallet.
 */
object QrCodes {
    const val MAX_CODES = 16
    private const val MAX_MODULES = 65

    /**
     * Encodes `text` into a minimal QR module bit-matrix (`size` in `21..65`)
     * packed row-major MSB-first as lowercase hex (matching `handheld_ui::qr`).
     */
    fun encodeText(text: String): Pair<Int, String>? {
        val trimmed = text.trim()
        if (trimmed.isEmpty()) return null
        val hints = mapOf(EncodeHintType.CHARACTER_SET to "UTF-8")
        for (ecc in listOf(ErrorCorrectionLevel.M, ErrorCorrectionLevel.L)) {
            val qr = runCatching { Encoder.encode(trimmed, ecc, hints) }.getOrNull() ?: continue
            val m = qr.matrix ?: continue
            val n = m.width
            if (n != m.height || n < 21 || n > MAX_MODULES) continue
            val out = ByteArray((n * n + 7) / 8)
            var idx = 0
            for (r in 0 until n) {
                for (c in 0 until n) {
                    if (m.get(c, r).toInt() != 0) {
                        out[idx / 8] = (out[idx / 8].toInt() or (0x80 ushr (idx % 8))).toByte()
                    }
                    idx++
                }
            }
            val hex = StringBuilder(out.size * 2)
            for (b in out) hex.append("%02x".format(b.toInt() and 0xFF))
            return n to hex.toString()
        }
        return null
    }

    /** Creates a ready-to-save [QrEntry] from a payload string and optional label. */
    fun createEntry(text: String, label: String? = null): QrEntry? {
        val (size, hex) = encodeText(text) ?: return null
        val cleanLabel = (label?.trim().takeUnless { it.isNullOrEmpty() } ?: suggestLabel(text))
            .replace('\t', ' ')
            .replace('\n', ' ')
            .take(40)
        return QrEntry(cleanLabel, text.trim(), size, hex)
    }

    /** Friendly default label derived from the scanned QR payload. */
    fun suggestLabel(text: String): String {
        val t = text.trim()
        if (t.startsWith("P|+")) return "Paczkomat"
        if (t.startsWith("WIFI:", ignoreCase = true)) {
            val ssid = Regex("""S:([^;]+)""").find(t)?.groupValues?.getOrNull(1)?.trim()
            return if (!ssid.isNullOrEmpty()) "Wi-Fi $ssid".take(32) else "Wi-Fi"
        }
        if (t.startsWith("http://", ignoreCase = true) || t.startsWith("https://", ignoreCase = true)) {
            val host = runCatching { URI(t).host?.removePrefix("www.") }.getOrNull()
            if (!host.isNullOrBlank()) return host.take(32)
        }
        return "Kod QR"
    }

    /** Decodes a QR code from a picked image URI (photo or screenshot). */
    fun decodeUri(ctx: Context, uri: Uri): String? {
        val raw = ctx.contentResolver.openInputStream(uri)?.use { BitmapFactory.decodeStream(it) } ?: return null
        return try {
            decodeBitmap(raw)
        } finally {
            raw.recycle()
        }
    }

    /** Decodes a QR code from a [Bitmap] (downscaling huge photos and trying normal/inverted binarizers). */
    fun decodeBitmap(src: Bitmap): String? {
        val maxDim = 1200
        val bmp = if (src.width > maxDim || src.height > maxDim) {
            val scale = maxDim.toFloat() / maxOf(src.width, src.height)
            Bitmap.createScaledBitmap(
                src,
                (src.width * scale).toInt().coerceAtLeast(1),
                (src.height * scale).toInt().coerceAtLeast(1),
                true,
            )
        } else {
            src
        }
        return try {
            val w = bmp.width
            val h = bmp.height
            val pixels = IntArray(w * h)
            bmp.getPixels(pixels, 0, w, 0, 0, w, h)
            val source: LuminanceSource = RGBLuminanceSource(w, h, pixels)
            decodeSource(source) ?: decodeSource(source.invert())
        } finally {
            if (bmp !== src) bmp.recycle()
        }
    }

    /** Tries Hybrid + GlobalHistogram binarizers on a ZXing [LuminanceSource]. */
    fun decodeSource(source: LuminanceSource): String? {
        val reader = QRCodeReader()
        val hints = mapOf(
            DecodeHintType.TRY_HARDER to true,
            DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE),
        )
        for (binarizer in listOf(HybridBinarizer(source), GlobalHistogramBinarizer(source))) {
            val res = runCatching { reader.decode(BinaryBitmap(binarizer), hints) }.getOrNull()
            reader.reset()
            val text = res?.text?.trim()
            if (!text.isNullOrEmpty()) return text
        }
        return null
    }

    /** Full atomic sync batch (`QC` + one `QA` per saved QR code) for the handheld. */
    fun syncLines(ctx: Context): List<String> {
        val out = mutableListOf("QC")
        for (e in Store.qrCodes(ctx).take(MAX_CODES)) {
            val lbl = e.label.replace('\t', ' ').replace('\n', ' ').ifBlank { "Kod QR" }
            out += "QA\t$lbl\t${e.size}\t${e.hexBits}"
        }
        return out
    }
}

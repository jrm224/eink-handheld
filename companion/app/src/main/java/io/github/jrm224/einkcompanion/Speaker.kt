package io.github.jrm224.einkcompanion

import android.content.Context
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Locale

/**
 * Text to speech for the handheld's speaker: Android's TTS renders to a
 * WAV file, which is resampled to 16 kHz and streamed by [LinkService].
 */
object Speaker {
    private var tts: TextToSpeech? = null
    private var ready = false
    private val pending = mutableListOf<() -> Unit>()
    private var seq = 0

    fun say(ctx: Context, lang: String, text: String) {
        val app = ctx.applicationContext
        val job = { synth(app, lang, text) }
        synchronized(this) {
            if (tts == null) {
                tts = TextToSpeech(app) { status ->
                    synchronized(this) {
                        ready = status == TextToSpeech.SUCCESS
                        LinkService.log("tts init: ${if (ready) "ok" else "failed ($status)"}")
                        if (ready) pending.forEach { it() } else { tts?.shutdown(); tts = null } // the next say() tries again
                        pending.clear()
                    }
                }
            }
            if (ready) job() else pending += job
        }
    }

    private fun synth(ctx: Context, lang: String, text: String) {
        val t = tts ?: return
        if (!ready) return
        val locale = Locale.forLanguageTag(lang)
        val avail = t.setLanguage(locale)
        if (avail < TextToSpeech.LANG_AVAILABLE) {
            LinkService.log("tts: no voice for $lang ($avail)")
            return
        }
        val file = File(ctx.cacheDir, "tts.wav")
        val id = "u${++seq}"
        t.setOnUtteranceProgressListener(object : UtteranceProgressListener() {
            override fun onStart(utteranceId: String?) {}
            override fun onDone(utteranceId: String?) {
                if (utteranceId != id) return
                val pcm = readWav(file) ?: return LinkService.log("tts: bad wav")
                file.delete()
                LinkService.log("tts: ${"%.1f".format(pcm.size / 16000.0)}s of speech ($lang)")
                LinkService.playOnHandheld(pcm)
            }
            @Deprecated("Deprecated in Java")
            override fun onError(utteranceId: String?) {
                LinkService.log("tts: synthesis failed")
            }
        })
        t.synthesizeToFile(text, null, file, id)
    }

    /** 16-bit PCM WAV -> mono 16 kHz samples (linear resampling). */
    fun readWav(f: File): ShortArray? {
        val b = runCatching { f.readBytes() }.getOrNull() ?: return null
        if (b.size < 44) return null
        val bb = ByteBuffer.wrap(b).order(ByteOrder.LITTLE_ENDIAN)
        var p = 12
        var rate = 16000
        var channels = 1
        while (p + 8 <= b.size) {
            val id = String(b, p, 4)
            val len = bb.getInt(p + 4)
            if (id == "fmt ") {
                channels = bb.getShort(p + 10).toInt()
                rate = bb.getInt(p + 12)
            } else if (id == "data") {
                val n = minOf(len, b.size - p - 8) / 2 / channels
                val src = ShortArray(n) { bb.getShort(p + 8 + it * 2 * channels) }
                if (rate == 16000) return src
                val out = ShortArray((n.toLong() * 16000 / rate).toInt())
                for (i in out.indices) {
                    val x = i.toDouble() * rate / 16000
                    val j = x.toInt().coerceAtMost(n - 2)
                    val fr = x - j
                    out[i] = (src[j] * (1 - fr) + src[j + 1] * fr).toInt().toShort()
                }
                return out
            }
            p += 8 + len + (len and 1)
        }
        return null
    }
}

package io.github.jrm224.einkcompanion

import android.content.Context
import android.content.Intent
import android.media.AudioFormat
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import java.io.File

/**
 * Speech to text for voice replies, with Android's recognizer reading the
 * recording from a file (on-device Polish model when available, so it works
 * offline and nothing leaves the phone).
 */
object Transcriber {
    private val main = Handler(Looper.getMainLooper())

    /** `done` gets the text, or an error message (Polish, shown on the handheld). */
    fun transcribe(ctx: Context, pcm: ShortArray, done: (Result<String>) -> Unit) = main.post {
        try {
            run(ctx, normalize(pcm), done)
        } catch (e: Exception) {
            LinkService.log("transcribe failed: $e")
            done(Result.failure(Exception("Błąd rozpoznawania: ${e.javaClass.simpleName}")))
        }
    }

    /** Scales the recording up to about -3 dBFS (at most 8x). */
    private fun normalize(pcm: ShortArray): ShortArray {
        val peak = pcm.maxOfOrNull { kotlin.math.abs(it.toInt()) } ?: return pcm
        if (peak == 0) return pcm
        val gain = (23000.0 / peak).coerceIn(1.0, 8.0)
        return ShortArray(pcm.size) { (pcm[it] * gain).toInt().coerceIn(-32768, 32767).toShort() }
    }

    private fun run(ctx: Context, pcm: ShortArray, done: (Result<String>) -> Unit) {
        val file = File(ctx.cacheDir, "voice.pcm")
        file.writeBytes(pcm.toLeBytes())
        val pfd = ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)

        val onDevice = SpeechRecognizer.isOnDeviceRecognitionAvailable(ctx)
        val sr = if (onDevice) SpeechRecognizer.createOnDeviceSpeechRecognizer(ctx) else SpeechRecognizer.createSpeechRecognizer(ctx)
        LinkService.log("transcribing ${pcm.size / 16000.0}s (${if (onDevice) "on-device" else "online"})")
        val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
            putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
            putExtra(RecognizerIntent.EXTRA_LANGUAGE, "pl-PL")
            putExtra(RecognizerIntent.EXTRA_PREFER_OFFLINE, true)
            putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE, pfd)
            putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE_CHANNEL_COUNT, 1)
            putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE_ENCODING, AudioFormat.ENCODING_PCM_16BIT)
            putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE_SAMPLING_RATE, 16000)
            // Whole recording, not just the first sentence: results per segment.
            putExtra(RecognizerIntent.EXTRA_SEGMENTED_SESSION, RecognizerIntent.EXTRA_AUDIO_SOURCE)
        }
        val parts = mutableListOf<String>()
        var finished = false
        fun finish(r: Result<String>) {
            if (finished) return
            finished = true
            sr.destroy()
            pfd.close()
            file.delete()
            done(r)
        }
        sr.setRecognitionListener(object : RecognitionListener {
            override fun onSegmentResults(b: Bundle) {
                b.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull()?.let { parts += it }
            }
            override fun onEndOfSegmentedSession() = finish(text(parts))
            override fun onResults(b: Bundle) {
                b.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull()?.let { parts += it }
                finish(text(parts))
            }
            override fun onError(error: Int) {
                LinkService.log("recognizer error $error")
                if (parts.isNotEmpty()) return finish(text(parts))
                if (error == SpeechRecognizer.ERROR_LANGUAGE_UNAVAILABLE || error == SpeechRecognizer.ERROR_LANGUAGE_NOT_SUPPORTED) {
                    if (onDevice) runCatching { sr.triggerModelDownload(intent) }
                    return finish(Result.failure(Exception("Brak polskiego modelu mowy na telefonie – pobieram, spróbuj za kilka minut.")))
                }
                finish(Result.failure(Exception(when (error) {
                    SpeechRecognizer.ERROR_NO_MATCH, SpeechRecognizer.ERROR_SPEECH_TIMEOUT -> "Nie rozpoznano mowy."
                    SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS -> "Brak uprawnienia do mikrofonu w aplikacji na telefonie."
                    SpeechRecognizer.ERROR_NETWORK, SpeechRecognizer.ERROR_NETWORK_TIMEOUT -> "Brak sieci do rozpoznawania mowy."
                    else -> "Błąd rozpoznawania mowy ($error)."
                })))
            }
            override fun onReadyForSpeech(p: Bundle?) {}
            override fun onBeginningOfSpeech() {}
            override fun onRmsChanged(v: Float) {}
            override fun onBufferReceived(b: ByteArray?) {}
            override fun onEndOfSpeech() {}
            override fun onPartialResults(b: Bundle?) {}
            override fun onEvent(t: Int, b: Bundle?) {}
        })
        sr.startListening(intent)
        // Safety net: never leave the handheld waiting forever.
        main.postDelayed({ finish(if (parts.isNotEmpty()) text(parts) else Result.failure(Exception("Rozpoznawanie trwało za długo."))) }, 30_000)
    }

    private fun text(parts: List<String>): Result<String> {
        val t = parts.joinToString(" ").trim().replaceFirstChar { it.uppercase() }
        return if (t.isEmpty()) Result.failure(Exception("Nie rozpoznano mowy.")) else Result.success(t)
    }
}

package io.github.jrm224.einkcompanion

import android.util.Base64
import org.json.JSONArray
import org.json.JSONObject
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.sin

/**
 * Rozmowa Live: one Gemini Live session (WebSocket, see [WebSocket]) per
 * Rozmowa session. Push-to-talk turns use manual activity detection: each
 * recording is `activityStart`, its audio streamed as 16 kHz PCM while the
 * handheld records, then `activityEnd`. The model answers with 24 kHz audio,
 * resampled to 16 kHz and handed to [Events.speech] as it arrives; both
 * sides are transcribed, and [Events.turn] gets the transcripts as soon as
 * the model has generated its reply. (The server streams the audio at about
 * real time, so that is well before the speech ends.)
 *
 * All calls are non-blocking (frames go out on one sender thread, in
 * order); events arrive on the reader thread.
 */
class LiveTutor private constructor(private val ws: WebSocket, val model: String, private val events: Events) {
    interface Events {
        /** The model's next piece of speech (16 kHz); `first`: a new utterance starts. */
        fun speech(pcm: ShortArray, first: Boolean)
        /** The model's speech so far is void (interrupted, or muted by the user). */
        fun speechCancelled()
        /** All of the reply's speech went to [speech]. */
        fun speechDone()
        /** The reply is generated (its speech may still be arriving), or was cut short. */
        fun turn(t: Turn)
        /** The session is over (server closed it or the network failed). */
        fun closed(reason: String)
    }

    /**
     * One model turn: what the learner said ([heard]) and the reply ([say]).
     * Times in ms from the end of the learner's turn (or the opener) to the
     * first audio and to the end of generation; [audioMs]: speech received
     * by then.
     */
    data class Turn(val heard: String, val say: String, val interrupted: Boolean, val firstAudioMs: Long, val totalMs: Long, val audioMs: Long)

    private val tx = Executors.newSingleThreadScheduledExecutor()
    /** Guards the turn state below; [Events] are called with it held. */
    private val lock = Any()

    // Upstream: the learner's audio not sent yet (100 ms batches).
    private var pending = ShortArray(0)
    private var learnerSpeaking = false

    // Downstream state of the current model turn (guarded by `lock`).
    private var turnStart = 0L
    private var firstAudio = 0L
    private var audioSamples = 0L
    private val heard = StringBuilder()
    private val say = StringBuilder()
    private var speaking = false
    /** [Events.turn] was called for this turn. */
    private var reported = false
    /** Drop the rest of this model turn's audio (user stopped it). */
    private var muted = false
    /** The learner cancelled the recording: drop the whole reply. */
    private var discard = false
    /** The model's previous turn may still trickle in after an interruption. */
    private var stale = false
    private var resampler = Resampler()
    @Volatile private var open = true

    val isOpen get() = open && ws.isOpen

    private fun start() {
        thread(name = "live-read") {
            var reason = "zamknięte"
            try {
                while (true) {
                    val msg = ws.read() ?: break
                    handle(JSONObject(msg))
                }
                reason = ws.closeReason ?: reason
            } catch (e: Exception) {
                reason = e.toString()
            }
            close()
            LinkService.log("live: closed ($reason)")
            events.closed(reason)
        }
    }

    /** Runs `block` on the sender thread (dropped once closed). */
    private fun post(block: () -> Unit) {
        if (open) runCatching { tx.execute(block) }
    }

    private fun send(o: JSONObject) = post {
        runCatching { ws.sendText(o.toString()) }.onFailure { LinkService.log("live: send failed: $it"); close() }
    }

    private fun realtime(key: String, value: Any) = send(JSONObject().put("realtimeInput", JSONObject().put(key, value)))

    /** Makes the tutor speak first (a text turn the learner doesn't see). */
    /**
     * Starts the conversation: `history` (earlier turns as text, when a saved
     * conversation is resumed) then the user message `text`, which the tutor
     * answers.
     */
    fun opener(text: String, history: JSONArray = JSONArray()) {
        synchronized(lock) { newTurn(); heard.setLength(0) }
        val turns = JSONArray(history.toString()).put(GeminiClient.turn("user", text))
        send(JSONObject().put("clientContent", JSONObject().put("turns", turns).put("turnComplete", true)))
    }

    /** The learner starts speaking: interrupts the tutor if it is still talking. */
    fun begin() {
        synchronized(lock) {
            learnerSpeaking = true
            if (turnStart != 0L) {
                // Reply still being generated or played: it is cut off here.
                stale = true
                cancelSpeech()
                finishTurn(interrupted = true)
            }
            heard.setLength(0)
        }
        post { pending = ShortArray(0) }
        realtime("activityStart", JSONObject())
    }

    /** 1..N 20 ms IMA-ADPCM blocks from the handheld (`value`: u16 starting seq + blocks). */
    fun audio(value: ByteArray) {
        if (value.size < 6) return
        post {
            if (!learnerSpeaking) return@post
            var off = 2
            while (off + 4 < value.size) {
                val end = minOf(off + Adpcm.BLOCK, value.size)
                pending += Adpcm.decode(value, off, end)
                off = end
            }
            if (pending.size >= 1600) flushAudio()
        }
    }

    private fun flushAudio() {
        if (pending.isEmpty()) return
        val bytes = pending.toLeBytes()
        pending = ShortArray(0)
        runCatching {
            ws.sendText(JSONObject().put("realtimeInput", JSONObject().put("audio", JSONObject()
                .put("mimeType", "audio/pcm;rate=16000").put("data", Base64.encodeToString(bytes, Base64.NO_WRAP)))).toString())
        }.onFailure { close() }
    }

    /** 16 kHz PCM from elsewhere (benchmarks), sent like handheld audio. */
    fun audioPcm(pcm: ShortArray) = post {
        if (!learnerSpeaking) return@post
        pending += pcm
        if (pending.size >= 1600) flushAudio()
    }

    /** The learner finished speaking (`cancel`: they dropped the recording, ignore the reply). */
    fun end(cancel: Boolean = false) {
        post {
            flushAudio()
            val started = synchronized(lock) {
                learnerSpeaking = false
                newTurn()
                discard = cancel
                turnStart
            }
            // No reply at all: give up on the session (the caller then answers without Live).
            runCatching {
                tx.schedule({
                    if (synchronized(lock) { turnStart == started && !reported }) {
                        LinkService.log("live: no reply in $STALL_S s")
                        close()
                    }
                }, STALL_S, TimeUnit.SECONDS)
            }
        }
        realtime("activityEnd", JSONObject())
    }

    /** The user stopped the speech on the handheld: drop the rest of this reply. */
    fun mute() = synchronized(lock) {
        if (turnStart != 0L) muted = true
    }

    /** Closes the session (any thread, any number of times); the reader then reports [Events.closed]. */
    fun close() {
        open = false
        ws.close()
        tx.shutdownNow()
    }

    private fun newTurn() {
        turnStart = System.currentTimeMillis()
        firstAudio = 0L
        audioSamples = 0L
        say.setLength(0)
        speaking = false
        reported = false
        muted = false
        discard = false
        resampler = Resampler()
    }

    private fun cancelSpeech() {
        if (speaking) events.speechCancelled()
        speaking = false
    }

    private fun report(interrupted: Boolean) {
        if (reported) return
        reported = true
        val t = Turn(
            heard.toString().trim(), say.toString().trim(), interrupted,
            if (firstAudio == 0L) -1 else firstAudio - turnStart, System.currentTimeMillis() - turnStart, audioSamples / 16,
        )
        if (!discard) events.turn(t)
    }

    private fun finishTurn(interrupted: Boolean) {
        report(interrupted)
        turnStart = 0L
    }

    private fun handle(o: JSONObject) {
        o.optJSONObject("goAway")?.let { LinkService.log("live: server goAway ${it.optString("timeLeft")}") }
        val sc = o.optJSONObject("serverContent") ?: return
        synchronized(lock) {
            val input = sc.optJSONObject("inputTranscription")?.optString("text")
            if (stale) {
                // Leftovers of the reply the learner talked over.
                if (sc.optBoolean("interrupted") || sc.optBoolean("turnComplete")) stale = false
                else if (learnerSpeaking) input?.let { heard.append(it) }
                return
            }
            input?.let { heard.append(it) }
            if (learnerSpeaking || turnStart == 0L) return
            sc.optJSONObject("outputTranscription")?.optString("text")?.let { say.append(it) }
            val parts = sc.optJSONObject("modelTurn")?.optJSONArray("parts")
            for (i in 0 until (parts?.length() ?: 0)) {
                val data = parts!!.getJSONObject(i).optJSONObject("inlineData")?.optString("data") ?: continue
                if (firstAudio == 0L) firstAudio = System.currentTimeMillis()
                val raw = Base64.decode(data, Base64.DEFAULT)
                val bb = ByteBuffer.wrap(raw).order(ByteOrder.LITTLE_ENDIAN)
                val pcm24 = ShortArray(raw.size / 2) { bb.getShort(it * 2) }
                val pcm = resampler.process(pcm24)
                audioSamples += pcm.size
                if (!muted && !discard && pcm.isNotEmpty()) {
                    events.speech(pcm, !speaking)
                    speaking = true
                }
            }
            if (sc.optBoolean("generationComplete")) report(interrupted = false)
            if (sc.optBoolean("interrupted")) {
                cancelSpeech()
                finishTurn(interrupted = true)
            } else if (sc.optBoolean("turnComplete")) {
                if (speaking) events.speechDone()
                speaking = false
                finishTurn(interrupted = false)
            }
        }
    }

    /** 24 kHz → 16 kHz: windowed-sinc low-pass (7 kHz) at the two output phases. */
    private class Resampler {
        private var buf = FloatArray(TAPS) // history (zeros at the start)
        private var pos = TAPS.toDouble()

        fun process(input: ShortArray): ShortArray {
            buf = buf.copyOf(buf.size + input.size).also { for (i in input.indices) it[buf.size + i] = input[i].toFloat() }
            val out = ArrayList<Short>(input.size * 2 / 3 + 2)
            while (pos.toInt() + TAPS < buf.size) {
                val base = pos.toInt()
                val k = if (pos - base < 0.25) K0 else K1
                var acc = 0f
                for (m in k.indices) acc += buf[base - TAPS + 1 + m] * k[m]
                out.add(acc.toInt().coerceIn(-32768, 32767).toShort())
                pos += 1.5
            }
            val drop = pos.toInt() - TAPS
            if (drop > 0) {
                buf = buf.copyOfRange(drop, buf.size)
                pos -= drop
            }
            return out.toShortArray()
        }

        companion object {
            private const val TAPS = 16
            private fun kernel(frac: Double): FloatArray {
                val fc = 7000.0 / 24000.0
                val k = DoubleArray(2 * TAPS) { m ->
                    val t = (m - TAPS + 1) - frac
                    val sinc = if (t == 0.0) 1.0 else sin(2 * PI * fc * t) / (PI * t) / (2 * fc)
                    val w = 0.5 + 0.5 * cos(PI * t / TAPS) // Hann
                    sinc * w
                }
                val sum = k.sum()
                return FloatArray(k.size) { (k[it] / sum).toFloat() }
            }
            private val K0 = kernel(0.0)
            private val K1 = kernel(0.5)
        }
    }

    companion object {
        private const val URL = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent"
        /** Seconds after the learner's turn without any reply before Live is given up. */
        private const val STALL_S = 20L

        /**
         * Tried in order until one sets up. Live bench 2026-10-21 (Bench.kt,
         * 5 s Russian / German learner turn, from `activityEnd`): 3.8 Live
         * first audio 0.9-1.7 s (median ~1.0 s), reply generated in 1.4-2.4 s,
         * short turns as asked; 3.1 Flash Live first audio 0.8-1.5 s but
         * replies ~twice as long and generated in ~3 s; 2.5 native audio
         * 2-2.8 s to the first audio. Setup takes 0.4-1 s for all.
         */
        val MODELS = listOf("gemini-3.8-live", "gemini-3.1-flash-live-preview", "gemini-2.5-flash-native-audio-latest")

        private val VOICES = mapOf("ru-RU" to "Kore", "de-DE" to "Kore", "it-IT" to "Kore")

        /**
         * Connects and sets up a session (blocking, a few seconds at most per
         * model); null if no model could be set up.
         */
        fun open(key: String, lang: String, system: String, events: Events, models: List<String> = MODELS): LiveTutor? {
            for (model in models) {
                val t0 = System.currentTimeMillis()
                var ws: WebSocket? = null
                try {
                    ws = WebSocket.connect(URL, mapOf("x-goog-api-key" to key))
                    val tConnect = System.currentTimeMillis() - t0
                    ws.sendText(setup(model, lang, system).toString())
                    val reply = ws.read() ?: throw Exception("closed: ${ws.closeReason}")
                    if (!JSONObject(reply).has("setupComplete")) throw Exception("unexpected reply ${reply.take(120)}")
                    ws.readTimeout = 0 // set up: from now on the session idles between turns
                    LinkService.log("live: $model ready in ${System.currentTimeMillis() - t0} ms (connect $tConnect ms)")
                    return LiveTutor(ws, model, events).also { it.start() }
                } catch (e: Exception) {
                    ws?.close()
                    LinkService.log("live: $model setup failed after ${System.currentTimeMillis() - t0} ms: ${e.message?.take(160)}")
                }
            }
            return null
        }

        private fun setup(model: String, lang: String, system: String): JSONObject = JSONObject().put("setup", JSONObject()
            .put("model", "models/$model")
            .put("generationConfig", JSONObject()
                .put("responseModalities", JSONArray().put("AUDIO"))
                .put("speechConfig", JSONObject().put("voiceConfig", JSONObject()
                    .put("prebuiltVoiceConfig", JSONObject().put("voiceName", VOICES[lang] ?: "Kore")))))
            .put("systemInstruction", JSONObject().put("parts", JSONArray().put(JSONObject().put("text", system))))
            .put("realtimeInputConfig", JSONObject().put("automaticActivityDetection", JSONObject().put("disabled", true)))
            .put("inputAudioTranscription", JSONObject())
            .put("outputAudioTranscription", JSONObject()))
    }
}

package com.jeremimiller.einkcompanion

import android.content.Context
import android.os.Bundle
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener
import android.util.Base64
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.util.Locale
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

/**
 * Debug benchmark of Gemini transcription latency (results in logcat, tag
 * LinkService, lines starting with "bench"). Runs on the phone so the API
 * key never leaves it. The test audio is Polish TTS rendered to a file
 * (never played). Triggered from adb:
 *
 *     am start -n com.jeremimiller.einkcompanion/.MainActivity --es bench list
 *     am start ... --es bench run --es models a,b --es configs default,budget0 --ei n 4
 *
 * `--es bench live [--es models a,b] [--es lang de-DE|ru-RU] [--ei n 3]
 * [--ez handheld true]` runs Rozmowa Live sessions (see [LiveTutor]) with
 * a TTS-rendered sentence as the learner's turn, streamed at real time,
 * and logs setup time, time from `activityEnd` to the first audio, turn
 * time and both transcripts. `handheld`: stream the replies to the
 * handheld speaker (mute it first) to test the speech path.
 *
 * `--es bench local [--ei n 3] [--es model <file>] [--es backend gpu|cpu|npu|tensor]
 * [--ez gemini false]` compares the on-device model ([LocalLlm])
 * with Gemini on the same requests: a Polish transcription, and a Russian
 * spoken sentence checked against the right and a wrong expected sentence.
 */
object Bench {
    private const val SAMPLE = "Cześć kochanie, będę w domu około szóstej. Po drodze kupię jeszcze chleb, mleko i jakieś owoce. " +
        "Daj znać, czy potrzebujesz czegoś jeszcze, to wezmę."
    private const val PROMPT = """Przepisz dosłownie nagraną wypowiedź (zwykle po polsku) w języku, w którym ją wypowiedziano.
Dodaj interpunkcję i wielkie litery. Nie dodawaj komentarzy, cudzysłowów ani markdown.
Jeśli nie słychać mowy, zwróć pusty tekst."""

    private fun log(s: String) = LinkService.log("bench: $s")

    fun start(ctx: Context, extras: Bundle) {
        val app = ctx.applicationContext
        val mode = extras.getString("bench") ?: return
        val models = extras.getString("models")?.split(',')?.map { it.trim() }?.filter { it.isNotEmpty() }.orEmpty()
        val configs = extras.getString("configs")?.split(',')?.map { it.trim() }?.filter { it.isNotEmpty() } ?: listOf("default")
        val n = extras.getInt("n", 3)
        thread(name = "bench") {
            val key = Store.geminiKey(app)
            if (key.isNullOrBlank()) return@thread log("no key")
            runCatching {
                when (mode) {
                    "list" -> list(key)
                    "local" -> {
                        LocalLlm.use(extras.getString("model") ?: "gemma-4-E4B-it.litertlm", extras.getString("backend") ?: "gpu")
                        local(app, n, extras.getBoolean("gemini", true))
                    }
                    "live" -> live(app, key, models.ifEmpty { LiveTutor.MODELS }, extras.getString("lang") ?: "de-DE", n, extras.getBoolean("handheld"))
                    else -> run(app, key, models, configs, n)
                }
            }.onFailure { log("failed: $it") }
        }
    }

    private fun list(key: String) {
        val c = URL("https://generativelanguage.googleapis.com/v1beta/models?pageSize=200").openConnection() as HttpURLConnection
        c.setRequestProperty("x-goog-api-key", key)
        val a = JSONObject(c.inputStream.bufferedReader().readText()).getJSONArray("models")
        for (i in 0 until a.length()) {
            val m = a.getJSONObject(i)
            val methods = m.optJSONArray("supportedGenerationMethods")?.toString().orEmpty()
            val name = m.getString("name").removePrefix("models/")
            if ("bidiGenerateContent" in methods) log("live model $name")
            else if ("generateContent" in methods && "flash" in name) log("model $name thinking=${m.optBoolean("thinking")}")
        }
    }

    /**
     * On-device Gemma vs Gemini on the same requests (answers and times
     * logged): a Polish transcription, and a spoken Russian sentence checked
     * against the right and a wrong expected sentence, in one step (audio and
     * judgement together) and in two (transcribe, then judge the text).
     */
    private fun local(ctx: Context, n: Int, gemini: Boolean) {
        if (!LocalLlm.available(ctx)) return log("local: no model at ${LocalLlm.modelFile(ctx)}")
        val audio = { text: String, lang: String ->
            val pcm = render(ctx, text, lang).let { f -> Speaker.readWav(f).also { f.delete() } } ?: ShortArray(0)
            GeminiClient.audio(pcm) to pcm.size / 16000.0
        }
        val (pl, plSec) = audio(SAMPLE, "pl-PL")
        val (ru, ruSec) = audio("Я живу в Москве.", "ru-RU")
        val verdictRules = """verdict: "g" if it means the same as the expected sentence and is correct (word order or synonyms are fine), "c" if the meaning matches but there is a small grammar mistake, "w" if the meaning is different, it is incomplete, or nothing was said. note: one short sentence in Polish."""
        val oneStep = { expected: String -> """A Polish learner was asked to say in Russian: "Mieszkam w Moskwie." The expected Russian sentence is: "$expected".
Transcribe exactly what the learner said, in Cyrillic (heard), then compare its meaning with the expected sentence.
$verdictRules""" }
        val judge = { expected: String, heard: String -> """A Polish learner was asked to say in Russian: "Mieszkam w Moskwie." The expected Russian sentence is: "$expected". The learner said: "$heard".
Compare the meaning of what the learner said with the expected sentence.
$verdictRules""" }
        val schema = GeminiClient.schema("heard", "verdict", "note")
        val time = { name: String, block: () -> String ->
            val t0 = System.currentTimeMillis()
            val r = runCatching(block).getOrElse { "error $it" }
            log("$name ${System.currentTimeMillis() - t0} ms: ${if (r.startsWith("error")) r.take(600) else r.take(170)}")
        }
        LocalLlm.warmUp(ctx)
        repeat(n) { round ->
            time("r$round transcribe [local]") { LocalLlm.text(ctx, PROMPT, GeminiClient.user(pl), "bench").getOrThrow() }
            if (gemini) time("r$round transcribe [gemini]") { GeminiClient.json(ctx, PROMPT, GeminiClient.user(pl), GeminiClient.schema("text"), plSec, "bench").getOrThrow().toString() }
            for ((label, expected) in listOf("right" to "Я живу в Москве.", "wrong" to "Сегодня хорошая погода.")) {
                time("r$round check $label 1-step [local]") { LocalLlm.json(ctx, oneStep(expected), GeminiClient.user(ru), schema, "bench").getOrThrow().toString() }
                time("r$round check $label 2-step [local]") {
                    val heard = LocalLlm.text(ctx, "Transcribe exactly what is said, in Cyrillic. Only the transcription.", GeminiClient.user(ru), "bench").getOrThrow()
                    LocalLlm.json(ctx, judge(expected, heard), GeminiClient.user("Judge it."), GeminiClient.schema("verdict", "note"), "bench").getOrThrow().put("heard", heard).toString()
                }
                if (gemini) time("r$round check $label [gemini]") { GeminiClient.json(ctx, oneStep(expected), GeminiClient.user(ru), schema, ruSec, "bench").getOrThrow().toString() }
            }
        }
    }

    /** TTS of [SAMPLE] as a WAV file's bytes (rendered, not played). */
    private fun sample(ctx: Context): ByteArray = render(ctx, SAMPLE, "pl-PL").let { f -> f.readBytes().also { f.delete() } }

    /** TTS of `text` into a WAV file (rendered, not played). */
    private fun render(ctx: Context, text: String, lang: String): File {
        val file = File(ctx.cacheDir, "bench.wav")
        val ready = CountDownLatch(1)
        val done = CountDownLatch(1)
        var tts: TextToSpeech? = null
        tts = TextToSpeech(ctx) { ready.countDown() }
        ready.await(10, TimeUnit.SECONDS)
        val t = tts
        t.language = Locale.forLanguageTag(lang)
        t.setOnUtteranceProgressListener(object : UtteranceProgressListener() {
            override fun onStart(id: String?) {}
            override fun onDone(id: String?) = done.countDown()
            @Deprecated("Deprecated in Java") override fun onError(id: String?) = done.countDown()
        })
        t.synthesizeToFile(text, Bundle(), file, "bench")
        done.await(30, TimeUnit.SECONDS)
        t.shutdown()
        return file
    }

    private val LEARNER = mapOf(
        "de-DE" to "Ich heiße Anna und wohne in Warschau. Am Wochenende gehe ich gern ins Kino.",
        "ru-RU" to "Меня зовут Анна, я живу в Варшаве. В выходные я люблю ходить в кино.",
        "it-IT" to "Mi chiamo Anna e abito a Varsavia. Nel fine settimana vado volentieri al cinema.",
    )

    private fun live(ctx: Context, key: String, models: List<String>, lang: String, n: Int, handheld: Boolean) {
        val file = render(ctx, LEARNER[lang] ?: LEARNER.getValue("de-DE"), lang)
        val pcm = Speaker.readWav(file)?.also { file.delete() } ?: return log("no TTS sample")
        log("live: learner turn ${pcm.size / 16} ms ($lang), models $models")
        val system = Tutor.benchPrompt(lang)
        val stats = models.associateWith { mutableListOf<LongArray>() } // setup, first audio, total
        repeat(n) { round ->
            for (model in models) liveRound(key, lang, system, pcm, model, "r$round $model", handheld)?.let { stats.getValue(model) += it }
        }
        for ((model, s) in stats) {
            fun med(i: Int) = s.map { it[i] }.sorted().let { it.getOrNull(it.size / 2) ?: -1 }
            fun max(i: Int) = s.maxOfOrNull { it[i] } ?: -1
            log("LIVE SUMMARY $model ok ${s.size}/$n: setup med ${med(0)} ms, first audio med ${med(1)} max ${max(1)} ms, turn med ${med(2)} ms")
        }
    }

    private fun body(wav: String, cfg: String): String {
        val gc = JSONObject()
        when {
            cfg == "budget0" -> gc.put("thinkingConfig", JSONObject().put("thinkingBudget", 0))
            cfg.startsWith("level:") -> gc.put("thinkingConfig", JSONObject().put("thinkingLevel", cfg.removePrefix("level:")))
        }
        return JSONObject()
            .put("systemInstruction", JSONObject().put("parts", JSONArray().put(JSONObject().put("text", PROMPT))))
            .put("contents", GeminiClient.user(
                JSONObject().put("inline_data", JSONObject().put("mime_type", "audio/wav").put("data", wav))))
            .put("generationConfig", gc)
            .toString()
    }

    /** One Live session: the opener, then one learner turn. (setup, first audio, turn) ms, or null. */
    private fun liveRound(key: String, lang: String, system: String, pcm: ShortArray, model: String, tag: String, handheld: Boolean): LongArray? {
        val turns = java.util.concurrent.LinkedBlockingQueue<LiveTutor.Turn>()
        val done = java.util.concurrent.LinkedBlockingQueue<Unit>()
        var speech: LinkService.Speech? = null
        val t0 = System.currentTimeMillis()
        val live = LiveTutor.open(key, lang, system, object : LiveTutor.Events {
            override fun speech(pcm: ShortArray, first: Boolean) {
                if (!handheld) return
                if (first) speech = LinkService.speech()
                speech?.append(pcm)
            }
            override fun speechCancelled() { speech?.cancel() }
            override fun speechDone() { speech?.finish(); done.put(Unit) }
            override fun turn(t: LiveTutor.Turn) { turns.put(t) }
            override fun closed(reason: String) {}
        }, listOf(model)) ?: return null.also { log("$tag: setup failed") }
        val setup = System.currentTimeMillis() - t0
        try {
            live.opener(Tutor.OPENER)
            val first = turns.poll(30, TimeUnit.SECONDS) ?: return null.also { log("$tag: no opener") }
            log("$tag opener: setup $setup ms, first audio ${first.firstAudioMs} ms, generated ${first.totalMs} ms | ${first.say.take(80)}")
            // Let the opener "play", as on the handheld, before answering.
            done.poll(20, TimeUnit.SECONDS)
            if (handheld) Thread.sleep(600) // the handheld's buffer
            live.begin()
            for (from in pcm.indices step 1600) {
                live.audioPcm(pcm.copyOfRange(from, minOf(pcm.size, from + 1600)))
                Thread.sleep(100)
            }
            live.end()
            val t = turns.poll(30, TimeUnit.SECONDS) ?: return null.also { log("$tag: no reply") }
            val t1 = System.currentTimeMillis()
            done.poll(20, TimeUnit.SECONDS)
            log("$tag turn: first audio ${t.firstAudioMs} ms, generated ${t.totalMs} ms, speech done ${t.totalMs + System.currentTimeMillis() - t1} ms | heard: ${t.heard.take(90)} | say: ${t.say.take(90)}")
            Thread.sleep(if (handheld) 1000 else 300)
            return longArrayOf(setup, t.firstAudioMs, t.totalMs)
        } finally {
            live.close()
        }
    }

    private fun run(ctx: Context, key: String, models: List<String>, configs: List<String>, n: Int) {
        val wavBytes = sample(ctx)
        log("sample ${wavBytes.size / 1024} KB")
        val wav = Base64.encodeToString(wavBytes, Base64.NO_WRAP)
        val combos = models.flatMap { m -> configs.map { m to it } }
        val times = combos.associateWith { mutableListOf<Long>() }
        repeat(n) { round ->
            for ((model, cfg) in combos) {
                val b = body(wav, cfg)
                val t0 = System.currentTimeMillis()
                // The production upload path, so the timings carry over.
                val (code, text) = runCatching { GeminiClient.post(model, key, b, 60_000, "bench") }.getOrElse { -1 to it.toString() }
                val ms = System.currentTimeMillis() - t0
                val o = runCatching { JSONObject(text) }.getOrNull()
                val out = o?.optJSONArray("candidates")?.optJSONObject(0)?.optJSONObject("content")?.optJSONArray("parts")
                    ?.let { p -> (0 until p.length()).joinToString("") { p.getJSONObject(it).optString("text") } }
                val usage = o?.optJSONObject("usageMetadata")
                val thoughts = usage?.optInt("thoughtsTokenCount") ?: 0
                if (code == 200) times.getValue(model to cfg) += ms
                log("r$round $model [$cfg] HTTP $code ${ms} ms thoughts=$thoughts | " +
                    (out ?: o?.optJSONObject("error")?.optString("message") ?: text).replace('\n', ' ').take(100))
                Thread.sleep(1500) // stay under per-minute limits
            }
        }
        for ((combo, t) in times) {
            val s = t.sorted()
            log("SUMMARY ${combo.first} [${combo.second}] ok ${s.size}/$n median ${s.getOrNull(s.size / 2) ?: -1} ms min ${s.firstOrNull() ?: -1} max ${s.lastOrNull() ?: -1}")
        }
    }
}

/**
 * adb trigger that works with the screen off:
 * `am broadcast -n com.jeremimiller.einkcompanion/.BenchReceiver --es bench list`.
 * Senders need the DUMP permission, which only the adb shell (and the system) holds.
 */
class BenchReceiver : android.content.BroadcastReceiver() {
    override fun onReceive(ctx: Context, intent: android.content.Intent) {
        intent.extras?.takeIf { it.containsKey("bench") }?.let { Bench.start(ctx, it) }
    }
}

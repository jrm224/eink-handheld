package io.github.jrm224.einkcompanion

import android.content.Context
import android.os.PowerManager
import android.util.Base64
import org.json.JSONArray
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.Executors
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

/**
 * Gemini API client for voice questions from the handheld. The recording
 * goes straight to the model (no separate speech-to-text); the reply is
 * JSON `{question, answer}` so the handheld can show what was understood.
 */
object GeminiClient {
    /**
     * Tried in order (hedged, see [call]). Benchmarked 2026-10-21 on an 8 s
     * Polish transcription (Bench.kt): the Lite models answer in ~1.5 s
     * (max 3.3 s) and don't think, so thinking settings change nothing.
     * The full Flash models took 4-30 s even with thinking off; 3.8 Flash
     * was the steadiest of them (4-5 s), so it is the last resort.
     */
    private val MODELS = listOf("gemini-flash-lite-latest", "gemini-3.5-flash-lite", "gemini-3.8-flash")
    private const val MAX_TURNS = 6
    private val io = Executors.newSingleThreadExecutor()

    private const val SYSTEM = """Jesteś asystentem głosowym na małym czytniku e-ink (ekran 200x200 px, ok. 25 znaków w linii).
Użytkownik zadaje pytanie głosem (nagranie audio). Odpowiadaj zwięźle: maksymalnie 60 słów, zwykły tekst,
bez markdown, list, tabel ani emoji. Odpowiadaj w języku pytania (zwykle po polsku).
W polu "question" zapisz dosłownie, co usłyszałeś (transkrypcja pytania), w polu "answer" odpowiedź,
a w polu "lang" kod języka odpowiedzi BCP-47, np. pl-PL albo en-US."""

    /** Previous turns of the current conversation: (question, answer). */
    private val history = ArrayDeque<Pair<String, String>>()

    data class Answer(val question: String, val answer: String, val lang: String)

    fun ask(ctx: Context, pcm: ShortArray, newChat: Boolean, done: (Result<Answer>) -> Unit) = io.execute {
        if (newChat) synchronized(history) { history.clear() }
        val r = call(ctx, request(pcm), pcm.size / 16000.0, "ask").mapCatching { parse(it) }
        r.onSuccess { parsed ->
            synchronized(history) {
                history.addLast(parsed.question to parsed.answer)
                while (history.size > MAX_TURNS) history.removeFirst()
            }
        }
        done(r)
    }

    private const val TRANSCRIBE = """Przepisz dosłownie nagraną wypowiedź (zwykle po polsku) w języku, w którym ją wypowiedziano.
Dodaj interpunkcję i wielkie litery. Nie dodawaj komentarzy, cudzysłowów ani markdown.
Jeśli nie słychać mowy, zwróć pusty tekst."""

    /**
     * Speech to text through Gemini: much faster than Android's recognizer
     * fed from a file (which replays the audio in real time and can stall
     * waiting for end-of-speech) and more robust to noise.
     */
    fun transcribe(ctx: Context, pcm: ShortArray, done: (Result<String>) -> Unit) = io.execute {
        done(call(ctx, audioRequest(TRANSCRIBE, pcm, null), pcm.size / 16000.0, "transcribe").mapCatching { resp ->
            val t = responseText(resp).replace(Regex("[*#`]+"), "").replace('\t', ' ').replace('\n', ' ').trim()
            if (t.isEmpty()) throw Exception(NO_SPEECH)
            t
        })
    }

    const val NO_SPEECH = "Nie rozpoznano mowy."

    data class NoteDraft(val title: String, val tags: List<String>, val body: String)

    private const val NOTE = """Nagranie to notatka głosowa albo wpis do dziennika (zwykle po polsku). Zwróć JSON:
- "text": wierna transkrypcja z interpunkcją, w języku wypowiedzi, podzielona na akapity znakiem nowej linii.
  Usuń wahania (yyy, eee) i powtórzenia, ale niczego nie streszczaj ani nie dodawaj.
- "items": jeśli wypowiedź zawiera listę (np. zakupy, rzeczy do zrobienia), każda pozycja osobno, krótko;
  te pozycje nie powtarzają się w "text". Inaczej pusta lista.
- "title": krótki tytuł, 2-5 słów, w języku wypowiedzi.
- "tags": 1-3 tagi tematyczne, każdy to 1-2 słowa, małymi literami, po polsku. Jeśli pasują, użyj istniejących tagów.
Jeśli w nagraniu nie ma mowy, zwróć pusty "text" i puste "items". Bez markdown."""

    /**
     * Transcribes a note recording into title / tags / body (`[ ] ` lines for
     * checklist items). `appendTo`: title of the note this extends, if any.
     * Blocking; call from a background thread.
     */
    fun note(ctx: Context, pcm: ShortArray, knownTags: List<String>, appendTo: String?): Result<NoteDraft> {
        var prompt = NOTE
        if (knownTags.isNotEmpty()) prompt += "\nIstniejące tagi: " + knownTags.joinToString(", ")
        if (appendTo != null) prompt += "\nTo dopisek do istniejącej notatki „$appendTo”: transkrybuj tylko nowe nagranie."
        val schema = schema("title", "tags[]", "text", "items[]")
        return call(ctx, audioRequest(prompt, pcm, schema), pcm.size / 16000.0, "note").mapCatching { resp ->
            val o = JSONObject(responseText(resp).ifBlank { "{}" })
            val clean = { s: String -> s.replace(Regex("[*#`]+"), "").replace('\t', ' ').trim() }
            val text = o.optString("text").split('\n').map(clean).filter { it.isNotEmpty() }
            val items = o.optJSONArray("items")?.let { a -> (0 until a.length()).map { clean(a.getString(it).replace('\n', ' ')) } }?.filter { it.isNotEmpty() } ?: emptyList()
            if (text.isEmpty() && items.isEmpty()) throw Exception(NO_SPEECH)
            val tags = o.optJSONArray("tags")?.let { a -> (0 until a.length()).map { a.getString(it).trim().trimStart('#').lowercase() } }
                ?.filter { it.isNotEmpty() }?.distinct()?.take(3) ?: emptyList()
            NoteDraft(clean(o.optString("title")).ifBlank { "Notatka" }, tags, (text + items.map { "[ ] $it" }).joinToString("\n"))
        }
    }

    /**
     * Multi-turn request with JSON output (blocking): `contents` is a Gemini
     * contents array (user/model turns; audio via [audio]).
     */
    fun json(ctx: Context, system: String, contents: JSONArray, schema: JSONObject, audioSec: Double, what: String): Result<JSONObject> {
        return call(ctx, body(system, contents, schema), audioSec, what).mapCatching { JSONObject(responseText(it).ifBlank { "{}" }) }
    }

    /** An audio part for [json] contents. */
    fun audio(pcm: ShortArray): JSONObject = audioPart(pcm)

    /** One conversation turn; `parts` are texts or part objects such as [audio]. */
    fun turn(role: String, vararg parts: Any): JSONObject = JSONObject().put("role", role).put("parts", JSONArray().apply {
        parts.forEach { put(it as? JSONObject ?: JSONObject().put("text", it.toString())) }
    })

    /** Contents of a single user turn. */
    fun user(vararg parts: Any): JSONArray = JSONArray().put(turn("user", *parts))

    /** An object schema of required string fields (`name[]`: a list of strings). */
    fun schema(vararg fields: String): JSONObject {
        val str = { JSONObject().put("type", "STRING") }
        val props = JSONObject()
        fields.forEach { f -> props.put(f.removeSuffix("[]"), if (f.endsWith("[]")) JSONObject().put("type", "ARRAY").put("items", str()) else str()) }
        return JSONObject().put("type", "OBJECT").put("properties", props).put("required", JSONArray(fields.map { it.removeSuffix("[]") }))
    }

    /** Thrown for errors where trying another model won't help (bad key etc.). */
    private class Fatal(msg: String) : Exception(msg)

    private val pool = Executors.newCachedThreadPool()

    /**
     * In offline mode ([Store.offline]) the phone's model answers first and
     * Gemini is only the fallback. Gemini itself gets a
     * hedged request: starts the first model, and if it hasn't answered after
     * a few seconds (longer for longer audio) starts the next one in parallel
     * without cancelling the first. The first good answer wins. Failed
     * attempts (429/5xx/network) immediately start the next model. Gives up
     * after an overall deadline so the handheld is never left waiting.
     */
    private fun call(ctx: Context, body: String, audioSec: Double, what: String): Result<String> {
        val wl = ctx.getSystemService(PowerManager::class.java)
            ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "eink:gemini")
            ?.apply { setReferenceCounted(false); acquire(90_000L) }
        return try {
            if (Store.offline(ctx) && LocalLlm.available(ctx)) {
                local(ctx, body, what).onSuccess { return Result.success(it) }
                    .onFailure { LinkService.log("local llm $what failed, using Gemini: ${it.message?.take(120)}") }
            }
            cloud(ctx, body, audioSec, what)
        } finally {
            runCatching { if (wl?.isHeld == true) wl.release() }
        }
    }

    /** [call] on the phone's model: the same request, answered in Gemini's response format. */
    private fun local(ctx: Context, body: String, what: String): Result<String> {
        val req = JSONObject(body)
        val system = req.getJSONObject("systemInstruction").getJSONArray("parts").getJSONObject(0).getString("text")
        val contents = req.getJSONArray("contents")
        val schema = req.optJSONObject("generationConfig")?.optJSONObject("responseSchema")
        val text = if (schema != null) LocalLlm.json(ctx, system, contents, schema, what).map { it.toString() }
        else LocalLlm.text(ctx, system, contents, what)
        return text.map { t ->
            JSONObject().put("candidates", JSONArray().put(JSONObject().put("content",
                JSONObject().put("parts", JSONArray().put(JSONObject().put("text", t)))))).toString()
        }
    }

    private fun cloud(ctx: Context, body: String, audioSec: Double, what: String): Result<String> {
        val key = Store.geminiKey(ctx)
        if (key.isNullOrBlank()) return Result.failure(Exception("Brak klucza Gemini w aplikacji na telefonie."))
        val t0 = System.currentTimeMillis()
        val hedgeMs = (2_500 + audioSec * 100).toLong()
        val deadline = t0 + (20_000 + audioSec * 500).toLong()
        val results = LinkedBlockingQueue<Pair<String, Result<String>>>()
        var started = 0
        var finished = 0
        var lastError = "Gemini nie odpowiada."
        fun launch() {
            val model = MODELS[started++]
            pool.execute {
                results.put(model to runCatching {
                    val timeout = { (deadline - System.currentTimeMillis()).coerceAtLeast(1_000) }
                    val (code, text) = post(model, key, body, timeout(), what)
                    if (code == 200) return@runCatching text
                    val msg = runCatching { JSONObject(text).getJSONObject("error").getString("message") }.getOrDefault(text.take(120))
                    LinkService.log("gemini $what ($model) HTTP $code: ${msg.take(80)}")
                    if (code in 400..403) throw Fatal("Gemini odrzucił zapytanie ($code). Sprawdź klucz API.")
                    throw Exception("Gemini jest przeciążony, spróbuj za chwilę.")
                })
            }
        }
        launch()
        var nextHedge = t0 + hedgeMs
        while (true) {
            val now = System.currentTimeMillis()
            if (now >= deadline) break
            if (started < MODELS.size && now >= nextHedge) {
                LinkService.log("gemini $what: no answer after ${now - t0} ms, also trying ${MODELS[started]}")
                launch()
                nextHedge = now + hedgeMs
            }
            val wait = minOf(deadline, if (started < MODELS.size) nextHedge else deadline) - now
            val (model, r) = results.poll(wait.coerceAtLeast(1), TimeUnit.MILLISECONDS) ?: continue
            finished++
            r.onSuccess {
                LinkService.log("gemini $what ($model): ok in ${System.currentTimeMillis() - t0} ms")
                return Result.success(it)
            }
            val e = r.exceptionOrNull()!!
            if (e is Fatal) return Result.failure(e)
            if (e !is java.io.IOException || e.message?.isNotBlank() == true) LinkService.log("gemini $what ($model): $e")
            lastError = if (e is java.io.IOException) "Brak połączenia z Gemini (sieć telefonu?)." else e.message ?: lastError
            if (started < MODELS.size) {
                launch()
                nextHedge = System.currentTimeMillis() + hedgeMs
            } else if (finished == started) break
        }
        if (System.currentTimeMillis() >= deadline) {
            LinkService.log("gemini $what: gave up after ${System.currentTimeMillis() - t0} ms")
            lastError = "Gemini odpowiada zbyt długo, spróbuj ponownie."
        }
        return Result.failure(Exception(lastError))
    }

    /** One recording + instructions; JSON output if `schema` is given. */
    private fun audioRequest(system: String, pcm: ShortArray, schema: JSONObject?) = body(system, user(audioPart(pcm)), schema)

    /** A request body: system prompt, turns and (if `schema`) JSON output. */
    private fun body(system: String, contents: JSONArray, schema: JSONObject?): String {
        val req = JSONObject()
            .put("systemInstruction", JSONObject().put("parts", JSONArray().put(JSONObject().put("text", system))))
            .put("contents", contents)
        if (schema != null) req.put("generationConfig", JSONObject().put("responseMimeType", "application/json").put("responseSchema", schema))
        return req.toString()
    }

    /**
     * The recording as WAV. (AAC was tried: 8x smaller, but encoding took
     * 0.5-1 s on the phone, more than the upload it saved on LTE.)
     */
    private fun audioPart(pcm: ShortArray) =
        JSONObject().put("inline_data", JSONObject().put("mime_type", "audio/wav").put("data", Base64.encodeToString(wav(pcm), Base64.NO_WRAP)))

    /** The model's text ("" when it returned nothing, e.g. for silence). */
    private fun responseText(response: String): String =
        JSONObject(response).optJSONArray("candidates")?.optJSONObject(0)?.optJSONObject("content")
            ?.optJSONArray("parts")?.optJSONObject(0)?.optString("text").orEmpty()

    private fun request(pcm: ShortArray): String {
        val contents = JSONArray()
        synchronized(history) {
            for ((q, a) in history) {
                contents.put(turn("user", q))
                contents.put(turn("model", a))
            }
        }
        contents.put(turn("user", audioPart(pcm)))
        return body(SYSTEM, contents, schema("question", "answer", "lang"))
    }

    internal fun post(model: String, key: String, body: String, timeoutMs: Long, what: String): Pair<Int, String> {
        val t0 = System.currentTimeMillis()
        val c = URL("https://generativelanguage.googleapis.com/v1beta/models/$model:generateContent").openConnection() as HttpURLConnection
        c.requestMethod = "POST"
        c.connectTimeout = 10_000
        c.readTimeout = timeoutMs.toInt()
        c.doOutput = true
        c.setRequestProperty("Content-Type", "application/json")
        c.setRequestProperty("x-goog-api-key", key)
        val bytes = body.toByteArray()
        c.setFixedLengthStreamingMode(bytes.size) // stream it now (else buffered until the response is read)
        c.outputStream.use { it.write(bytes) }
        val code = c.responseCode
        val text = (if (code == 200) c.inputStream else c.errorStream)?.bufferedReader()?.readText().orEmpty()
        c.disconnect()
        LinkService.log("gemini $what ($model): ${bytes.size / 1024} KB request, HTTP $code after ${System.currentTimeMillis() - t0} ms")
        return code to text
    }

    private fun parse(response: String): Answer {
        val o = JSONObject(responseText(response))
        val clean = { s: String -> s.replace(Regex("[*#`_]+"), "").replace('\t', ' ').trim() }
        return Answer(clean(o.optString("question")), clean(o.optString("answer")), o.optString("lang").ifBlank { "pl-PL" })
    }

    /** 16 kHz mono 16-bit WAV. */
    private fun wav(pcm: ShortArray): ByteArray = wavHeader(pcm.size * 2L, 16000, 1) + pcm.toLeBytes()
}

package com.jeremimiller.einkcompanion

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.Executors

/**
 * Rozmowa: spoken practice with a progress-aware tutor (lines in
 * `handheld_ui::rozmowa`). The handheld starts a session with a snapshot of
 * what the learner knows (`RS`), sends each answer as a recording (voice
 * purpose `tutor`) and ends with `RE`. Every tutor reply is read aloud on
 * the handheld speaker. After a session the app keeps a short memory of
 * recurring errors per language (fed into the next session) and saves the
 * session's new words and corrections as a note in Notatki.
 *
 * Live mode (`RS` field 7 = 1): the session runs on Gemini Live
 * ([LiveTutor]) instead: the recording streams to the model while the
 * learner speaks and the reply streams back as speech. `RT` then carries
 * the transcripts and a turn id; the correction and translation follow in
 * `RC\t<id>\t<pl>\t<correction>` from a quick text model. If Live can't
 * connect (or drops), the session goes on in the normal mode after an
 * `RN\t<notice>` line.
 */
object Tutor {
    private class Session(val lang: String, val mode: String, val system: String, val conv: Long) {
        var contents = JSONArray()
        @Volatile var live: LiveTutor? = null
        /** The current recording streams to [live]. */
        @Volatile var liveRecording = false
        /** The last recording, replayed in the normal mode if Live drops before replying. */
        @Volatile var pendingPcm: ShortArray? = null
        @Volatile var speech: LinkService.Speech? = null
        var turnId = 0
    }

    private val io = Executors.newSingleThreadExecutor()
    /** Corrections and translations of Live turns, in parallel with the session. */
    private val side = Executors.newCachedThreadPool()
    private var session: Session? = null
    private const val NL = '\u001F'

    private val MODES = mapOf(
        "lesson" to "Rozmowa wokół ostatniej lekcji gramatyki: zadawaj pytania, na które odpowiedź wymaga tej konstrukcji. To NIE jest scenka: rozmawiacie jako nauczyciel i uczeń, o prawdziwym życiu ucznia.",
        "free" to "Swobodna rozmowa nauczyciela z uczniem o jego prawdziwym życiu (dzień, praca, plany, hobby, weekend). Zmieniaj temat co kilka wymian. Czasem (nie w każdej rozmowie, najwyżej raz na rozmowę) zaproponuj krótką scenkę do odegrania, np. w kawiarni, na dworcu, u lekarza albo w sklepie; odgrywaj ją tylko, jeśli uczeń się zgodzi, i wróć potem do zwykłej rozmowy.",
    )

    /** Sent instead of [OPENER] when a saved conversation is picked up again. */
    const val RESUME = "(Wracamy do tej rozmowy po przerwie. Przywitaj się krótko i nawiąż do tego, o czym rozmawialiśmy.)"

    // --- Saved conversations (files/tutor_convs/<id>.json) --------------------------

    private fun convFile(ctx: Context, id: Long) = java.io.File(ctx.filesDir, "tutor_convs").apply { mkdirs() }.resolve("$id.json")

    private fun loadConv(ctx: Context, id: Long): JSONObject? =
        Storage.parseOrQuarantine(convFile(ctx, id)) { JSONObject(it) }

    /** Saves the session's history (after every turn, so nothing is lost if the session breaks off). */
    private fun persist(ctx: Context, s: Session, summary: String? = null, title: String? = null) {
        if (s.conv == 0L) return
        val o = loadConv(ctx, s.conv) ?: JSONObject()
        o.put("lang", s.lang).put("mode", s.mode).put("contents", s.contents)
        summary?.let { o.put("summary", it) }
        title?.let { o.put("title", it) }
        runCatching { Storage.write(convFile(ctx, s.conv), o.toString()) }.onFailure { LinkService.log("tutor: saving conversation failed: $it") }
    }

    /** The handheld restarted mid-session: close it (the transcript stays saved for Kontynuuj). */
    fun abandon(ctx: Context) = io.execute {
        val s = session ?: return@execute
        session = null
        s.live?.let { s.live = null; it.close() }
        s.speech?.cancel()
        s.speech = null
        persist(ctx, s)
        LinkService.log("tutor: session ${s.conv} abandoned (handheld restarted)")
    }

    /** `RD\t<id>`: the conversation was deleted on the handheld. */
    fun delete(ctx: Context, line: String) {
        val id = line.split('\t').getOrNull(1)?.toLongOrNull() ?: return
        convFile(ctx, id).delete()
        LinkService.log("tutor: conversation $id deleted")
    }

    /** The history as plain text turns for Live (model turns are JSON `{say, …}` in [Session.contents]). */
    private fun spokenHistory(contents: JSONArray) = JSONArray().apply {
        for (i in 0 until contents.length()) {
            val turn = contents.getJSONObject(i)
            val text = turn.getJSONArray("parts").optJSONObject(0)?.optString("text").orEmpty()
            val spoken = if (turn.getString("role") == "model") runCatching { JSONObject(text).optString("say") }.getOrDefault(text) else text
            put(GeminiClient.turn(turn.getString("role"), spoken))
        }
    }

    private val TURN_SCHEMA = GeminiClient.schema("heard", "correction", "say", "pl")

    private fun memory(ctx: Context, lang: String) =
        ctx.getSharedPreferences("tutor", Context.MODE_PRIVATE).getString("mem_$lang", "").orEmpty()


    fun start(ctx: Context, line: String, reply: (String) -> Unit) = io.execute {
        val p = line.split('\t')
        val lang = p.getOrElse(1) { "ru-RU" }
        val mode = p.getOrElse(2) { "free" }
        val known = p.getOrElse(3) { "" }
        val learning = p.getOrElse(4) { "" }
        val grammar = p.getOrElse(5) { "" }
        val conv = p.getOrNull(7)?.toLongOrNull() ?: 0L
        val target = Lang[lang].genitive
        val notes = "Tryb: ${MODES[mode] ?: MODES.getValue("free")}\nPostępy w gramatyce: $grammar\nUwagi z poprzednich rozmów: ${memory(ctx, lang).ifBlank { "brak" }}"
        val saved = loadConv(ctx, conv)
        val s = Session(lang, saved?.optString("mode")?.ifEmpty { null } ?: mode, system(target, lang, known, learning, notes), conv)
        saved?.optJSONArray("contents")?.let { s.contents = it }
        val first = if (s.contents.length() > 0) RESUME else OPENER
        session?.live?.let { session?.live = null; it.close() } // a session the handheld never ended
        session = s
        LinkService.log("tutor: ${if (saved != null) "resume" else "start"} $lang/${s.mode} conv $conv (${known.count { it == ',' } + 1} known words)")
        if (p.getOrNull(6) == "1") {
            if (startLive(ctx, s, liveSystem(target, lang, known, learning, notes), first, reply)) return@execute
            reply("RN\tLive niedostępny – zwykła rozmowa.")
        }
        s.contents.put(GeminiClient.turn("user", first))
        respond(ctx, s, 0.0, reply)
    }

    const val OPENER = "(Zacznij rozmowę.)"

    /** The Live system prompt for a learner with no recorded progress (benchmarks). */
    fun benchPrompt(lang: String) = liveSystem(Lang[lang].genitive, lang, "", "", "Tryb: ${MODES.getValue("free")}")

    // Shared by the normal and the Live prompt.
    private fun intro(target: String) = "Jesteś cierpliwym, ciepłym nauczycielem języka $target. Uczeń to Polak (poziom A1–B1), rozmawiacie głosowo przez małe urządzenie."
    private fun words(known: String, learning: String) = "- Używaj głównie słów, które uczeń zna: $known. Co jakiś czas wpleć słowo, którego się uczy: $learning."

    private fun system(target: String, lang: String, known: String, learning: String, notes: String) = """${intro(target)}
Zasady:
- "say": twoja wypowiedź ${Lang[lang].adverb}, najwyżej 2 krótkie zdania (do 20 słów), proste, mówione. Zawsze zakończ pytaniem albo zachętą do odpowiedzi.
${words(known, learning)}
- "heard": dosłowna transkrypcja tego, co powiedział uczeń (w oryginalnym języku). W pierwszej wypowiedzi pusty.
- "correction": jeśli uczeń zrobił błąd – poprawna wersja i bardzo krótko po polsku dlaczego (do 80 znaków). Jeśli było dobrze – pusty. Nie poprawiaj drobiazgów wymowy.
- "pl": tłumaczenie "say" na polski.
- Jeśli uczeń mówi po polsku, nie rozumie albo milczy: podpowiedz po polsku, jak to powiedzieć, i zadaj prostsze pytanie.
- Bez markdown i emoji.
$notes"""

    /** [system] for a spoken Live session: no JSON, the transcripts go to the screen. */
    private fun liveSystem(target: String, lang: String, known: String, learning: String, notes: String) = """${intro(target)}
Zasady:
- Mów wyłącznie ${Lang[lang].adverb}: najwyżej 2 krótkie zdania (do 20 słów), prosto, wyraźnie i trochę wolniej niż zwykle. Zawsze zakończ pytaniem albo zachętą do odpowiedzi.
${words(known, learning)}
- Jeśli uczeń zrobił błąd, w swojej odpowiedzi naturalnie użyj poprawnej formy (bez wykładu); poprawki i tłumaczenie uczeń zobaczy na ekranie.
- Jeśli uczeń mówi po polsku, nie rozumie albo milczy: powiedz to samo prościej, wolniej, innymi słowami, i zadaj prostsze pytanie.
- Gdy wiadomość brzmi "$OPENER", przywitaj się krótko i zacznij rozmowę. Gdy brzmi "$RESUME", nawiąż do wcześniejszej części rozmowy.
$notes"""

    /** Opens a Live session for `s`; false if no Live model could be set up. */
    private fun startLive(ctx: Context, s: Session, system: String, first: String, reply: (String) -> Unit): Boolean {
        val key = Store.geminiKey(ctx)
        if (key.isNullOrBlank()) return false
        val live = LiveTutor.open(key, s.lang, system, object : LiveTutor.Events {
            override fun speech(pcm: ShortArray, first: Boolean) {
                if (first) s.speech = LinkService.speech()
                s.speech?.append(pcm)
            }

            override fun speechCancelled() {
                s.speech?.cancel()
                s.speech = null
            }

            override fun speechDone() {
                s.speech?.finish()
                s.speech = null
            }

            override fun turn(t: LiveTutor.Turn) {
                io.execute { liveTurn(ctx, s, t, reply) }
            }

            override fun closed(reason: String) {
                if (s.live == null) return // ended by us
                s.live = null
                io.execute {
                    if (session !== s) return@execute
                    reply("RN\tLive przerwany – zwykła rozmowa.")
                    // A recording Live didn't answer: answer it the normal way.
                    s.pendingPcm?.let { pcm ->
                        s.pendingPcm = null
                        s.contents.put(GeminiClient.turn("user", GeminiClient.audio(pcm)))
                        respond(ctx, s, pcm.size / 16000.0, reply)
                    }
                }
            }
        }) ?: return false
        s.live = live
        val history = spokenHistory(s.contents)
        s.contents.put(GeminiClient.turn("user", first))
        live.opener(first, history)
        return true
    }

    private val TURN_EXTRAS_SCHEMA = GeminiClient.schema("correction", "pl")

    /** A finished Live reply: transcripts to the screen now, correction and translation when ready. */
    private fun liveTurn(ctx: Context, s: Session, t: LiveTutor.Turn, reply: (String) -> Unit) {
        LinkService.log("live turn: first audio ${t.firstAudioMs} ms, generated ${t.totalMs} ms${if (t.interrupted) " (interrupted)" else ""}")
        if (session !== s) return
        s.pendingPcm = null
        val say = field(t.say)
        val heard = field(t.heard)
        // History as text, like the normal mode (for the summary, or if Live drops).
        if (s.contents.length() % 2 == 0) {
            s.contents.put(GeminiClient.turn("user", heard.ifEmpty { "(niezrozumiałe)" }))
        }
        val model = JSONObject().put("say", say + if (t.interrupted) " […]" else "")
        s.contents.put(GeminiClient.turn("model", model.toString()))
        persist(ctx, s)
        if (t.interrupted) return
        val id = ++s.turnId
        reply("RT\t${say.ifEmpty { "…" }}\t\t$heard\t\t$id")
        if (say.isEmpty()) return
        side.execute {
            val target = Lang[s.lang].genitive
            val system = """Jesteś nauczycielem języka $target dla Polaków (poziom A1–B1). Dostajesz jedną wymianę z rozmowy głosowej (transkrypcje). Zwróć JSON:
- "correction": jeśli uczeń zrobił błąd językowy – poprawna wersja i bardzo krótko po polsku dlaczego (do 80 znaków). Jeśli było dobrze albo uczeń nic nie powiedział – pusty. Nie poprawiaj interpunkcji ani wymowy.
- "pl": tłumaczenie wypowiedzi nauczyciela na polski.
Bez markdown i emoji."""
            val user = "Uczeń: ${heard.ifEmpty { "(nic, to początek rozmowy)" }}\nNauczyciel: $say"
            val contents = GeminiClient.user(user)
            GeminiClient.json(ctx, system, contents, TURN_EXTRAS_SCHEMA, 0.0, "tutor extras")
                .onSuccess { o -> if (session === s) reply("RC\t$id\t${field(o.optString("pl"))}\t${field(o.optString("correction"))}") }
        }
    }

    /** A `tutor` recording starts (handheld `V begin`). */
    fun begin() {
        val s = session ?: return
        val live = s.live?.takeIf { it.isOpen }
        s.liveRecording = live != null
        live?.begin()
    }

    /** One block of the `tutor` recording, as it arrives. */
    fun audio(value: ByteArray) {
        val s = session ?: return
        if (s.liveRecording) s.live?.audio(value)
    }

    fun cancel() {
        val s = session ?: return
        if (s.liveRecording) s.live?.end(cancel = true)
        s.liveRecording = false
    }

    /** The speech was stopped on the handheld: drop the rest of a Live reply. */
    fun stopped() {
        val s = session ?: return
        s.live?.mute()
        s.speech = null
    }

    fun turn(ctx: Context, pcm: ShortArray, reply: (String) -> Unit) {
        val s = session
        if (s != null && s.liveRecording) {
            s.liveRecording = false
            val live = s.live
            if (live != null && live.isOpen) {
                s.pendingPcm = pcm
                live.end()
                return
            }
        }
        turnV1(ctx, pcm, reply)
    }

    private fun turnV1(ctx: Context, pcm: ShortArray, reply: (String) -> Unit) = io.execute {
        val s = session ?: return@execute reply("RQ\tRozmowa nie jest rozpoczęta.")
        s.contents.put(GeminiClient.turn("user", GeminiClient.audio(pcm)))
        respond(ctx, s, pcm.size / 16000.0, reply)
    }

    private fun respond(ctx: Context, s: Session, audioSec: Double, reply: (String) -> Unit) {
        GeminiClient.json(ctx, s.system, s.contents, TURN_SCHEMA, audioSec, "tutor")
            .onSuccess { o ->
                val say = field(o.optString("say"))
                val heard = field(o.optString("heard"))
                // Keep the history as text: the transcript replaces the audio.
                val last = s.contents.getJSONObject(s.contents.length() - 1).getJSONArray("parts").optJSONObject(0)?.optString("text").orEmpty()
                val userText = if (audioSec > 0) heard.ifEmpty { "(niezrozumiałe)" } else last
                s.contents.remove(s.contents.length() - 1)
                s.contents.put(GeminiClient.turn("user", userText))
                s.contents.put(GeminiClient.turn("model", o.toString()))
                persist(ctx, s)
                reply("RT\t$say\t${field(o.optString("pl"))}\t$heard\t${field(o.optString("correction"))}")
                Speaker.say(ctx, s.lang, say)
            }
            .onFailure {
                s.contents.remove(s.contents.length() - 1)
                reply("RQ\t${field(it.message)}")
            }
    }

    private val SUMMARY_SCHEMA = GeminiClient.schema("good", "corrections[]", "words[]", "memory", "title")

    fun end(ctx: Context, reply: (String) -> Unit) = io.execute {
        val s = session ?: return@execute reply("RX\tBrak rozmowy do podsumowania.")
        session = null
        s.live?.let { s.live = null; it.close() }
        s.speech = null
        // RX: summary, title, conversation id (an empty title = nothing worth keeping).
        val rx = { summary: String, title: String -> reply("RX\t$summary\t${field(title).take(40)}\t${s.conv}") }
        if (s.contents.length() < 3) {
            if (s.conv != 0L && loadConv(ctx, s.conv)?.has("summary") != true) convFile(ctx, s.conv).delete()
            return@execute rx("Za krótka rozmowa na podsumowanie.", "")
        }
        val contents = JSONArray(s.contents.toString()).put(GeminiClient.turn("user", JSONObject().put("text",
            """Koniec rozmowy. Podsumuj ją po polsku jako JSON: "good" – co uczniowi szło dobrze (1 zdanie, do 60 znaków); "corrections" – do 3 najważniejszych poprawek w formie "błąd → poprawnie" (każda do 40 znaków); "words" – do 6 nowych lub trudnych słów w formie "słowo – znaczenie" (każde do 30 znaków); "memory" – 2–3 zdania o powtarzających się błędach i poziomie ucznia, do wykorzystania w następnej rozmowie (połącz z dotychczasowymi uwagami: ${memory(ctx, s.lang).ifBlank { "brak" }}); "title" – temat rozmowy po polsku, 2–4 słowa (np. "Weekend w górach").""")))
        GeminiClient.json(ctx, s.system, contents, SUMMARY_SCHEMA, 0.0, "tutor summary")
            .onSuccess { o ->
                ctx.getSharedPreferences("tutor", Context.MODE_PRIVATE).edit().putString("mem_${s.lang}", field(o.optString("memory")).take(500)).apply()
                val list = { k: String -> o.optJSONArray(k)?.let { a -> (0 until a.length()).map { field(a.getString(it)) } }.orEmpty().filter { it.isNotEmpty() } }
                val corrections = list("corrections")
                val words = list("words")
                val lines = mutableListOf("Dobrze: ${field(o.optString("good"))}")
                if (corrections.isNotEmpty()) lines += listOf("", "Poprawki:") + corrections.map { "- $it" }
                if (words.isNotEmpty()) lines += listOf("", "Słowa (w Notatkach):") + words.map { "- $it" }
                val summary = lines.joinToString(NL.toString())
                val title = field(o.optString("title")).ifEmpty { "Rozmowa" }
                persist(ctx, s, summary, title)
                rx(summary, title)
                if (words.isNotEmpty() || corrections.isNotEmpty()) saveNote(ctx, s, words, corrections)
            }
            .onFailure {
                persist(ctx, s)
                rx("Nie udało się podsumować: ${field(it.message)}", loadConv(ctx, s.conv)?.optString("title")?.ifEmpty { null } ?: "Rozmowa")
            }
    }

    /**
     * Wyjaśnij: a longer explanation of a wrong grammar answer
     * (`GX\t<id>\t<lang>\t<topic>\t<sentence>\t<correct>\t<given>\t<reason>` → `GY\t<id>\t<text>`).
     */
    fun explain(ctx: Context, line: String, reply: (String) -> Unit) = io.execute {
        val p = line.split('\t')
        val get = { i: Int -> p.getOrElse(i + 1) { "" } } // after the id
        val gy = "GY\t${p.getOrElse(1) { "0" }}\t"
        val target = Lang[get(1)].genitive
        val system = """Jesteś nauczycielem języka $target dla Polaków (poziom A1–B1). Wyjaśniasz błąd w ćwiczeniu na małym ekranie e-ink.
Pisz po polsku, prosto, bez markdown i emoji, najwyżej 90 słów, krótkie akapity oddzielone pustą linią:
1) dlaczego poprawna odpowiedź jest poprawna, a wybrana nie (odwołaj się do polskiego, jeśli to pomaga),
2) reguła w jednym zdaniu,
3) dwa krótkie przykłady w języku $target z polskim tłumaczeniem."""
        val user = "Temat: ${get(2)}\nZdanie: ${get(3)}\nPoprawna odpowiedź: ${get(4)}\nOdpowiedź ucznia: ${get(5)}\nKrótka reguła z lekcji: ${get(6)}"
        GeminiClient.json(ctx, system, GeminiClient.user(user), GeminiClient.schema("text"), 0.0, "explain")
            .onSuccess { o ->
                val text = o.optString("text").replace(Regex("[*#`\t]+"), "").trim().replace("\r", "").replace('\n', NL).take(900)
                reply(gy + text.ifEmpty { "Brak wyjaśnienia." })
            }
            .onFailure { reply("${gy}Nie udało się: ${field(it.message)}") }
    }

    /**
     * Wyjaśnij (Poker): explains a preflop or postflop decision
     * (`PX\t<id>\t<spot>\t<hand>\t<correct>\t<given>[\t<why>]` → `GY\t<id>\t<text>`).
     */
    fun explainPoker(ctx: Context, line: String, reply: (String) -> Unit) = io.execute {
        val p = line.split('\t')
        val gy = "GY\t${p.getOrElse(1) { "0" }}\t"
        val spot = p.getOrElse(2) { "" }
        val hand = p.getOrElse(3) { "" }
        val correct = p.getOrElse(4) { "" }
        val given = p.getOrElse(5) { "" }
        val solverInfo = p.getOrElse(6) { "" }
        val system = """You are a concise poker coach explaining a GTO cash-game (9-max or Heads-Up, 100bb or 50bb) preflop or postflop decision on a tiny e-ink screen.
Reply in Polish, keeping standard English poker terms (Fold, Call, Check, Raise, 3-Bet, 4-Bet, c-bet, blocker, equity, range advantage, IP/OOP, UTG..BB). Plain text, no markdown or emoji, max 70 words, 2 short paragraphs:
1) Why $correct is preferred with $hand in $spot instead of $given (range/nut advantage, blockers, equity, position).
2) One-sentence rule of thumb for similar spots.
IMPORTANT: Trust the exact hand/draw classification and solver frequencies in "Solver facts" if provided — NEVER invent draws (like a gutshot or flush draw) that are not actually present on the board."""
        val user = buildString {
            append("Spot: $spot\nHand: $hand\nChart/Solver action: $correct\nUser chose: $given")
            if (solverInfo.isNotBlank()) append("\nSolver facts: $solverInfo")
        }
        GeminiClient.json(ctx, system, GeminiClient.user(user), GeminiClient.schema("text"), 0.0, "poker explain")
            .onSuccess { o ->
                val text = o.optString("text").replace(Regex("[*#`\t]+"), "").trim().replace("\r", "").replace('\n', NL).take(900)
                reply(gy + text.ifEmpty { "Brak wyjaśnienia." })
            }
            .onFailure { reply("${gy}Nie udało się: ${field(it.message)}") }
    }

    /** New words as a checklist note (tags: rozmowa, <language>), so they can be practised later. */
    private fun saveNote(ctx: Context, s: Session, words: List<String>, corrections: List<String>) {
        val id = System.currentTimeMillis() / 1000
        val day = SimpleDateFormat("d.MM", Locale.ROOT).format(Date())
        val body = (words.map { "[ ] $it" } + if (corrections.isEmpty()) emptyList() else listOf("") + corrections).joinToString("\n")
        Notes.addFromApp(ctx, id, "Rozmowa $day – słowa", listOf("rozmowa", Lang[s.lang].name), body)
    }
}

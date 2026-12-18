package io.github.jrm224.einkcompanion

import android.content.Context
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors

/**
 * Powiedz to (`handheld_ui::powiedz`): short everyday situations that make
 * the learner say a word they know, and a judgement of the spoken answer.
 * - `PS\t<id>\t<lang>\t<word>\t<pl>\t<known words>` → `PQ\t<id>\t<situation>\t<pl>`
 * - a voice recording with purpose `say <id>` → `PA\t<id>\t<g|c|w>\t<heard>\t<better>\t<note>`
 * - failures → `PE\t<id>\t<message>`
 */
object Practice {
    /** `phrase`: a round built around a saved Tłumacz phrase (instead of `word`). */
    private class Situation(val lang: String, val word: String, val pl: String, val text: String, val textPl: String, val example: String, val phrase: Phrases.Phrase? = null) {
        /** Only the first answer counts for the phrase's schedule (like the handheld's flashcards). */
        @Volatile var graded = false
    }

    /** Rounds served per language: every third may use a due phrase. */
    private val rounds = HashMap<String, Int>()

    private val io = Executors.newCachedThreadPool()
    private val situations = ConcurrentHashMap<Long, Situation>()



    fun situation(ctx: Context, line: String, reply: (String) -> Unit) = io.execute {
        val p = line.split('\t')
        val id = p.getOrNull(1)?.toLongOrNull() ?: return@execute
        val (lang, reqWord, reqPl, known) = listOf(2, 3, 4, 5).map { p.getOrElse(it) { "" } }
        val target = Lang[lang].instrumental
        val round = synchronized(rounds) { rounds.merge(lang, 1, Int::plus)!! }
        val phrase = if (round % 3 == 0) Phrases.due(ctx, lang) else null
        val (word, pl) = phrase?.let { it.target to it.pl } ?: (reqWord to reqPl)
        val goal = if (phrase != null) "musi sam powiedzieć frazę „$word” ($pl), dosłownie albo z drobną zmianą pasującą do sytuacji" else "naturalnie użyje słowa „$word” ($pl), w odpowiedniej formie"
        val system = """Tworzysz ćwiczenie mówienia dla Polaka uczącego się języka (poziom A2). Wymyśl krótką, codzienną, konkretną sytuację po $target (1–2 krótkie zdania), w której uczeń musi sam coś powiedzieć i $goal.
- Zakończ poleceniem w drugiej osobie, np. „Zapytaj…”, „Powiedz…”, „Zaproponuj…” (po $target).
- NIE używaj „$word” ani jego form w opisie sytuacji – uczeń ma to sam wydobyć z pamięci.
- Używaj prostych słów, najlepiej z tych, które uczeń zna: $known.
- Sytuacje mają być różnorodne i z prawdziwego życia (rozmowa ze znajomym, praca, sklep, podróż, rodzina), nie podręcznikowe.
Zwróć JSON: "situation" – sytuacja po $target; "pl" – jej tłumaczenie na polski; "example" – przykładowa poprawna odpowiedź ucznia po $target."""
        GeminiClient.json(ctx, system, GeminiClient.user("Słowo: $word ($pl)"), GeminiClient.schema("situation", "pl", "example"), 0.0, "practice situation")
            .onSuccess { o ->
                val s = Situation(lang, word, pl, field(o.optString("situation")), field(o.optString("pl")), field(o.optString("example")), phrase)
                if (s.text.isEmpty()) return@onSuccess reply("PE\t$id\tNie udało się wymyślić sytuacji.")
                situations[id] = s
                if (situations.size > 50) situations.keys.sorted().take(situations.size - 50).forEach { situations.remove(it) }
                // Field 5: the phrase (phrase rounds only; no flashcard behind them).
                reply("PQ\t$id\t${s.text}\t${s.textPl}" + (phrase?.let { "\t${field(it.target)} – ${field(it.pl)}" } ?: ""))
            }
            .onFailure { reply("PE\t$id\t${field(it.message)}") }
    }

    /** The spoken answer to situation `id`. */
    fun answer(ctx: Context, id: Long, pcm: ShortArray, reply: (String) -> Unit) = io.execute {
        val s = situations[id] ?: return@execute reply("PE\t$id\tNie pamiętam tej sytuacji – Dalej.")
        val target = Lang[s.lang].instrumental
        val system = """Jesteś życzliwym nauczycielem. Polak (poziom A2) odpowiada głosem po $target na sytuację:
„${s.text}”
${if (s.phrase != null) "Ćwiczona fraza" else "Ćwiczone słowo"}: „${s.word}” (${s.pl}). Przykładowa dobra odpowiedź: „${s.example}”.
Oceń nagranie i zwróć JSON:
- "heard": dosłowna transkrypcja tego, co powiedział uczeń (po $target; pusty, jeśli nic nie słychać).
- "verdict": "g", jeśli odpowiedź pasuje do sytuacji, jest zrozumiała i gramatycznie poprawna (drobne potknięcia wymowy nie szkodzą) i użyto ćwiczonego słowa albo naturalnego odpowiednika; "c", jeśli sens jest dobry, ale jest błąd gramatyczny albo brakuje ćwiczonego słowa; "w", jeśli odpowiedź nie pasuje, jest niezrozumiała, po polsku albo jej nie ma.
- "better": naturalna, poprawna wersja tego, co uczeń chciał powiedzieć, po $target (z ćwiczonym słowem).
- "note": po polsku, najwyżej 90 znaków: co poprawić, albo krótka pochwała."""
        GeminiClient.json(ctx, system, GeminiClient.user(GeminiClient.audio(pcm)), GeminiClient.schema("heard", "verdict", "better", "note"), pcm.size / 16000.0, "practice answer")
            .onSuccess { o ->
                val v = o.optString("verdict").trim().take(1).lowercase().takeIf { it in setOf("g", "c", "w") } ?: "w"
                s.phrase?.takeUnless { s.graded }?.let { s.graded = true; Phrases.grade(ctx, s.lang, it.target, v) }
                reply("PA\t$id\t$v\t${field(o.optString("heard"))}\t${field(o.optString("better"))}\t${field(o.optString("note"))}")
            }
            .onFailure { reply("PE\t$id\t${field(it.message)}") }
    }

    /**
     * A sentence card said aloud (recording `id`): does it match `expected`
     * (the course-language sentence for the Polish `pl`)? Same `PA` / `PE` lines.
     */
    fun check(ctx: Context, id: String, lang: String, expected: String, pl: String, pcm: ShortArray, reply: (String) -> Unit) = io.execute {
        // In English: Gemma on the phone judged wrong sentences as good with a Polish prompt.
        val target = java.util.Locale.forLanguageTag(lang).getDisplayLanguage(java.util.Locale.ENGLISH)
        val system = """You are a kind language teacher. A Polish learner (level A2) must say this sentence in $target: "$pl".
Expected translation: "${expected.replace("\u0301", "")}".
Judge the recording and return JSON:
- "heard": verbatim transcription of what the learner said (in $target; empty if nothing is audible).
- "verdict": "g" if it means the same as the expected sentence and is correct (other word order or synonyms are fine, small pronunciation slips don't matter); "c" if the meaning matches but there is a small mistake (ending, gender, a missing small word); "w" if the meaning is different, it is incomplete, it is in Polish, or nothing was said.
- "better": the expected sentence, or a corrected version of what the learner said, in $target.
- "note": in Polish, at most 90 characters: what to fix, or short praise."""
        GeminiClient.json(ctx, system, GeminiClient.user(GeminiClient.audio(pcm)), GeminiClient.schema("heard", "verdict", "better", "note"), pcm.size / 16000.0, "sentence check")
            .onSuccess { o ->
                val v = o.optString("verdict").trim().take(1).lowercase().takeIf { it in setOf("g", "c", "w") } ?: "w"
                reply("PA\t$id\t$v\t${field(o.optString("heard"))}\t${field(o.optString("better"))}\t${field(o.optString("note"))}")
            }
            .onFailure { reply("PE\t$id\t${field(it.message)}") }
    }
}

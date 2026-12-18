package io.github.jrm224.einkcompanion

import android.content.Context
import java.util.concurrent.Executors

/**
 * Tłumacz (`handheld_ui::tlumacz`): a recording (voice purpose
 * `translate <lang>`) in Polish or the course language, translated into the
 * other → `TT\t<id>\t<heard>\t<translation>\t<note>\t<lang of the
 * translation>` (or `TE\t<id>\t<message>`). `TS\t<lang>\t<Polish>\t
 * <course language>` adds the pair to a Notatki note of phrases per
 * language and to Powiedz to's phrases ([Phrases]).
 */
object Translator {
    private val io = Executors.newSingleThreadExecutor()


    fun translate(ctx: Context, id: String, lang: String, pcm: ShortArray, reply: (String) -> Unit) = io.execute {
        val other = Lang[lang].name
        val system = """Jesteś tłumaczem dla Polaka uczącego się języka (język: $other). Nagranie jest po polsku albo po $other.
Zwróć JSON:
- "heard": dosłowna transkrypcja nagrania. Jeśli nie słychać wyraźnej mowy po polsku albo po $other (cisza, szum, inny język), zwróć pusty tekst – niczego nie zgaduj,
- "source": "pl", jeśli mówiono po polsku, inaczej "other",
- "translation": naturalne tłumaczenie na drugi język (z polskiego na $other, z $other na polski), tak jak powiedziałby to rodzimy użytkownik w codziennej rozmowie${if (lang == "ru-RU") "; rosyjski zawsze cyrylicą (nigdy transliteracją), z akcentem zaznaczonym apostrofem po akcentowanej samogłosce w wyrazach wielosylabowych, np. спаси'бо" else ""},
- "note": po polsku, najwyżej 80 znaków, tylko jeśli to naprawdę pomaga (np. forma grzecznościowa, inne znaczenie, rodzaj); inaczej pusty.
Bez markdown."""
        val contents = GeminiClient.user(GeminiClient.audio(pcm))
        val schema = GeminiClient.schema("heard", "source", "translation", "note")
        GeminiClient.json(ctx, system, contents, schema, pcm.size / 16000.0, "translate")
            .onSuccess { o ->
                val heard = field(o.optString("heard"))
                if (heard.isEmpty()) return@onSuccess reply("TE\t$id\t${GeminiClient.NO_SPEECH}")
                // Stress marks: apostrophe after the vowel -> combining acute, as in the decks.
                val translation = field(o.optString("translation")).replace(Regex("([аеёиоуыэюяАЕЁИОУЫЭЮЯ])'"), "$1\u0301")
                val target = if (o.optString("source") == "pl") lang else "pl-PL"
                reply("TT\t$id\t$heard\t$translation\t${field(o.optString("note"))}\t$target")
            }
            .onFailure { reply("TE\t$id\t${field(it.message)}") }
    }

    /** `TS\t<lang>\t<Polish>\t<course language>`: into the phrase note and Powiedz to. */
    fun save(ctx: Context, line: String) {
        val p = line.split('\t')
        val lang = p.getOrElse(1) { "" }
        val (pl, target) = p.getOrElse(2) { "" } to p.getOrElse(3) { "" }
        val name = Lang[lang].name
        Notes.appendFromApp(ctx, "tlumacz_$lang", "Tłumacz – $name", listOf("tłumacz", name), "[ ] $pl – $target")
        Phrases.add(ctx, lang, pl, target)
        LinkService.log("translator: phrase saved ($lang)")
    }
}

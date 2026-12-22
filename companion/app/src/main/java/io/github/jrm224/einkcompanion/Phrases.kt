package io.github.jrm224.einkcompanion

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

/**
 * Phrases saved in Tłumacz, per course language, each with its own simple
 * spaced-repetition schedule for Powiedz to: due the day after saving; a
 * good answer moves it to 3 days, then ×2.5 (1 → 3 → 7 → 19 → 47 days…),
 * a close one keeps it, a wrong one brings the phrase back the next day.
 */
object Phrases {
    data class Phrase(val pl: String, val target: String, var due: Long, var interval: Double)

    private fun prefs(ctx: Context) = ctx.getSharedPreferences("phrases", Context.MODE_PRIVATE)
    private fun today() = System.currentTimeMillis() / 86_400_000L

    @Synchronized fun load(ctx: Context, lang: String): MutableList<Phrase> {
        val a = runCatching { JSONArray(prefs(ctx).getString(lang, "[]")) }.getOrDefault(JSONArray())
        return (0 until a.length()).map { a.getJSONObject(it) }
            .map { Phrase(it.getString("pl"), it.getString("target"), it.getLong("due"), it.getDouble("interval")) }.toMutableList()
    }

    @Synchronized private fun store(ctx: Context, lang: String, all: List<Phrase>) {
        val a = JSONArray()
        all.forEach { a.put(JSONObject().put("pl", it.pl).put("target", it.target).put("due", it.due).put("interval", it.interval)) }
        prefs(ctx).edit().putString(lang, a.toString()).apply()
    }

    @Synchronized fun add(ctx: Context, lang: String, pl: String, target: String) {
        val all = load(ctx, lang)
        if (all.any { it.target == target }) return
        all += Phrase(pl, target, today() + 1, 1.0)
        store(ctx, lang, all.takeLast(500))
    }

    /** A due phrase (most overdue first), or null. */
    fun due(ctx: Context, lang: String): Phrase? = load(ctx, lang).filter { it.due <= today() }.minByOrNull { it.due }

    /** Schedules `target` from a Powiedz to verdict (`g` / `c` / `w`). */
    @Synchronized fun grade(ctx: Context, lang: String, target: String, verdict: String) {
        val all = load(ctx, lang)
        val p = all.firstOrNull { it.target == target } ?: return
        p.interval = when (verdict) {
            "g" -> if (p.interval < 3.0) 3.0 else p.interval * 2.5
            "c" -> p.interval
            else -> 1.0
        }
        p.due = today() + p.interval.toLong()
        store(ctx, lang, all)
    }
}

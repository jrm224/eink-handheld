package com.jeremimiller.einkcompanion

import android.app.Notification
import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

/** One chat message as forwarded to the handheld. `time` is unix seconds. */
data class Msg(val id: Long, val mine: Boolean, val time: Long, val text: String) {
    /** `M` protocol line (see handheld_ui::chat). */
    fun line() = "M\t$id\t${if (mine) 1 else 0}\t$time\t${text.replace('\t', ' ')}"
}

/** Message cache + settings, persisted in SharedPreferences. */
object Store {
    private const val PREFS = "store"
    private const val MAX = 200
    private const val DUP_WINDOW_S = 120L

    /** Reply action of the latest notification from the contact (in memory only). */
    @Volatile var replyAction: Notification.Action? = null

    private fun prefs(ctx: Context) = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    fun contact(ctx: Context): String = prefs(ctx).getString("contact", "Basia")!!
    fun setContact(ctx: Context, name: String) = prefs(ctx).edit().putString("contact", name.trim()).apply()

    fun geminiKey(ctx: Context): String? = prefs(ctx).getString("gemini_key", null)
    fun setGeminiKey(ctx: Context, k: String) = prefs(ctx).edit().putString("gemini_key", k.trim()).apply()

    /** GitHub `owner/repo` (or direct `.bin` URL) used for OTA firmware updates. */
    fun githubRepo(ctx: Context): String = prefs(ctx).getString("github_repo", "jrm224/eink-handheld")!!
    fun setGithubRepo(ctx: Context, r: String) = prefs(ctx).edit().putString("github_repo", r.trim()).apply()

    /** Optional GitHub Personal Access Token (only needed if the OTA repo is private). */
    fun githubToken(ctx: Context): String? = prefs(ctx).getString("github_token", null)
    fun setGithubToken(ctx: Context, t: String) = prefs(ctx).edit().putString("github_token", t.trim()).apply()

    /** Answer with Gemma on the phone ([LocalLlm]) first, Gemini only as a fallback. */
    fun offline(ctx: Context): Boolean = prefs(ctx).getBoolean("offline", false)
    fun setOffline(ctx: Context, on: Boolean) = prefs(ctx).edit().putBoolean("offline", on).apply()

    fun deviceAddress(ctx: Context): String? = prefs(ctx).getString("device", null)
    fun setDeviceAddress(ctx: Context, a: String?) = prefs(ctx).edit().putString("device", a).apply()

    fun lastLocation(ctx: Context): Pair<Double, Double>? {
        val p = prefs(ctx)
        if (!p.contains("loc_lat") || !p.contains("loc_lon")) return null
        val lat = java.lang.Double.longBitsToDouble(p.getLong("loc_lat", 0L))
        val lon = java.lang.Double.longBitsToDouble(p.getLong("loc_lon", 0L))
        return if (lat.isFinite() && lon.isFinite()) lat to lon else null
    }

    fun setLastLocation(ctx: Context, lat: Double, lon: Double) {
        prefs(ctx).edit()
            .putLong("loc_lat", java.lang.Double.doubleToRawLongBits(lat))
            .putLong("loc_lon", java.lang.Double.doubleToRawLongBits(lon))
            .apply()
    }

    @Synchronized
    fun messages(ctx: Context): List<Msg> {
        val arr = JSONArray(prefs(ctx).getString("msgs", "[]"))
        return (0 until arr.length()).map {
            val o = arr.getJSONObject(it)
            Msg(o.getLong("id"), o.getBoolean("mine"), o.getLong("time"), o.getString("text"))
        }
    }

    /**
     * Adds messages not seen before. Duplicate = same direction and text
     * within [DUP_WINDOW_S] (the chat reader only knows times to the
     * minute; notifications know them to the second).
     * Returns the newly added ones (with fresh, increasing ids).
     */
    @Synchronized
    fun addNew(ctx: Context, incoming: List<Triple<Boolean, Long, String>>): List<Msg> {
        val p = prefs(ctx)
        val all = messages(ctx).toMutableList()
        var next = p.getLong("next", 1)
        val added = mutableListOf<Msg>()
        for ((mine, time, text) in incoming.sortedBy { it.second }) {
            if (all.any { it.mine == mine && it.text == text && kotlin.math.abs(it.time - time) <= DUP_WINDOW_S }) continue
            val m = Msg(next++, mine, time, text)
            all += m
            added += m
        }
        if (added.isEmpty()) return added
        val keep = all.takeLast(MAX)
        val arr = JSONArray()
        keep.forEach {
            arr.put(JSONObject().put("id", it.id).put("mine", it.mine).put("time", it.time).put("text", it.text))
        }
        p.edit().putString("msgs", arr.toString()).putLong("next", next).apply()
        return added
    }
}

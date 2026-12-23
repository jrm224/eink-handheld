package io.github.jrm224.einkcompanion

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

    fun contact(ctx: Context): String = prefs(ctx).getString("contact", "")!!
    fun setContact(ctx: Context, name: String) = prefs(ctx).edit().putString("contact", name.trim()).apply()

    fun geminiKey(ctx: Context): String? = prefs(ctx).getString("gemini_key", null)
    fun setGeminiKey(ctx: Context, k: String) = prefs(ctx).edit().putString("gemini_key", k.trim()).apply()

    /** GitHub `owner/repo` (or direct `.bin` URL) used for OTA firmware updates. */
    fun githubRepo(ctx: Context): String = prefs(ctx).getString("github_repo", "jrm224/eink-handheld")!!
    fun setGithubRepo(ctx: Context, r: String) = prefs(ctx).edit().putString("github_repo", r.trim()).apply()

    /** Optional GitHub Personal Access Token (only needed if the OTA repo is private). */
    fun githubToken(ctx: Context): String? = prefs(ctx).getString("github_token", null)
    fun setGithubToken(ctx: Context, t: String) = prefs(ctx).edit().putString("github_token", t.trim()).apply()

    /** Automatically check GitHub and flash newer firmware when the handheld plugs in to charge. */
    fun autoOtaOnCharge(ctx: Context): Boolean = prefs(ctx).getBoolean("auto_ota_charge", true)
    fun setAutoOtaOnCharge(ctx: Context, on: Boolean) = prefs(ctx).edit().putBoolean("auto_ota_charge", on).apply()

    fun lastOtaTag(ctx: Context): String = prefs(ctx).getString("last_ota_tag", "") ?: ""
    fun lastOtaBuildUnix(ctx: Context): Long = prefs(ctx).getLong("last_ota_build", 0L)
    fun setLastOta(ctx: Context, tag: String, buildUnix: Long) = prefs(ctx).edit()
        .putString("last_ota_tag", tag)
        .putLong("last_ota_build", buildUnix)
        .apply()

    /** Answer with Gemma on the phone ([LocalLlm]) first, Gemini only as a fallback. */
    fun offline(ctx: Context): Boolean = prefs(ctx).getBoolean("offline", false)
    fun setOffline(ctx: Context, on: Boolean) = prefs(ctx).edit().putBoolean("offline", on).apply()

    fun deviceAddress(ctx: Context): String? = prefs(ctx).getString("device", null)
    fun setDeviceAddress(ctx: Context, a: String?) = prefs(ctx).edit().putString("device", a).apply()

    // --- Device mode, 3x3 launcher layout (`CF`), and Dzisiaj topic weights (`DW`) ---

    val KNOWN_APPS = listOf("radar", "learn", "qr", "chat", "notes", "gemini", "media", "today", "lang", "poker", "scrabble")
    val DEFAULT_SLOTS = listOf("radar", "learn", "qr", "chat", "notes", "gemini", "media", "-", "today")
    val DEFAULT_WEIGHTS = intArrayOf(2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 0)
    const val DEFAULT_LANG_MASK = 1 // bit 0 = RU, bit 1 = DE, bit 2 = IT

    /** 0 = Launcher (3x3 grid), 1 = TodayOnly (boots straight into Dzisiaj). */
    fun deviceMode(ctx: Context): Int = prefs(ctx).getInt("device_mode", 0).coerceIn(0, 1)
    fun setDeviceMode(ctx: Context, mode: Int) = prefs(ctx).edit().putInt("device_mode", mode.coerceIn(0, 1)).apply()

    /** Exactly 9 tokens (`radar`, `learn`, `qr`, ..., `today`, or `-` for empty slot). */
    fun launcherSlots(ctx: Context): List<String> {
        val raw = prefs(ctx).getString("launcher_slots", null) ?: return DEFAULT_SLOTS
        val parts = raw.split(',').map { it.trim() }
        if (parts.size != 9 || parts.all { it == "-" || it !in KNOWN_APPS }) return DEFAULT_SLOTS
        val seen = mutableSetOf<String>()
        val clean = parts.map { tok ->
            if (tok in KNOWN_APPS && seen.add(tok)) tok else "-"
        }
        return if (seen.isEmpty()) DEFAULT_SLOTS else clean
    }

    fun setLauncherSlots(ctx: Context, slots: List<String>) {
        if (slots.size != 9 || slots.none { it in KNOWN_APPS }) return
        prefs(ctx).edit().putString("launcher_slots", slots.joinToString(",")).apply()
    }

    fun configLine(ctx: Context): String = "CF\t${deviceMode(ctx)}\t${launcherSlots(ctx).joinToString(",")}"

    fun setPendingConfigSync(ctx: Context, pending: Boolean) =
        prefs(ctx).edit().putBoolean("pending_cfg_sync", pending).apply()

    fun takePendingConfigSync(ctx: Context): Boolean {
        val p = prefs(ctx)
        if (!p.getBoolean("pending_cfg_sync", false)) return false
        p.edit().putBoolean("pending_cfg_sync", false).apply()
        return true
    }

    fun dailyGoal(ctx: Context): Int = prefs(ctx).getInt("daily_goal", 25).coerceIn(5, 200)
    fun setDailyGoal(ctx: Context, goal: Int) = prefs(ctx).edit().putInt("daily_goal", goal.coerceIn(5, 200)).apply()

    fun dailyLangMask(ctx: Context): Int = prefs(ctx).getInt("daily_lang_mask", DEFAULT_LANG_MASK) and 0b111
    fun setDailyLangMask(ctx: Context, mask: Int) = prefs(ctx).edit().putInt("daily_lang_mask", mask and 0b111).apply()

    /** 13 weights (0..5) in `Source::ALL` order (RU×3, DE×3, IT×3, Poker×3, Scrabble). */
    fun dailyWeights(ctx: Context): IntArray {
        val raw = prefs(ctx).getString("daily_weights_v5", null)
        if (raw != null) {
            val parts = raw.split(',')
            if (parts.size == 13) {
                return IntArray(13) { i -> (parts[i].trim().toIntOrNull() ?: 0).coerceIn(0, 5) }
            }
        }
        // Migrate legacy 9-weight pref if present.
        val old = prefs(ctx).getString("daily_weights", null)?.split(',')
        if (old != null && old.size == 9) {
            val v4 = IntArray(9) { i -> (old[i].trim().toIntOrNull() ?: 0).coerceIn(0, 5) }
            val out = DEFAULT_WEIGHTS.copyOf()
            var mask = 0
            if (v4[0] > 0 || v4[1] > 0 || v4[2] > 0) {
                mask = mask or 1
                out[0] = v4[0]; out[1] = v4[1]; out[2] = v4[2]
            }
            if (v4[7] > 0) {
                mask = mask or 2
                out[3] = v4[7]; out[4] = v4[7]; out[5] = v4[7]
            }
            if (v4[8] > 0) {
                mask = mask or 4
                out[6] = v4[8]; out[7] = v4[8]; out[8] = v4[8]
            }
            out[9] = v4[3]; out[10] = v4[4]; out[11] = v4[5]; out[12] = v4[6]
            setDailyLangMask(ctx, mask)
            setDailyWeights(ctx, out)
            return out
        }
        return DEFAULT_WEIGHTS.copyOf()
    }

    fun setDailyWeights(ctx: Context, weights: IntArray) {
        if (weights.size != 13) return
        val csv = weights.joinToString(",") { it.coerceIn(0, 5).toString() }
        prefs(ctx).edit().putString("daily_weights_v5", csv).apply()
    }

    fun effectiveWeight(weights: IntArray, langMask: Int, idx: Int): Int {
        if (idx in 0..8) {
            val lg = idx / 3
            if ((langMask and (1 shl lg)) == 0) return 0
        }
        return weights[idx].coerceIn(0, 5)
    }

    fun totalEffectiveWeight(weights: IntArray, langMask: Int): Int =
        (0 until 13).sumOf { effectiveWeight(weights, langMask, it) }

    fun dailyWeightsLine(ctx: Context): String =
        "DW\t${dailyGoal(ctx)}\t${dailyWeights(ctx).joinToString(",")}\t${dailyLangMask(ctx)}"

    fun setPendingWeightsSync(ctx: Context, pending: Boolean) =
        prefs(ctx).edit().putBoolean("pending_dw_sync", pending).apply()

    fun takePendingWeightsSync(ctx: Context): Boolean {
        val p = prefs(ctx)
        if (!p.getBoolean("pending_dw_sync", false)) return false
        p.edit().putBoolean("pending_dw_sync", false).apply()
        return true
    }

    // --- Saved QR codes (`QC` / `QA`) ---

    fun qrCodes(ctx: Context): List<QrEntry> {
        val arr = runCatching { JSONArray(prefs(ctx).getString("qr_codes", "[]")) }.getOrNull() ?: return emptyList()
        val out = mutableListOf<QrEntry>()
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            val label = o.optString("label", "").trim()
            val text = o.optString("text", "")
            val size = o.optInt("size", 0)
            val hex = o.optString("hex", "")
            if (label.isNotEmpty() && size in 21..65 && hex.isNotEmpty()) {
                out += QrEntry(label, text, size, hex)
            }
        }
        return out
    }

    fun setQrCodes(ctx: Context, codes: List<QrEntry>) {
        val arr = JSONArray()
        codes.take(QrCodes.MAX_CODES).forEach { e ->
            arr.put(
                JSONObject()
                    .put("label", e.label)
                    .put("text", e.text)
                    .put("size", e.size)
                    .put("hex", e.hexBits)
            )
        }
        prefs(ctx).edit().putString("qr_codes", arr.toString()).apply()
    }

    fun addOrUpdateQrCode(ctx: Context, entry: QrEntry): List<QrEntry> {
        val list = qrCodes(ctx).toMutableList()
        val idx = list.indexOfFirst { it.label.equals(entry.label, ignoreCase = true) }
        if (idx >= 0) {
            list[idx] = entry
        } else {
            if (list.size >= QrCodes.MAX_CODES) list.removeAt(list.lastIndex)
            list.add(0, entry)
        }
        setQrCodes(ctx, list)
        return list
    }

    fun setPendingQrSync(ctx: Context, pending: Boolean) =
        prefs(ctx).edit().putBoolean("pending_qr_sync", pending).apply()

    fun takePendingQrSync(ctx: Context): Boolean {
        val p = prefs(ctx)
        if (!p.getBoolean("pending_qr_sync", false)) return false
        p.edit().putBoolean("pending_qr_sync", false).apply()
        return true
    }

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

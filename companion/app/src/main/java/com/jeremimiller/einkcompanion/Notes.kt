package com.jeremimiller.einkcompanion

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.provider.MediaStore
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/**
 * Notatki on the phone side (see `handheld_ui::notes` for the protocol):
 * receives note recordings from the handheld, transcribes them with Gemini
 * (title, topic tags, text, checklist), sends the note back and mirrors
 * every note as Markdown in Documents/Notatki.
 *
 * Received audio is kept in app storage until transcribed, so a failed
 * transcription (no network) is retried later instead of being lost.
 */
object Notes {
    /**
     * `adds`: the latest Dopisz additions as (recording id, text), in
     * recording order, so one transcribed late can still go in its place.
     */
    data class Note(val id: Long, var title: String, var tags: List<String>, var body: String, var uri: String?, var adds: List<Pair<Long, String>> = emptyList()) {
        /**
         * Adds recording `rec`'s text in recording order: normally at the end;
         * if later additions were transcribed first (the earlier recording
         * reached the phone late), before them, provided the body still ends
         * with them (no edits since).
         */
        fun addPart(rec: Long, text: String) {
            if (text.isBlank()) return
            val later = adds.filter { it.first > rec }
            val tail = later.joinToString("\n") { it.second }
            body = if (later.isNotEmpty() && body.endsWith(tail)) {
                listOf(body.removeSuffix(tail).trimEnd('\n'), text, tail).filter { it.isNotBlank() }.joinToString("\n")
            } else {
                listOf(body, text).filter { it.isNotBlank() }.joinToString("\n")
            }
            adds = (adds + (rec to text)).sortedBy { it.first }.takeLast(10)
        }
    }

    private class Session(val id: Long, val appendTo: Long, val blocks: Adpcm.Blocks = Adpcm.Blocks())

    private const val NL = '\u001F'
    /** Longest note body the handheld stores, in bytes (`notes.rs` MAX_BODY). */
    private const val MAX_BODY = 3000
    private val worker = Executors.newSingleThreadScheduledExecutor()
    private var session: Session? = null
    private var retryScheduled = false

    // --- Receiving audio ----------------------------------------------------

    @Synchronized fun begin(id: Long, appendTo: Long) {
        session = Session(id, appendTo)
    }

    @Synchronized fun cancel(id: Long) {
        if (session?.id == id) session = null
    }

    @Synchronized fun onAudio(value: ByteArray) {
        session?.blocks?.add(value)
    }

    /** `N end`: confirm (`NK`), or ask for missing blocks (`NQ`). */
    @Synchronized fun end(ctx: Context, id: Long, total: Int, send: (String) -> Unit) {
        val s = session
        val missing = if (s?.id == id) s.blocks.missing(total) else total
        if (s == null || missing > 0) {
            LinkService.log("note $id: $missing of $total block(s) missing, asking again")
            return send("NQ\t$id")
        }
        val dir = jobsDir(ctx)
        File(dir, "$id.adpcm").writeBytes(s.blocks.bytes(total))
        File(dir, "$id.json").writeText(JSONObject().put("appendTo", s.appendTo).toString())
        session = null
        LinkService.log("note $id: ${total / 50.0} s received")
        send("NK\t$id")
        process(ctx)
    }

    // --- Transcription queue ------------------------------------------------

    private fun jobsDir(ctx: Context) = File(ctx.filesDir, "note_jobs").apply { mkdirs() }

    /** Transcribes waiting recordings, oldest first (in the background). */
    fun process(ctx: Context) = worker.execute {
        val jobs = jobsDir(ctx).listFiles { f -> f.name.endsWith(".adpcm") }?.sortedBy { it.name } ?: return@execute
        for (audio in jobs) {
            val id = audio.name.removeSuffix(".adpcm").toLongOrNull() ?: continue
            val meta = File(audio.parentFile, "$id.json")
            if (isDone(ctx, id)) {
                // Re-uploaded (the handheld missed our NK): already in its note.
                LinkService.log("note $id: already transcribed, skipping the re-upload")
                audio.delete(); meta.delete()
                continue
            }
            val appendTo = runCatching { JSONObject(meta.readText()).optLong("appendTo") }.getOrDefault(0L)
            val pcm = Adpcm.decodeAll(audio.readBytes())
            val target = if (appendTo != 0L) appendTo else id
            val r = GeminiClient.note(ctx, pcm, allTags(ctx), load(ctx)[target]?.title.takeIf { appendTo != 0L })
            r.onSuccess { draft -> synchronized(this) {
                // The transcription took seconds: work on the note as it is now
                // (edited or deleted on the handheld meanwhile).
                if (!audio.exists()) return@onSuccess LinkService.log("note $id: deleted during transcription")
                val existing = load(ctx)[target]
                val note = if (appendTo != 0L && existing != null) {
                    existing.apply {
                        addPart(id, draft.body)
                        tags = (tags + draft.tags).distinct().take(4)
                    }
                } else if (existing != null && appendTo == 0L) {
                    // Additions were transcribed before the note itself: it goes first.
                    existing.apply {
                        title = draft.title
                        body = listOf(draft.body, body).filter { it.isNotBlank() }.joinToString("\n")
                        tags = (draft.tags + tags).distinct().take(4)
                    }
                } else {
                    Note(target, draft.title, draft.tags, draft.body, null)
                }
                save(ctx, note)
                markDone(ctx, id)
                LinkService.log("note $target: transcribed \"${note.title}\" ${note.tags}")
                deliver(ctx, target, lineFor(note))
            } }.onFailure { e ->
                val msg = e.message ?: "Błąd"
                if (msg == GeminiClient.NO_SPEECH || msg.contains("klucz", ignoreCase = true)) {
                    LinkService.log("note $id: $msg")
                    deliver(ctx, target, "NE\t$target\t$msg")
                } else {
                    // Network / overload: keep the audio, try again later.
                    LinkService.log("note $id: $msg, retrying later")
                    scheduleRetry(ctx)
                    return@execute
                }
            }
            audio.delete()
            meta.delete()
        }
    }

    /** Recording ids already transcribed (last 300), so a re-upload isn't added twice. */
    private fun doneIds(ctx: Context) = ctx.getSharedPreferences("notes_done", Context.MODE_PRIVATE)

    @Synchronized private fun isDone(ctx: Context, id: Long) = doneIds(ctx).getString("ids", "")!!.split(',').contains(id.toString())

    @Synchronized private fun markDone(ctx: Context, id: Long) {
        val ids = doneIds(ctx).getString("ids", "")!!.split(',').filter { it.isNotEmpty() } + id.toString()
        doneIds(ctx).edit().putString("ids", ids.takeLast(300).joinToString(",")).apply()
    }

    private fun scheduleRetry(ctx: Context) {
        if (retryScheduled) return
        retryScheduled = true
        worker.schedule({ retryScheduled = false; process(ctx) }, 2, TimeUnit.MINUTES)
    }

    // --- Lines to the handheld (kept until delivered) --------------------------

    private fun outboxFile(ctx: Context) = File(ctx.filesDir, "notes_outbox.json")

    @Synchronized private fun deliver(ctx: Context, id: Long, line: String) {
        if (LinkService.sendIfConnected(line)) return
        val o = Storage.parseOrQuarantine(outboxFile(ctx)) { JSONObject(it) } ?: JSONObject()
        o.put(id.toString(), line)
        Storage.write(outboxFile(ctx), o.toString())
    }

    /** After the handheld's hello: send what it missed and retry transcriptions. */
    @Synchronized fun onHello(ctx: Context, send: (String) -> Unit) {
        val f = outboxFile(ctx)
        if (f.exists()) {
            val o = Storage.parseOrQuarantine(f) { JSONObject(it) } ?: JSONObject()
            o.keys().forEach { send(o.getString(it)) }
            f.delete()
        }
        process(ctx)
    }

    private fun lineFor(n: Note) =
        "NT\t${n.id}\t${clean(n.title)}\t${n.tags.joinToString(",") { clean(it) }}\t${n.body.replace("\t", " ").replace('\n', NL)}"

    private fun clean(s: String) = s.replace(Regex("[\t\n,$NL]"), " ").trim()

    /** A note created on the phone (e.g. Rozmowa's new words), sent to the handheld. */
    fun addFromApp(ctx: Context, id: Long, title: String, tags: List<String>, body: String) {
        val n = Note(id, title, tags, body, null)
        save(ctx, n)
        deliver(ctx, id, lineFor(n))
    }

    /**
     * Appends `line` to the app note kept under `key` (e.g. Tłumacz's
     * phrases per language), creating it (titled `title`) if it doesn't
     * exist or was deleted on the handheld.
     */
    @Synchronized fun appendFromApp(ctx: Context, key: String, title: String, tags: List<String>, line: String) {
        val prefs = ctx.getSharedPreferences("notes_app", Context.MODE_PRIVATE)
        val existing = load(ctx)[prefs.getLong(key, 0)]
        // A full note (the handheld keeps MAX_BODY bytes of it) is left as it is.
        if (existing == null || (existing.body + "\n" + line).toByteArray().size > MAX_BODY) {
            val id = System.currentTimeMillis() / 1000
            prefs.edit().putLong(key, id).apply()
            return addFromApp(ctx, id, title, tags, line)
        }
        existing.body = listOf(existing.body, line).filter { it.isNotBlank() }.joinToString("\n")
        save(ctx, existing)
        deliver(ctx, existing.id, lineFor(existing))
    }

    // --- Edits from the handheld ----------------------------------------------

    /** `NU\tid\ttitle\ttags\tbody`. */
    @Synchronized fun onUpdate(ctx: Context, line: String) {
        val p = line.split('\t', limit = 5)
        val id = p.getOrNull(1)?.toLongOrNull() ?: return
        val n = load(ctx)[id] ?: Note(id, "", emptyList(), "", null)
        n.title = p.getOrNull(2) ?: n.title
        n.tags = p.getOrNull(3)?.split(',')?.map { it.trim() }?.filter { it.isNotEmpty() } ?: n.tags
        n.body = (p.getOrNull(4) ?: "").replace(NL, '\n')
        save(ctx, n)
    }

    /** `ND\tid`: also drops a recording still waiting for transcription. */
    @Synchronized fun onDelete(ctx: Context, id: Long) {
        File(jobsDir(ctx), "$id.adpcm").delete()
        File(jobsDir(ctx), "$id.json").delete()
        val all = load(ctx)
        val n = all.remove(id) ?: return
        n.uri?.let { runCatching { ctx.contentResolver.delete(Uri.parse(it), null, null) } }
        write(ctx, all)
        LinkService.log("note $id deleted")
    }

    // --- Store + Markdown mirror ----------------------------------------------

    private fun storeFile(ctx: Context) = File(ctx.filesDir, "notes.json")

    @Synchronized fun load(ctx: Context): LinkedHashMap<Long, Note> {
        val out = LinkedHashMap<Long, Note>()
        val a = Storage.parseOrQuarantine(storeFile(ctx)) { JSONArray(it) } ?: JSONArray()
        for (i in 0 until a.length()) {
            val o = a.getJSONObject(i)
            val tags = o.optJSONArray("tags")?.let { t -> (0 until t.length()).map { t.getString(it) } } ?: emptyList()
            val adds = o.optJSONArray("adds")?.let { a2 -> (0 until a2.length()).map { a2.getJSONArray(it).let { e -> e.getLong(0) to e.getString(1) } } } ?: emptyList()
            out[o.getLong("id")] = Note(o.getLong("id"), o.optString("title"), tags, o.optString("body"), o.optString("uri").ifBlank { null }, adds)
        }
        return out
    }

    @Synchronized private fun write(ctx: Context, all: Map<Long, Note>) {
        val a = JSONArray()
        all.values.sortedBy { it.id }.forEach {
            a.put(JSONObject().put("id", it.id).put("title", it.title).put("tags", JSONArray(it.tags)).put("body", it.body).put("uri", it.uri ?: "")
                .put("adds", JSONArray(it.adds.map { (rec, text) -> JSONArray().put(rec).put(text) })))
        }
        Storage.write(storeFile(ctx), a.toString())
    }

    private fun allTags(ctx: Context): List<String> =
        load(ctx).values.flatMap { it.tags }.groupingBy { it }.eachCount().entries.sortedByDescending { it.value }.map { it.key }.take(40)

    @Synchronized private fun save(ctx: Context, n: Note) {
        mirror(ctx, n)
        val all = load(ctx)
        all[n.id] = n
        write(ctx, all)
    }

    /** Writes Documents/Notatki/<date> <title>.md (created once, then updated). */
    private fun mirror(ctx: Context, n: Note) {
        val date = SimpleDateFormat("yyyy-MM-dd", Locale.ROOT).format(Date(n.id * 1000))
        val md = buildString {
            append("# ${n.title}\n\n")
            append(date)
            if (n.tags.isNotEmpty()) append(" · ").append(n.tags.joinToString(" ") { "#" + it.replace(' ', '-') })
            append("\n\n")
            for (l in n.body.split('\n')) {
                append(
                    when {
                        l.startsWith("[ ] ") -> "- [ ] " + l.drop(4)
                        l.startsWith("[x] ") -> "- [x] " + l.drop(4)
                        else -> l
                    },
                ).append('\n')
            }
        }
        val resolver = ctx.contentResolver
        n.uri?.let { u ->
            val ok = runCatching { resolver.openOutputStream(Uri.parse(u), "wt")!!.use { it.write(md.toByteArray()) } }.isSuccess
            if (ok) return
        }
        val safeTitle = n.title.replace(Regex("[\\\\/:*?\"<>|]"), "").take(50).trim().ifBlank { "notatka" }
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, "$date $safeTitle.md")
            put(MediaStore.MediaColumns.MIME_TYPE, "text/markdown")
            put(MediaStore.MediaColumns.RELATIVE_PATH, "Documents/Notatki/")
        }
        try {
            val uri = resolver.insert(MediaStore.Files.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY), values) ?: return
            resolver.openOutputStream(uri, "wt")!!.use { it.write(md.toByteArray()) }
            n.uri = uri.toString()
        } catch (e: Exception) {
            LinkService.log("note ${n.id}: Markdown copy failed: $e")
        }
    }
}

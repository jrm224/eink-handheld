package io.github.jrm224.einkcompanion

import android.content.ContentValues
import android.content.Context
import android.provider.MediaStore
import java.io.File
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import kotlin.concurrent.thread

/**
 * Samples of what the NTS player is playing, saved as WAV in
 * Music/NTS Samples (the handheld's `MK` lines, see `handheld_ui::media`):
 * - `back`: starts a recording that begins 30 s in the past (the player
 *   keeps the last [BACK_S] seconds of decoded audio in memory);
 * - `now`: starts a recording from now;
 * - `stop`: stops and saves.
 * Recordings go to a cache file first (the WAV header needs the length) and
 * stop by themselves after [MAX_S]. The state goes to the handheld as `MR`.
 */
object Sampler {
    private const val BACK_S = 30
    private const val MAX_S = 600

    private var rate = 44100
    private var channels = 2
    private var ring = ByteArray(0)
    private var ringPos = 0
    private var ringFull = false
    private var out: FileOutputStream? = null
    private var file: File? = null
    private var written = 0L
    private var title = ""

    @Volatile var recording = false
        private set

    /** Decoded PCM (16-bit interleaved) from the player; called on its playback thread. */
    @Synchronized
    fun feed(pcm: ByteBuffer, sampleRate: Int, ch: Int) {
        if (sampleRate != rate || ch != channels || ring.isEmpty()) {
            rate = sampleRate
            channels = ch
            ring = ByteArray(BACK_S * rate * channels * 2)
            ringPos = 0
            ringFull = false
        }
        val bytes = ByteArray(pcm.remaining()).also { pcm.duplicate().get(it) }
        var off = 0
        while (off < bytes.size) {
            val n = minOf(bytes.size - off, ring.size - ringPos)
            System.arraycopy(bytes, off, ring, ringPos, n)
            ringPos = (ringPos + n) % ring.size
            if (ringPos == 0) ringFull = true
            off += n
        }
        out?.let {
            it.write(bytes)
            written += bytes.size
            if (written >= MAX_S.toLong() * rate * channels * 2) stopLater = true
        }
    }

    /** Set when the length limit is hit (saved from [poll], off the audio thread). */
    @Volatile private var stopLater = false

    @Synchronized
    fun start(ctx: Context, back: Boolean, what: String, reply: (String) -> Unit) {
        if (recording) return stop(ctx, reply)
        if (!NtsPlayer.isPlaying()) return reply("MS\tNTS nie gra – nie ma czego nagrać.")
        val f = File(ctx.cacheDir, "sample.pcm")
        out = FileOutputStream(f)
        file = f
        written = 0
        title = what
        if (back && ring.isNotEmpty()) {
            val start = if (ringFull) ringPos else 0
            val len = if (ringFull) ring.size else ringPos
            val first = minOf(len, ring.size - start)
            out!!.write(ring, start, first)
            out!!.write(ring, 0, len - first)
            written = len.toLong()
        }
        recording = true
        stopLater = false
        reply("MR\t1")
        reply("MS\t● nagrywam${if (back) " (od 30 s wstecz)" else ""}")
        LinkService.log("sample: started (${if (back) "30 s back" else "now"}), $what")
        watchdog(ctx, reply)
    }

    private fun watchdog(ctx: Context, reply: (String) -> Unit) {
        android.os.Handler(android.os.Looper.getMainLooper()).postDelayed({
            if (!recording) return@postDelayed
            if (stopLater) stop(ctx, reply) else watchdog(ctx, reply)
        }, 1000)
    }

    /** Stops and saves; replies with where it went. */
    @Synchronized
    fun stop(ctx: Context, reply: (String) -> Unit) {
        if (!recording) return
        recording = false
        out?.close()
        out = null
        val pcm = file ?: return
        file = null
        val (len, r, ch, what) = Quad(written, rate, channels, title)
        reply("MR\t0")
        // Up to ~100 MB to copy: off the caller's thread.
        thread(name = "sample-save") { save(ctx, pcm, len, r, ch, what, reply) }
    }

    private data class Quad(val written: Long, val rate: Int, val channels: Int, val title: String)

    private fun save(ctx: Context, pcm: File, written: Long, rate: Int, channels: Int, title: String, reply: (String) -> Unit) {
        val seconds = written / (rate * channels * 2)
        try {
            val name = SimpleDateFormat("yyyy-MM-dd HH.mm.ss", Locale.ROOT).format(Date()) +
                (if (title.isNotBlank()) " ${title.replace(Regex("[\\\\/:*?\"<>|]"), " ").trim()}" else "") + ".wav"
            val values = ContentValues().apply {
                put(MediaStore.Audio.Media.DISPLAY_NAME, name)
                put(MediaStore.Audio.Media.MIME_TYPE, "audio/wav")
                put(MediaStore.Audio.Media.RELATIVE_PATH, "Music/NTS Samples")
                put(MediaStore.Audio.Media.IS_PENDING, 1)
            }
            val resolver = ctx.contentResolver
            val uri = resolver.insert(MediaStore.Audio.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY), values)
                ?: throw IllegalStateException("MediaStore refused the file")
            resolver.openOutputStream(uri)!!.use { o ->
                o.write(wavHeader(written, rate, channels))
                pcm.inputStream().use { it.copyTo(o, 64 * 1024) }
            }
            values.clear()
            values.put(MediaStore.Audio.Media.IS_PENDING, 0)
            resolver.update(uri, values, null, null)
            LinkService.log("sample: saved $name (${seconds} s)")
            reply("MS\tZapisano ${seconds / 60}:${"%02d".format(seconds % 60)} w Music/NTS Samples")
        } catch (e: Exception) {
            LinkService.log("sample: saving failed: $e")
            reply("MS\tNie udało się zapisać próbki (${e.javaClass.simpleName})")
        } finally {
            pcm.delete()
        }
    }

    /** Playback stopped: a running recording is saved. */
    fun playerStopped(ctx: Context, reply: (String) -> Unit) {
        if (recording) stop(ctx, reply)
    }
}

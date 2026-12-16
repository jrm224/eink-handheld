package com.jeremimiller.einkcompanion

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import org.json.JSONObject
import java.net.URL
import java.util.concurrent.Executors

/**
 * NTS Radio played by the companion app itself (the NTS app offers no
 * library access): the two live channels and the Infinite Mixtapes are
 * plain MP3 streams. A media session makes the handheld's HID keys and
 * "now playing" work like with any player.
 *
 * Library ids: `live:1`, `live:2`, `mix:<stream url>` (playable) and the
 * `mixtapes` folder. (Archive episodes are only on SoundCloud/Mixcloud and
 * the NTS app can't be told to play one, so they are not offered.)
 */
object NtsPlayer {
    private const val API = "https://www.nts.live/api/v2"
    private val io = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private var session: MediaSession? = null
    private var focus: AudioFocusRequest? = null
    private var current: Pair<String, String>? = null // (id, title)
    /** Cached Infinite Mixtape titles (stream URL -> title) from browse, so play() skips an API round trip. */
    private val mixtapeTitles = java.util.concurrent.ConcurrentHashMap<String, String>()
    private const val US = '\u001F'

    private fun get(url: String) = JSONObject(URL(url).readText())

    /** NTS titles are upper case: "SOUP TO NUTS W/ ANU" -> "Soup To Nuts w/ Anu". */
    private fun titleCase(s: String) = s.split(' ').joinToString(" ") { w ->
        if (w.equals("w/", true)) "w/" else w.lowercase().replaceFirstChar { it.uppercase() }
    }

    /** Library folder `parent` as `ML` items (`F|P<title>\u001F<id>`); blocking. */
    private fun list(parent: String): List<String> = when {
        parent.isEmpty() -> {
            val now = runCatching { get("$API/live").getJSONArray("results") }.getOrNull()
            val live = (1..2).map { ch ->
                val show = now?.optJSONObject(ch - 1)?.optJSONObject("now")?.optString("broadcast_title").orEmpty()
                "PNTS $ch: ${titleCase(show)}${US}live:$ch"
            }
            live + "FInfinite Mixtapes${US}mixtapes"
        }
        parent == "mixtapes" -> get("$API/mixtapes").getJSONArray("results").let { a ->
            (0 until a.length()).map { a.getJSONObject(it) }.map {
                val title = it.getString("title")
                val url = it.getString("audio_stream_endpoint")
                mixtapeTitles[url] = title
                "P$title${US}mix:$url"
            }
        }
        else -> emptyList()
    }

    fun browse(key: String, parent: String, reply: (String) -> Unit) = io.execute {
        runCatching { list(parent) }
            .onSuccess { reply("ML\t$key\t$parent\t" + it.joinToString("\t") { s -> s.replace('\t', ' ') }) }
            .onFailure { reply("MS\tNTS: brak połączenia (${it.javaClass.simpleName})") }
    }

    /** Plays a library item (or resumes the last / NTS 1 for `""`). */
    fun play(ctx: Context, id: String, reply: (String) -> Unit) {
        val target = id.ifEmpty { current?.first ?: "live:1" }
        // Wznów (or the same item) while it's on: don't reload the stream.
        if (stream != null && target == current?.first) {
            lastReply = reply
            if (paused) resume()
            return reply("MS\t${current?.second.orEmpty()} gra")
        }
        when {
            target.startsWith("live:") -> io.execute {
                val ch = target.removePrefix("live:").toInt()
                val show = runCatching { get("$API/live").getJSONArray("results").getJSONObject(ch - 1).getJSONObject("now").getString("broadcast_title") }.getOrDefault("")
                val url = if (ch == 1) "https://stream-relay-geo.ntslive.net/stream" else "https://stream-relay-geo.ntslive.net/stream2"
                main.post { start(ctx, target, "NTS $ch", titleCase(show), url, reply) }
            }
            target.startsWith("mix:") -> {
                val url = target.removePrefix("mix:")
                val cached = mixtapeTitles[url]
                if (cached != null) {
                    main.post { start(ctx, target, cached, "NTS Infinite Mixtapes", url, reply) }
                } else {
                    io.execute {
                        val title = runCatching {
                            val a = get("$API/mixtapes").getJSONArray("results")
                            (0 until a.length()).map { a.getJSONObject(it) }.forEach {
                                mixtapeTitles[it.getString("audio_stream_endpoint")] = it.getString("title")
                            }
                            mixtapeTitles[url]
                        }.getOrNull() ?: "Mixtape"
                        main.post { start(ctx, target, title, "NTS Infinite Mixtapes", url, reply) }
                    }
                }
            }
            else -> reply("MS\tNTS: nieznana pozycja.")
        }
    }

    private val attrs = AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build()
    private var appCtx: Context? = null
    private var lastReply: (String) -> Unit = {}
    private var wake: PowerManager.WakeLock? = null

    private fun start(ctx: Context, id: String, title: String, subtitle: String, url: String, reply: (String) -> Unit) {
        stop(ctx)
        appCtx = ctx.applicationContext
        lastReply = reply
        paused = false
        val am = ctx.getSystemService(AudioManager::class.java)
        val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN).setAudioAttributes(attrs)
            .setOnAudioFocusChangeListener { if (it == AudioManager.AUDIOFOCUS_LOSS) stop(ctx) else if (it < 0) pause() else resume() }.build()
        if (am.requestAudioFocus(req) != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) return reply("MS\tNTS: inny dźwięk blokuje odtwarzanie.")
        focus = req
        current = id to title
        val s = session ?: MediaSession(ctx, "NTS").also { session = it }
        s.setCallback(object : MediaSession.Callback() {
            override fun onPlay() = resume()
            override fun onPause() = pause()
            override fun onStop() = stop(ctx)
        })
        s.setMetadata(MediaMetadata.Builder().putString(MediaMetadata.METADATA_KEY_TITLE, title).putString(MediaMetadata.METADATA_KEY_ARTIST, subtitle).build())
        s.isActive = true
        // Report "playing" right away (not "buffering"): Android sends the
        // remote's play/pause key to the session that played last, so while
        // the stream buffers another app (e.g. YouTube Music) would get it.
        state(PlaybackState.STATE_PLAYING)
        locks(ctx, true)
        val t0 = System.currentTimeMillis()
        var announced = false
        stream = Mp3Stream(url, attrs, onPcm = Sampler::feed, onEvent = { ev ->
            main.post {
                when (ev) {
                    Mp3Stream.Event.PLAYING -> if (!announced) {
                        announced = true
                        LinkService.log("nts: $title ready in ${System.currentTimeMillis() - t0} ms")
                        reply("MS\t$title gra")
                    }
                    Mp3Stream.Event.BUFFERING -> if (announced) LinkService.log("nts: buffering")
                    Mp3Stream.Event.FAILED -> {
                        reply("MS\tNTS: strumień nie odpowiada.")
                        stop(ctx)
                    }
                }
            }
        }).also { it.start() }
        LinkService.log("nts: playing $title")
    }

    private var stream: Mp3Stream? = null

    private fun locks(ctx: Context, on: Boolean) {
        if (on) {
            if (wake == null) wake = ctx.getSystemService(PowerManager::class.java)
                .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "einkcompanion:nts").apply { setReferenceCounted(false) }
            wake?.acquire(6 * 3600_000L)
        } else {
            wake?.takeIf { it.isHeld }?.release()
        }
    }

    private fun state(st: Int) {
        val actions = PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or PlaybackState.ACTION_PLAY_PAUSE or PlaybackState.ACTION_STOP
        session?.setPlaybackState(PlaybackState.Builder().setActions(actions).setState(st, PlaybackState.PLAYBACK_POSITION_UNKNOWN, 1f).build())
    }

    /** Title of the current stream ("" if none), for sample file names. */
    fun title() = current?.second.orEmpty()

    /** Our stream is playing (not paused or stopped): something to sample. */
    fun isPlaying() = stream != null && !paused

    private var paused = false

    private fun pause() {
        paused = true
        appCtx?.let { Sampler.playerStopped(it, lastReply) }
        stream?.pause()
        appCtx?.let { locks(it, false) }
        state(PlaybackState.STATE_PAUSED)
    }

    private fun resume() {
        val ctx = appCtx ?: return
        val s = stream ?: return play(ctx, "", lastReply) // stopped: start the last one again
        paused = false
        locks(ctx, true)
        s.resume()
        state(PlaybackState.STATE_PLAYING)
    }

    /**
     * Stops playback. The session stays active (paused) so the remote keeps
     * showing NTS and its play key starts the last stream again.
     */
    fun stop(ctx: Context) {
        Sampler.playerStopped(ctx, lastReply)
        stream?.release()
        stream = null
        locks(ctx, false)
        focus?.let { ctx.getSystemService(AudioManager::class.java).abandonAudioFocusRequest(it) }
        focus = null
        state(PlaybackState.STATE_PAUSED)
    }
}

package io.github.jrm224.einkcompanion

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.media.MediaMetadata
import android.media.browse.MediaBrowser
import android.media.session.MediaController
import android.media.session.MediaSessionManager
import android.media.session.PlaybackState
import android.os.Handler
import android.os.Looper
import android.view.KeyEvent

/**
 * Media Remote helpers (lines in `handheld_ui::media`):
 * - `MP\t<player>`: start a player (its media session, else a PLAY
 *   media-button broadcast, which resumes the last item); replies `MS\t<msg>`.
 * - `MB\t<player>\t<parent id>`: list a folder of the player's library
 *   (Android Auto's media browser API; "" = top level); replies
 *   `ML\t<player>\t<parent>\t<items>` with items `F|P<title>\u001F<id>`
 *   (F = folder, P = playable), or `MS` if the player refuses.
 * - `MI\t<player>\t<media id>`: play a library item.
 * - Now playing goes out as `MN\t<app>\t<title>\t<artist>\t<1|0 playing>`
 *   whenever it changes (and after the hello).
 *
 * Works with the phone locked; session access comes from the notification
 * listener permission.
 */
object MediaApps {
    private val APPS = mapOf(
        "nts" to ("NTS Radio" to "com.ntslive.ntsradio"),
        "spotify" to ("Spotify" to "com.spotify.music"),
        "libro" to ("Libro.fm" to "fm.libro.librofm"),
    )
    private const val US = '\u001F'
    private val main = Handler(Looper.getMainLooper())

    private fun sessions(ctx: Context): List<MediaController> = try {
        ctx.getSystemService(MediaSessionManager::class.java).getActiveSessions(ComponentName(ctx, WaListener::class.java))
    } catch (e: SecurityException) {
        emptyList() // notification access not granted
    }

    private fun clean(s: CharSequence?) = s?.toString()?.replace(Regex("[\t\n$US]"), " ")?.trim()?.take(60).orEmpty()

    /** Reports whether `pkg` is playing a few seconds after a start request. */
    private fun reportLater(ctx: Context, label: String, pkg: String, reply: (String) -> Unit) = main.postDelayed({
        val playing = sessions(ctx).firstOrNull { it.packageName == pkg }?.playbackState?.state == PlaybackState.STATE_PLAYING
        reply("MS\t" + if (playing) "$label gra" else "$label nie ruszył – otwórz go raz na telefonie")
    }, 4000)

    fun play(ctx: Context, key: String, reply: (String) -> Unit) {
        if (key == "nts") return NtsPlayer.play(ctx, "", reply)
        val (label, pkg) = APPS[key] ?: return reply("MS\tNieznany odtwarzacz.")
        if (ctx.packageManager.getLaunchIntentForPackage(pkg) == null) return reply("MS\t$label nie jest zainstalowany.")
        val session = sessions(ctx).firstOrNull { it.packageName == pkg }
        if (session != null) {
            session.transportControls.play()
        } else {
            for (action in listOf(KeyEvent.ACTION_DOWN, KeyEvent.ACTION_UP)) {
                ctx.sendBroadcast(Intent(Intent.ACTION_MEDIA_BUTTON).setPackage(pkg).putExtra(Intent.EXTRA_KEY_EVENT, KeyEvent(action, KeyEvent.KEYCODE_MEDIA_PLAY)))
            }
        }
        LinkService.log("media: start $label (${if (session != null) "session" else "media button"})")
        reportLater(ctx, label, pkg, reply)
    }

    // --- Library -------------------------------------------------------------

    private val browsers = HashMap<String, MediaBrowser>()

    /** Connects (or reuses a connection) to the player's media browser service (on the main thread). */
    private fun withBrowser(ctx: Context, key: String, reply: (String) -> Unit, use: (MediaBrowser) -> Unit) {
        if (Looper.myLooper() != Looper.getMainLooper()) return main.post { withBrowser(ctx, key, reply, use) }.let {}
        val (label, pkg) = APPS[key] ?: return reply("MS\tNieznany odtwarzacz.")
        browsers[key]?.takeIf { it.isConnected }?.let { return use(it) }
        val svc = ctx.packageManager.queryIntentServices(Intent("android.media.browse.MediaBrowserService").setPackage(pkg), 0).firstOrNull()?.serviceInfo
            ?: return reply("MS\t$label nie udostępnia biblioteki.")
        var done = false
        lateinit var browser: MediaBrowser
        browser = MediaBrowser(ctx, ComponentName(svc.packageName, svc.name), object : MediaBrowser.ConnectionCallback() {
            override fun onConnected() {
                done = true
                browsers[key] = browser
                use(browser)
            }
            override fun onConnectionFailed() {
                done = true
                LinkService.log("media: $label refused the library connection")
                reply("MS\t$label nie pozwala przeglądać biblioteki.")
            }
        }, null)
        browser.connect()
        main.postDelayed({ if (!done) { browser.disconnect(); reply("MS\t$label: biblioteka nie odpowiada.") } }, 8000)
    }

    fun browse(ctx: Context, key: String, parent: String, reply: (String) -> Unit) {
        if (key == "nts") NtsPlayer.browse(key, parent, reply) else browseApp(ctx, key, parent, reply)
    }

    private fun browseApp(ctx: Context, key: String, parent: String, reply: (String) -> Unit) = withBrowser(ctx, key, reply) { b ->
        val id = parent.ifEmpty { b.root }
        b.subscribe(id, object : MediaBrowser.SubscriptionCallback() {
            override fun onChildrenLoaded(parentId: String, children: MutableList<MediaBrowser.MediaItem>) {
                b.unsubscribe(parentId)
                val items = children.take(40).joinToString("\t") { (if (it.isBrowsable) "F" else "P") + clean(it.description.title) + US + it.mediaId }
                LinkService.log("media: ${children.size} item(s) in ${APPS[key]?.first} / ${parentId.take(30)}")
                reply("ML\t$key\t$parent\t$items")
            }
            override fun onError(parentId: String) = reply("MS\tNie udało się otworzyć folderu.")
        })
    }

    fun playItem(ctx: Context, key: String, mediaId: String, reply: (String) -> Unit) {
        if (key == "nts") NtsPlayer.play(ctx, mediaId, reply) else playAppItem(ctx, key, mediaId, reply)
    }

    private fun playAppItem(ctx: Context, key: String, mediaId: String, reply: (String) -> Unit) = withBrowser(ctx, key, reply) { b ->
        MediaController(ctx, b.sessionToken).transportControls.playFromMediaId(mediaId, null)
        val (label, pkg) = APPS.getValue(key)
        reportLater(ctx, label, pkg, reply)
    }

    // --- Now playing -----------------------------------------------------------

    /** All active sessions, each with a callback; the shown one is [current]. */
    private val followed = HashMap<android.media.session.MediaSession.Token, Pair<MediaController, MediaController.Callback>>()
    /** Package that most recently started playing (Android routes the remote's keys to it). */
    private var lastPlaying: String? = null
    @Volatile private var lastLine: String? = null
    private var ctxPackage = ""

    /**
     * The session to show: the one playing now, else the one that played
     * last (remembered across restarts), else the system's top session.
     * Not just "the first": a paused app that wasn't used for days (e.g.
     * Spotify) keeps an active session too.
     */
    private fun current(): MediaController? {
        val all = order.mapNotNull { followed[it]?.first }
        return all.firstOrNull { it.playbackState?.state == PlaybackState.STATE_PLAYING && it.packageName == lastPlaying }
            ?: all.firstOrNull { it.playbackState?.state == PlaybackState.STATE_PLAYING }
            ?: all.firstOrNull { it.packageName == lastPlaying }
            ?: all.firstOrNull()
    }

    /** Active sessions in the system's priority order. */
    private var order: List<android.media.session.MediaSession.Token> = emptyList()
    private var prefs: android.content.SharedPreferences? = null

    private fun played(pkg: String) {
        if (pkg == lastPlaying) return
        lastPlaying = pkg
        prefs?.edit()?.putString("last_playing", pkg)?.apply()
    }

    /** Follows every active media session (call once, from the link service). */
    private var watching = false

    fun watch(ctx: Context) {
        if (watching) return // once per process: the listener outlives the service
        ctxPackage = ctx.packageName
        prefs = ctx.getSharedPreferences("media", Context.MODE_PRIVATE).also { lastPlaying = it.getString("last_playing", null) }
        val msm = ctx.getSystemService(MediaSessionManager::class.java)
        val sync = { list: List<MediaController>? ->
            val now = list.orEmpty().associateBy { it.sessionToken }
            order = list.orEmpty().map { it.sessionToken }
            (followed.keys - now.keys).forEach { t -> followed.remove(t)?.let { (c, cb) -> c.unregisterCallback(cb) } }
            for ((t, c) in now) {
                if (t in followed) continue
                val cb = object : MediaController.Callback() {
                    override fun onMetadataChanged(metadata: MediaMetadata?) = publish()
                    override fun onPlaybackStateChanged(state: PlaybackState?) {
                        if (state?.state == PlaybackState.STATE_PLAYING) played(c.packageName)
                        publish()
                    }
                    override fun onSessionDestroyed() = publish()
                }
                c.registerCallback(cb, main)
                followed[t] = c to cb
                if (c.playbackState?.state == PlaybackState.STATE_PLAYING) played(c.packageName)
            }
            publish()
        }
        try {
            msm.addOnActiveSessionsChangedListener({ sync(it) }, ComponentName(ctx, WaListener::class.java), main)
            sync(sessions(ctx))
            watching = true
        } catch (e: SecurityException) {
            LinkService.log("media: no session access (notification listener off)")
        }
    }

    private fun publish() {
        val c = current()
        val app = c?.packageName?.let { pkg -> if (pkg == ctxPackage) "NTS" else APPS.values.firstOrNull { it.second == pkg }?.first ?: pkg.substringAfterLast('.') }.orEmpty()
        val m = c?.metadata
        val title = clean(m?.getString(MediaMetadata.METADATA_KEY_TITLE) ?: m?.description?.title)
        val artist = clean(m?.getString(MediaMetadata.METADATA_KEY_ARTIST) ?: m?.getString(MediaMetadata.METADATA_KEY_ALBUM) ?: m?.description?.subtitle)
        val playing = if (c?.playbackState?.state == PlaybackState.STATE_PLAYING) 1 else 0
        val line = "MN\t$app\t$title\t$artist\t$playing"
        if (line == lastLine) return
        lastLine = line
        LinkService.log("media: now ${line.removePrefix("MN\t").replace('\t', '|').take(70)}")
        LinkService.sendIfConnected(line)
    }

    /** After the handheld's hello. */
    fun hello(send: (String) -> Unit) {
        lastLine?.let(send)
    }
}

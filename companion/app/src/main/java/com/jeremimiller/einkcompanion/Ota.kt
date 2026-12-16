package com.jeremimiller.einkcompanion

import android.content.Context
import android.net.Uri
import android.util.Log
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * GitHub Releases -> BLE OTA updater for the ESP32-S3 handheld.
 *
 * Protocol:
 * - Phone -> Handheld (`LINK_RX`): `OB\t<size>\t<sha256_hex>\t<label>`, `OE`, `OC`
 * - Phone -> Handheld (`LINK_OTA`): `[offset: u32 LE | payload...]` in 16 KB windows
 * - Handheld -> Phone (`LINK_TX`): `OV\t<build_unix>\t<slot>`, `OA\t<offset>`, `OD\tok`, `OF\t<err>`
 */
object Ota {
    private const val TAG = "EInkOta"
    private const val WINDOW_BYTES = 16 * 1024
    private const val UA = "EInkCompanionOta/1.0"

    private val exec = Executors.newSingleThreadExecutor()
    private val running = AtomicBoolean(false)

    @Volatile var status: String = "Gotowy"
        private set
    @Volatile var deviceBuildUnix: Long = 0
        private set
    @Volatile var deviceSlot: String = ""
        private set

    // Handshake / windowed-ACK synchronization with the BLE callback thread.
    private val ackLock = Any()
    private val ackOffset = AtomicInteger(-1)
    @Volatile private var ackSignalGen = 0
    @Volatile private var doneOk = false
    @Volatile private var failMsg: String? = null
    @Volatile private var doneLatch: CountDownLatch? = null

    fun isRunning(): Boolean = running.get()

    fun deviceInfo(): String {
        if (deviceBuildUnix == 0L && deviceSlot.isEmpty()) return "nieznana (połącz E-Ink)"
        val dt = SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.ROOT).format(Date(deviceBuildUnix * 1000L))
        return if (deviceSlot.isNotEmpty()) "$deviceSlot · $dt" else dt
    }

    /** Called by LinkService on `OV`, `OA`, `OD`, `OF` lines from the handheld. */
    fun onLine(line: String): Boolean {
        val p = line.split('\t')
        when (p[0]) {
            "OV" -> {
                deviceBuildUnix = p.getOrNull(1)?.toLongOrNull() ?: 0L
                deviceSlot = p.getOrNull(2).orEmpty()
                LinkService.log("ota: handheld $deviceSlot build=$deviceBuildUnix")
                return true
            }
            "OA" -> {
                val off = p.getOrNull(1)?.toIntOrNull() ?: return true
                synchronized(ackLock) {
                    ackOffset.set(off)
                    ackSignalGen++
                    (ackLock as Object).notifyAll()
                }
                return true
            }
            "OD" -> {
                doneOk = true
                doneLatch?.countDown()
                synchronized(ackLock) { (ackLock as Object).notifyAll() }
                return true
            }
            "OF" -> {
                failMsg = p.getOrNull(1)?.ifBlank { "błąd OTA" } ?: "błąd OTA"
                doneLatch?.countDown()
                synchronized(ackLock) { (ackLock as Object).notifyAll() }
                return true
            }
            else -> return false
        }
    }

    fun onDisconnect() {
        if (running.get()) {
            failMsg = "rozłączono BLE"
            doneLatch?.countDown()
            synchronized(ackLock) { (ackLock as Object).notifyAll() }
        }
    }

    fun cancel() {
        if (!running.get()) return
        failMsg = "anulowano"
        LinkService.clearOtaQueue()
        LinkService.sendIfConnected("OC")
        doneLatch?.countDown()
        synchronized(ackLock) { (ackLock as Object).notifyAll() }
    }

    /** Downloads latest release `.bin` from GitHub and flashes the connected handheld over BLE. */
    fun updateFromGithub(ctx: Context) {
        if (!running.compareAndSet(false, true)) return
        val appCtx = ctx.applicationContext
        exec.execute {
            try {
                val repo = Store.githubRepo(appCtx).trim()
                if (repo.isEmpty()) {
                    status = "Ustaw repozytorium GitHub (owner/repo)"
                    return@execute
                }
                if (!LinkService.hasOtaChannel()) {
                    status = "Brak połączenia z E-Ink (lub stara wersja bez OTA)"
                    return@execute
                }
                val token = Store.githubToken(appCtx).orEmpty().trim()
                val (label, bytes) = if (repo.startsWith("http://") || repo.startsWith("https://")) {
                    setStatus("Pobieram obraz z URL…")
                    val data = downloadBytes(repo, token, octetStream = false)
                        ?: throw IllegalStateException("Nie udało się pobrać pliku z URL")
                    "URL" to data
                } else {
                    fetchLatestGithubRelease(repo, token)
                }
                streamImage(label, bytes)
            } catch (e: Exception) {
                Log.w(TAG, "GitHub OTA failed", e)
                setStatus("Błąd: ${e.message}")
            } finally {
                running.set(false)
            }
        }
    }

    /** Flashes a local `.bin` picked from Android storage (fallback for offline testing). */
    fun updateFromUri(ctx: Context, uri: Uri, label: String = "lokalny.bin") {
        if (!running.compareAndSet(false, true)) return
        val appCtx = ctx.applicationContext
        exec.execute {
            try {
                if (!LinkService.hasOtaChannel()) {
                    status = "Brak połączenia z E-Ink (lub stara wersja bez OTA)"
                    return@execute
                }
                setStatus("Czytam $label…")
                val bytes = appCtx.contentResolver.openInputStream(uri)?.use { it.readBytes() }
                    ?: throw IllegalStateException("Nie można otworzyć pliku")
                streamImage(label, bytes)
            } catch (e: Exception) {
                Log.w(TAG, "Local OTA failed", e)
                setStatus("Błąd: ${e.message}")
            } finally {
                running.set(false)
            }
        }
    }

    private fun fetchLatestGithubRelease(repo: String, token: String): Pair<String, ByteArray> {
        val cleanRepo = repo.removePrefix("https://github.com/").removePrefix("github.com/").trim('/')
        setStatus("Sprawdzam GitHub ($cleanRepo)…")
        val apiUrl = "https://api.github.com/repos/$cleanRepo/releases/latest"
        val jsonText = httpGetString(apiUrl, token)
            ?: throw IllegalStateException("Brak wydania lub błąd GitHub API ($cleanRepo)")
        val root = JSONObject(jsonText)
        val tag = root.optString("tag_name", "latest").ifBlank { "latest" }
        val assets = root.optJSONArray("assets")
            ?: throw IllegalStateException("Wydanie $tag nie zawiera plików")

        // Prefer `handheld.bin`, otherwise the first `*.bin` asset.
        var chosenName = ""
        var assetApiUrl = ""
        var browserUrl = ""
        for (i in 0 until assets.length()) {
            val a = assets.optJSONObject(i) ?: continue
            val name = a.optString("name", "")
            if (!name.endsWith(".bin", ignoreCase = true)) continue
            if (chosenName.isEmpty() || name.equals("handheld.bin", ignoreCase = true)) {
                chosenName = name
                assetApiUrl = a.optString("url", "")
                browserUrl = a.optString("browser_download_url", "")
            }
        }
        if (chosenName.isEmpty()) {
            throw IllegalStateException("Wydanie $tag nie ma pliku .bin")
        }

        setStatus("Pobieram $tag ($chosenName)…")
        // Private repos require fetching the API `url` with `Accept: application/octet-stream` + Bearer token.
        val bytes = if (token.isNotEmpty() && assetApiUrl.isNotEmpty()) {
            downloadBytes(assetApiUrl, token, octetStream = true)
        } else {
            downloadBytes(browserUrl, token, octetStream = false)
        } ?: throw IllegalStateException("Nie udało się pobrać $chosenName")

        return tag to bytes
    }

    private fun streamImage(label: String, bytes: ByteArray) {
        if (bytes.size < 64 * 1024 || (bytes[0].toInt() and 0xFF) != 0xE9) {
            throw IllegalStateException("Nieprawidłowy obraz ESP32 (.bin musi zaczynać się od 0xE9)")
        }
        val shaHex = sha256Hex(bytes)
        val total = bytes.size

        // Reset sync state.
        doneOk = false
        failMsg = null
        doneLatch = CountDownLatch(1)
        synchronized(ackLock) {
            ackOffset.set(-1)
            ackSignalGen++
        }
        LinkService.clearOtaQueue()

        setStatus("Start OTA $label (${total / 1024} KB)…")
        val cleanLabel = label.replace('\t', ' ').replace('\n', ' ').take(24)
        if (!LinkService.sendIfConnected("OB\t$total\t$shaHex\t$cleanLabel")) {
            throw IllegalStateException("Utracono połączenie z E-Ink")
        }

        // Wait for `OA\t0` (device opened the inactive OTA partition).
        if (!waitForAck(minOffset = 0, timeoutMs = 10_000L)) {
            throw IllegalStateException(failMsg ?: "E-Ink nie odpowiedział na OB")
        }

        val started = System.currentTimeMillis()
        var offset = 0
        var lastPct = -1

        while (offset < total) {
            failMsg?.let { throw IllegalStateException(it) }
            val chunkSize = LinkService.otaMtuPayload()
            val windowEnd = minOf(total, offset + WINDOW_BYTES)
            val genBefore = synchronized(ackLock) { ackSignalGen }

            var pos = offset
            while (pos < windowEnd) {
                failMsg?.let { throw IllegalStateException(it) }
                val len = minOf(chunkSize, windowEnd - pos)
                val pkt = ByteArray(4 + len)
                pkt[0] = (pos and 0xFF).toByte()
                pkt[1] = ((pos ushr 8) and 0xFF).toByte()
                pkt[2] = ((pos ushr 16) and 0xFF).toByte()
                pkt[3] = ((pos ushr 24) and 0xFF).toByte()
                System.arraycopy(bytes, pos, pkt, 4, len)
                LinkService.sendOtaChunk(pkt)
                pos += len
            }

            // Wait for the handheld to ACK the end of this window (or report a gap to rewind to).
            val nextOff = waitForWindowAck(windowEnd, genBefore, timeoutMs = 6_000L)
            if (nextOff < 0) {
                throw IllegalStateException(failMsg ?: "Timeout transferu przy ${offset / 1024} KB")
            }
            if (nextOff < windowEnd) {
                // Packet dropped in flight: clear any stale queued chunks and rewind cleanly!
                LinkService.clearOtaQueue()
                LinkService.log("ota: rewind ${windowEnd / 1024} -> ${nextOff / 1024} KB")
            }
            offset = nextOff

            val pct = (offset * 100L / total).toInt().coerceIn(0, 100)
            if (pct != lastPct) {
                lastPct = pct
                val elapsedS = ((System.currentTimeMillis() - started).coerceAtLeast(1)) / 1000.0
                val kbps = ((offset / 1024.0) / elapsedS).toInt()
                status = "Wgrywam $label: $pct% ($kbps KB/s)"
            }
        }

        setStatus("Weryfikuję SHA-256 i restartuję…")
        if (!LinkService.sendIfConnected("OE")) {
            throw IllegalStateException("Utracono połączenie przed OE")
        }
        val finished = doneLatch?.await(15, TimeUnit.SECONDS) == true
        if (!finished || !doneOk) {
            throw IllegalStateException(failMsg ?: "Brak potwierdzenia restartu")
        }
        val elapsedS = ((System.currentTimeMillis() - started).coerceAtLeast(1)) / 1000.0
        setStatus("Zaktualizowano do $label w ${elapsedS.toInt()} s!")
    }

    private fun waitForAck(minOffset: Int, timeoutMs: Long): Boolean {
        val deadline = System.currentTimeMillis() + timeoutMs
        synchronized(ackLock) {
            while (ackOffset.get() < minOffset && failMsg == null) {
                val left = deadline - System.currentTimeMillis()
                if (left <= 0) return false
                (ackLock as Object).wait(left)
            }
            return failMsg == null && ackOffset.get() >= minOffset
        }
    }

    private fun waitForWindowAck(target: Int, genBefore: Int, timeoutMs: Long): Int {
        val deadline = System.currentTimeMillis() + timeoutMs
        synchronized(ackLock) {
            while (failMsg == null) {
                val cur = ackOffset.get()
                if (cur >= target) return cur
                // If the handheld explicitly sent an out-of-order rewind ACK (`ackSignalGen` bumped),
                // wait briefly (~120 ms) for any in-flight chunks, then rewind immediately.
                if (ackSignalGen != genBefore && cur < target) {
                    (ackLock as Object).wait(120)
                    return ackOffset.get()
                }
                val left = deadline - System.currentTimeMillis()
                if (left <= 0) return -1
                (ackLock as Object).wait(minOf(left, 250))
            }
            return -1
        }
    }

    private fun setStatus(msg: String) {
        status = msg
        LinkService.log("ota: $msg")
    }

    private fun httpGetString(url: String, token: String): String? {
        var conn: HttpURLConnection? = null
        return try {
            conn = (URL(url).openConnection() as HttpURLConnection).apply {
                connectTimeout = 10_000
                readTimeout = 15_000
                setRequestProperty("User-Agent", UA)
                setRequestProperty("Accept", "application/vnd.github+json")
                if (token.isNotEmpty()) setRequestProperty("Authorization", "Bearer $token")
            }
            if (conn.responseCode !in 200..299) {
                LinkService.log("ota: HTTP ${conn.responseCode} from $url")
                return null
            }
            conn.inputStream.bufferedReader().use { it.readText() }
        } finally {
            conn?.disconnect()
        }
    }

    private fun downloadBytes(url: String, token: String, octetStream: Boolean): ByteArray? {
        var current = url
        var redirects = 0
        while (redirects++ < 5) {
            var conn: HttpURLConnection? = null
            try {
                conn = (URL(current).openConnection() as HttpURLConnection).apply {
                    instanceFollowRedirects = false
                    connectTimeout = 15_000
                    readTimeout = 60_000
                    setRequestProperty("User-Agent", UA)
                    if (octetStream) setRequestProperty("Accept", "application/octet-stream")
                    // Only attach GitHub token to github.com / api.github.com (never to S3 redirect targets!).
                    if (token.isNotEmpty() && (current.startsWith("https://api.github.com/") || current.startsWith("https://github.com/"))) {
                        setRequestProperty("Authorization", "Bearer $token")
                    }
                }
                val code = conn.responseCode
                if (code in 300..399) {
                    val loc = conn.getHeaderField("Location") ?: return null
                    current = loc
                    continue
                }
                if (code !in 200..299) {
                    LinkService.log("ota: download HTTP $code")
                    return null
                }
                val out = ByteArrayOutputStream(2_500_000)
                conn.inputStream.use { it.copyTo(out) }
                return out.toByteArray()
            } finally {
                conn?.disconnect()
            }
        }
        return null
    }

    private fun sha256Hex(bytes: ByteArray): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
        return digest.joinToString("") { "%02x".format(it) }
    }
}

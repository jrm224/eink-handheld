package io.github.jrm224.einkcompanion

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import android.widget.Toast
import androidx.core.content.FileProvider
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Self-updater for the Android companion APK via GitHub Releases
 * (reads the same `owner/repo` setting as [Ota], looking for `eink-companion.apk`).
 */
object AppUpdater {
    private const val TAG = "EInkAppUpdater"
    private const val UA = "EInkCompanionUpdater/1.0"

    private val exec = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private val busy = AtomicBoolean(false)

    @Volatile var status: String = ""
        private set
    @Volatile var availableTag: String? = null
        private set

    fun isBusy(): Boolean = busy.get()

    fun installedVersion(ctx: Context): String =
        runCatching { ctx.packageManager.getPackageInfo(ctx.packageName, 0).versionName.orEmpty() }
            .getOrDefault("?")

    private data class ApkRelease(
        val tag: String,
        val assetName: String,
        val assetApiUrl: String,
        val browserUrl: String,
    )

    /** Quietly checks whether a newer companion APK exists on GitHub (updates [availableTag] only). */
    fun checkQuietly(ctx: Context) {
        if (!busy.compareAndSet(false, true)) return
        val appCtx = ctx.applicationContext
        exec.execute {
            try {
                val repo = Store.githubRepo(appCtx).trim()
                if (repo.isEmpty() || repo.startsWith("http://") || repo.startsWith("https://")) return@execute
                val token = Store.githubToken(appCtx).orEmpty().trim()
                val rel = fetchLatestApk(repo, token) ?: return@execute
                availableTag = if (isNewer(rel.tag, installedVersion(appCtx))) rel.tag else null
            } catch (e: Exception) {
                Log.d(TAG, "quiet APK check skipped: ${e.message}")
            } finally {
                busy.set(false)
            }
        }
    }

    /** Checks GitHub Releases, downloads `eink-companion.apk` if newer, and opens Android's installer prompt. */
    fun updateNow(activity: Activity) {
        if (!busy.compareAndSet(false, true)) return
        val appCtx = activity.applicationContext
        exec.execute {
            try {
                val repo = Store.githubRepo(appCtx).trim()
                if (repo.isEmpty() || repo.startsWith("http://") || repo.startsWith("https://")) {
                    setStatus("Ustaw repozytorium GitHub (owner/repo)")
                    return@execute
                }
                val token = Store.githubToken(appCtx).orEmpty().trim()
                setStatus("Sprawdzam aktualizację aplikacji…")
                val rel = fetchLatestApk(repo, token)
                    ?: throw IllegalStateException("Brak pliku .apk w najnowszym wydaniu GitHub")

                val current = installedVersion(appCtx)
                if (!isNewer(rel.tag, current)) {
                    availableTag = null
                    setStatus("Aplikacja aktualna ($current)")
                    return@execute
                }
                availableTag = rel.tag

                // Ensure the user granted "Install unknown apps" for this app before launching installer.
                if (!appCtx.packageManager.canRequestPackageInstalls()) {
                    setStatus("Zezwól na instalację aplikacji z E-Ink Companion, potem kliknij ponownie")
                    main.post {
                        Toast.makeText(
                            activity,
                            "Włącz „Zezwalaj z tego źródła”, a potem wróć i kliknij aktualizację ponownie",
                            Toast.LENGTH_LONG,
                        ).show()
                        runCatching {
                            activity.startActivity(
                                Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${appCtx.packageName}"))
                            )
                        }
                    }
                    return@execute
                }

                val dir = File(appCtx.cacheDir, "apk_updates").apply { mkdirs() }
                val outFile = File(dir, "eink-companion.apk")
                setStatus("Pobieram aplikację ${rel.tag}…")
                val ok = if (token.isNotEmpty() && rel.assetApiUrl.isNotEmpty()) {
                    downloadToFile(rel.assetApiUrl, token, octetStream = true, outFile)
                } else {
                    downloadToFile(rel.browserUrl, token, octetStream = false, outFile)
                }
                if (!ok || outFile.length() < 100_000) {
                    throw IllegalStateException("Nie udało się pobrać ${rel.assetName}")
                }

                setStatus("Otwieram instalator (${rel.tag})…")
                val uri = FileProvider.getUriForFile(appCtx, "${appCtx.packageName}.fileprovider", outFile)
                val install = Intent(Intent.ACTION_VIEW).apply {
                    setDataAndType(uri, "application/vnd.android.package-archive")
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                main.post {
                    runCatching { activity.startActivity(install) }
                        .onFailure { setStatus("Błąd instalatora: ${it.message}") }
                }
            } catch (e: Exception) {
                Log.w(TAG, "APK update failed", e)
                setStatus("Błąd APK: ${e.message}")
            } finally {
                busy.set(false)
            }
        }
    }

    private fun isNewer(releaseTag: String, installed: String): Boolean {
        val r = parseVer(releaseTag)
        val c = parseVer(installed)
        if (r != null && c != null) {
            for (i in 0 until maxOf(r.size, c.size)) {
                val rv = r.getOrElse(i) { 0 }
                val cv = c.getOrElse(i) { 0 }
                if (rv != cv) return rv > cv
            }
            // Same numeric version: a release tag beats a `-dev` local build.
            return installed.contains("dev", ignoreCase = true)
        }
        return releaseTag.trim().removePrefix("v") != installed.trim().removePrefix("v")
    }

    private fun parseVer(s: String): List<Int>? {
        val clean = s.trim().removePrefix("v").removePrefix("V").substringBefore('-')
        val parts = clean.split('.').mapNotNull { it.toIntOrNull() }
        return parts.takeIf { it.isNotEmpty() }
    }

    private fun fetchLatestApk(repo: String, token: String): ApkRelease? {
        val cleanRepo = repo.removePrefix("https://github.com/").removePrefix("github.com/").trim('/')
        val apiUrl = "https://api.github.com/repos/$cleanRepo/releases/latest"
        var conn: HttpURLConnection? = null
        val jsonText = try {
            conn = (URL(apiUrl).openConnection() as HttpURLConnection).apply {
                connectTimeout = 10_000
                readTimeout = 15_000
                setRequestProperty("User-Agent", UA)
                setRequestProperty("Accept", "application/vnd.github+json")
                if (token.isNotEmpty()) setRequestProperty("Authorization", "Bearer $token")
            }
            if (conn.responseCode !in 200..299) return null
            conn.inputStream.bufferedReader().use { it.readText() }
        } finally {
            conn?.disconnect()
        }
        val root = JSONObject(jsonText)
        val tag = root.optString("tag_name", "").ifBlank { return null }
        val assets = root.optJSONArray("assets") ?: return null
        var chosenName = ""
        var assetApiUrl = ""
        var browserUrl = ""
        for (i in 0 until assets.length()) {
            val a = assets.optJSONObject(i) ?: continue
            val name = a.optString("name", "")
            if (!name.endsWith(".apk", ignoreCase = true)) continue
            if (chosenName.isEmpty() || name.equals("eink-companion.apk", ignoreCase = true)) {
                chosenName = name
                assetApiUrl = a.optString("url", "")
                browserUrl = a.optString("browser_download_url", "")
            }
        }
        if (chosenName.isEmpty()) return null
        return ApkRelease(tag, chosenName, assetApiUrl, browserUrl)
    }

    private fun downloadToFile(url: String, token: String, octetStream: Boolean, dest: File): Boolean {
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
                    if (token.isNotEmpty() && (current.startsWith("https://api.github.com/") || current.startsWith("https://github.com/"))) {
                        setRequestProperty("Authorization", "Bearer $token")
                    }
                }
                val code = conn.responseCode
                if (code in 300..399) {
                    current = conn.getHeaderField("Location") ?: return false
                    continue
                }
                if (code !in 200..299) return false
                val total = conn.contentLengthLong
                conn.inputStream.use { input ->
                    FileOutputStream(dest).use { out ->
                        val buf = ByteArray(16 * 1024)
                        var copied = 0L
                        var lastPct = -1
                        while (true) {
                            val n = input.read(buf)
                            if (n <= 0) break
                            out.write(buf, 0, n)
                            copied += n
                            if (total > 0) {
                                val pct = ((copied * 100L) / total).toInt().coerceIn(0, 100)
                                if (pct != lastPct && pct % 5 == 0) {
                                    lastPct = pct
                                    status = "Pobieram aplikację: $pct%"
                                }
                            }
                        }
                    }
                }
                return true
            } finally {
                conn?.disconnect()
            }
        }
        return false
    }

    private fun setStatus(msg: String) {
        status = msg
        LinkService.log("apk: $msg")
    }
}

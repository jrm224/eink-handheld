package io.github.jrm224.einkcompanion

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.location.Location
import android.location.LocationManager
import android.os.Build
import android.util.Base64
import android.util.Log
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import kotlin.math.PI
import kotlin.math.asinh
import kotlin.math.atan2
import kotlin.math.cos
import kotlin.math.floor
import kotlin.math.roundToInt
import kotlin.math.sin
import kotlin.math.sqrt
import kotlin.math.tan

/**
 * Real-time Flight Radar backend for the handheld (`FW` / `FR` -> `FM` / `FL` / `FT` / `FE`).
 *
 * - Basemap: Esri World Light Gray Base tiles cropped to 200x144 around the phone's location,
 *   converted to a clean 1-bit monochrome bitmap and PackBits-RLE + Base64 encoded (`FM`).
 * - Live flights: `opendata.adsb.fi` with automatic fallback to `api.adsb.lol`, projected onto
 *   the exact same Mercator pixel frame (`FL`), polled every 15 s only while the handheld's
 *   Radar screen is open.
 * - Routes: async `hexdb.io` IATA callsign lookup (`FT`), cached in memory.
 */
object Flights {
    private const val TAG = "EInkFlights"
    private const val MAP_W = 200
    private const val MAP_H = 144
    private const val MAX_AIRCRAFT = 16
    private const val POLL_SECONDS = 15L
    private const val UA = "EInkHandheldFlightRadar/1.0"
    private const val NL = '\u001F'

    private val scheduler = Executors.newSingleThreadScheduledExecutor()
    private val routeExec = Executors.newSingleThreadExecutor()

    private val lock = Any()
    private var pollTask: ScheduledFuture<*>? = null
    @Volatile private var activeZoom = 10
    @Volatile private var watching = false
    @Volatile private var sendMapNext = true

    // Cached basemap so 15 s flight refreshes don't re-download or re-send tiles.
    private var cachedMapZoom = -1
    private var cachedMapLat = Double.NaN
    private var cachedMapLon = Double.NaN
    private var cachedMapLine: String? = null

    // Callsign -> "WAW-LHR" (or "" when already checked and not found).
    private val routeCache = ConcurrentHashMap<String, String>()

    fun watch(ctx: Context, zoom: Int, on: Boolean, reply: (String) -> Unit) {
        synchronized(lock) {
            pollTask?.cancel(false)
            pollTask = null
            if (!on) {
                watching = false
                return
            }
            val z = zoom.coerceIn(7, 12)
            activeZoom = z
            watching = true
            sendMapNext = true
            val appCtx = ctx.applicationContext
            pollTask = scheduler.scheduleWithFixedDelay(
                { runCatching { pollOnce(appCtx, z, reply) }.onFailure { Log.w(TAG, "poll failed", it) } },
                0L,
                POLL_SECONDS,
                TimeUnit.SECONDS,
            )
        }
    }

    fun stop() {
        synchronized(lock) {
            watching = false
            pollTask?.cancel(false)
            pollTask = null
        }
    }

    fun route(callsign: String, reply: (String) -> Unit) {
        val cs = callsign.trim().uppercase()
        if (cs.length < 3) return
        routeCache[cs]?.let { cached ->
            if (cached.isNotEmpty()) reply("FT\t$cs\t$cached")
            return
        }
        routeExec.execute {
            val r = fetchRoute(cs)
            routeCache[cs] = r
            if (r.isNotEmpty()) reply("FT\t$cs\t$r")
        }
    }

    private fun pollOnce(ctx: Context, zoom: Int, reply: (String) -> Unit) {
        if (!watching || zoom != activeZoom) return
        val (loc, err) = resolveLocation(ctx)
        if (loc == null) {
            reply("FE\t${err ?: "Brak lokalizacji na telefonie."}")
            return
        }
        val (lat, lon) = loc
        val vp = Viewport.create(lat, lon, zoom)

        // 1. Send basemap when needed (first tick, zoom change, or moved > 250 m).
        val moved = cachedMapZoom != zoom ||
            cachedMapLine == null ||
            haversineKm(lat, lon, cachedMapLat, cachedMapLon) > 0.25
        if (moved || sendMapNext) {
            val line = if (!moved && cachedMapLine != null) {
                cachedMapLine
            } else {
                buildMapLine(vp)?.also {
                    cachedMapZoom = zoom
                    cachedMapLat = lat
                    cachedMapLon = lon
                    cachedMapLine = it
                }
            }
            if (line != null && watching && zoom == activeZoom) {
                reply(line)
                sendMapNext = false
            }
        }

        // 2. Fetch live flights and project into exact viewport pixels.
        val flights = fetchAircraft(lat, lon, vp.queryNm)
        if (flights == null) {
            reply("FE\tBłąd pobierania lotów (brak sieci?).")
            return
        }
        if (!watching || zoom != activeZoom) return

        val visible = mutableListOf<ProjectedPlane>()
        for (ac in flights) {
            val (px, py) = vp.project(ac.lat, ac.lon)
            if (px < 0 || px >= MAP_W || py < 0 || py >= MAP_H) continue
            val distKm = haversineKm(lat, lon, ac.lat, ac.lon)
            val brg = bearingDeg(lat, lon, ac.lat, ac.lon)
            visible += ProjectedPlane(ac, px, py, (distKm * 10.0).roundToInt().coerceIn(0, 65000), brg)
        }
        visible.sortBy { it.distKm10 }
        val top = visible.take(MAX_AIRCRAFT)

        val sb = StringBuilder()
        sb.append("FL\t").append(zoom).append('\t').append(vp.radiusKm).append('\t')
        for (p in top) {
            val ac = p.ac
            val route = routeCache[ac.callsign].orEmpty()
            sb.append('\t')
                .append(cleanField(ac.callsign)).append(NL)
                .append(cleanField(ac.reg)).append(NL)
                .append(cleanField(ac.type)).append(NL)
                .append(cleanField(ac.desc)).append(NL)
                .append(cleanField(route)).append(NL)
                .append(p.x).append(NL)
                .append(p.y).append(NL)
                .append(ac.track).append(NL)
                .append(ac.altFt).append(NL)
                .append(ac.gsKt).append(NL)
                .append(ac.vrateFpm).append(NL)
                .append(p.distKm10).append(NL)
                .append(p.bearing)
        }
        reply(sb.toString())

        // 3. Quietly prefetch routes for top 3 uncached commercial callsigns.
        var queued = 0
        for (p in top) {
            val cs = p.ac.callsign
            if (cs.length >= 4 && cs[0].isLetter() && cs[1].isLetter() && cs[2].isLetter() && !routeCache.containsKey(cs)) {
                route(cs, reply)
                if (++queued >= 3) break
            }
        }
    }

    // --- Location ----------------------------------------------------------

    /** Warms up location cache from a foreground Activity (e.g. MainActivity.onResume). */
    @SuppressLint("MissingPermission")
    fun warmUpLocation(ctx: Context) {
        val appCtx = ctx.applicationContext
        val hasFine = appCtx.checkSelfPermission(Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED
        val hasCoarse = appCtx.checkSelfPermission(Manifest.permission.ACCESS_COARSE_LOCATION) == PackageManager.PERMISSION_GRANTED
        if (!hasFine && !hasCoarse) return
        val lm = appCtx.getSystemService(LocationManager::class.java) ?: return
        val providers = buildList {
            if (Build.VERSION.SDK_INT >= 31 && lm.allProviders.contains(LocationManager.FUSED_PROVIDER)) add(LocationManager.FUSED_PROVIDER)
            if (lm.allProviders.contains(LocationManager.NETWORK_PROVIDER)) add(LocationManager.NETWORK_PROVIDER)
            if (lm.allProviders.contains(LocationManager.GPS_PROVIDER)) add(LocationManager.GPS_PROVIDER)
            if (lm.allProviders.contains(LocationManager.PASSIVE_PROVIDER)) add(LocationManager.PASSIVE_PROVIDER)
        }
        var best: Location? = null
        for (prov in providers) {
            val loc = runCatching { lm.getLastKnownLocation(prov) }.getOrNull() ?: continue
            if (best == null || loc.time > best.time) best = loc
        }
        if (best != null) {
            Store.setLastLocation(appCtx, best.latitude, best.longitude)
        }
        if (Build.VERSION.SDK_INT >= 30 && lm.isLocationEnabled) {
            for (prov in providers.filter { it != LocationManager.PASSIVE_PROVIDER }) {
                runCatching {
                    lm.getCurrentLocation(prov, null, appCtx.mainExecutor) { fresh ->
                        if (fresh != null) {
                            Store.setLastLocation(appCtx, fresh.latitude, fresh.longitude)
                            LinkService.log("flights: fg fix ($prov) %.3f, %.3f".format(fresh.latitude, fresh.longitude))
                        }
                    }
                }
            }
        }
    }

    @SuppressLint("MissingPermission")
    private fun resolveLocation(ctx: Context): Pair<Pair<Double, Double>?, String?> {
        val hasFine = ctx.checkSelfPermission(Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED
        val hasCoarse = ctx.checkSelfPermission(Manifest.permission.ACCESS_COARSE_LOCATION) == PackageManager.PERMISSION_GRANTED
        val lm = ctx.getSystemService(LocationManager::class.java)
        if (hasFine || hasCoarse) {
            if (lm != null) {
                val providers = buildList {
                    if (Build.VERSION.SDK_INT >= 31 && lm.allProviders.contains(LocationManager.FUSED_PROVIDER)) add(LocationManager.FUSED_PROVIDER)
                    if (lm.allProviders.contains(LocationManager.NETWORK_PROVIDER)) add(LocationManager.NETWORK_PROVIDER)
                    if (lm.allProviders.contains(LocationManager.GPS_PROVIDER)) add(LocationManager.GPS_PROVIDER)
                    if (lm.allProviders.contains(LocationManager.PASSIVE_PROVIDER)) add(LocationManager.PASSIVE_PROVIDER)
                }
                var best: Location? = null
                for (prov in providers) {
                    val loc = runCatching { lm.getLastKnownLocation(prov) }.getOrNull() ?: continue
                    if (best == null || loc.time > best.time) best = loc
                }
                if (best != null) {
                    Store.setLastLocation(ctx, best.latitude, best.longitude)
                    // Refresh quietly in background if older than 2 min.
                    if (Build.VERSION.SDK_INT >= 30 && (System.currentTimeMillis() - best.time) > 120_000L) {
                        val prov = providers.firstOrNull { it != LocationManager.PASSIVE_PROVIDER }
                        if (prov != null) {
                            runCatching {
                                lm.getCurrentLocation(prov, null, ctx.mainExecutor) { fresh ->
                                    if (fresh != null) Store.setLastLocation(ctx, fresh.latitude, fresh.longitude)
                                }
                            }
                        }
                    }
                    return (best.latitude to best.longitude) to null
                }

                // No cached OS fix yet: actively wait up to 5 s across active providers.
                if (Build.VERSION.SDK_INT >= 30 && lm.isLocationEnabled) {
                    val active = providers.filter { it != LocationManager.PASSIVE_PROVIDER }
                    if (active.isNotEmpty()) {
                        val result = AtomicReference<Location?>(null)
                        val latch = CountDownLatch(1)
                        for (prov in active) {
                            runCatching {
                                lm.getCurrentLocation(prov, null, ctx.mainExecutor) { fresh ->
                                    if (fresh != null && result.compareAndSet(null, fresh)) {
                                        latch.countDown()
                                    }
                                }
                            }
                        }
                        runCatching { latch.await(5, TimeUnit.SECONDS) }
                        result.get()?.let { fresh ->
                            Store.setLastLocation(ctx, fresh.latitude, fresh.longitude)
                            LinkService.log("flights: live fix %.3f, %.3f".format(fresh.latitude, fresh.longitude))
                            return (fresh.latitude to fresh.longitude) to null
                        }
                    }
                }
            }
        }

        // Fallback 1: previously saved coordinates.
        Store.lastLocation(ctx)?.let { return it to null }

        // Fallback 2: coarse IP geolocation (works indoors / background on Android 14+ without GPS lock).
        fetchIpLocation()?.let { ipLoc ->
            Store.setLastLocation(ctx, ipLoc.first, ipLoc.second)
            LinkService.log("flights: IP fallback %.3f, %.3f".format(ipLoc.first, ipLoc.second))
            return ipLoc to null
        }

        val locOn = lm?.isLocationEnabled == true
        LinkService.log("flights: no location (fine=$hasFine coarse=$hasCoarse sysLoc=$locOn)")
        val msg = when {
            !hasFine && !hasCoarse -> "Brak uprawnień lokalizacji w aplikacji."
            !locOn -> "Włącz GPS/Lokalizację w ustawieniach telefonu."
            else -> "Brak sygnału GPS i sieci – spróbuj ponownie."
        }
        return null to msg
    }

    private fun fetchIpLocation(): Pair<Double, Double>? {
        val endpoints = listOf(
            "https://get.geojs.io/v1/ip/geo.json" to ("latitude" to "longitude"),
            "https://ipwho.is/" to ("latitude" to "longitude"),
        )
        for ((url, keys) in endpoints) {
            val raw = httpGetText(url, 5_000) ?: continue
            val pair = runCatching {
                val o = JSONObject(raw)
                val lat = o.optString(keys.first, "").toDoubleOrNull() ?: o.optDouble(keys.first, Double.NaN)
                val lon = o.optString(keys.second, "").toDoubleOrNull() ?: o.optDouble(keys.second, Double.NaN)
                if (lat.isFinite() && lon.isFinite() && (lat != 0.0 || lon != 0.0)) lat to lon else null
            }.getOrNull()
            if (pair != null) return pair
        }
        return null
    }

    // --- Mercator Viewport & 1-bit Basemap ---------------------------------

    private data class Viewport(
        val zoom: Int,
        val x0: Int,
        val y0: Int,
        val radiusKm: Int,
        val queryNm: Int,
    ) {
        fun project(lat: Double, lon: Double): Pair<Int, Int> {
            val (gx, gy) = latLonToWorldPx(lat, lon, zoom)
            return (gx - x0).roundToInt() to (gy - y0).roundToInt()
        }

        companion object {
            fun create(lat: Double, lon: Double, zoom: Int): Viewport {
                val (cx, cy) = latLonToWorldPx(lat, lon, zoom)
                val x0 = (cx - MAP_W / 2.0).roundToInt()
                val y0 = (cy - MAP_H / 2.0).roundToInt()
                val metersPerPx = 156543.03392 * cos(Math.toRadians(lat)) / (1 shl zoom).toDouble()
                // Radius shown in top-right pill = half of map width in km (rounded nicely).
                val radiusKm = ((MAP_W / 2.0) * metersPerPx / 1000.0).roundToInt().coerceAtLeast(1)
                // Diagonal half-span in nautical miles + 15% margin for API query.
                val diagKm = sqrt((MAP_W * MAP_W + MAP_H * MAP_H).toDouble()) * 0.5 * metersPerPx / 1000.0
                val queryNm = ((diagKm / 1.852) * 1.15).roundToInt().coerceIn(8, 200)
                return Viewport(zoom, x0, y0, radiusKm, queryNm)
            }
        }
    }

    private fun latLonToWorldPx(lat: Double, lon: Double, zoom: Int): Pair<Double, Double> {
        val n = (1 shl zoom).toDouble() * 256.0
        val x = (lon + 180.0) / 360.0 * n
        val latRad = Math.toRadians(lat.coerceIn(-85.0511, 85.0511))
        val y = (1.0 - asinh(tan(latRad)) / PI) / 2.0 * n
        return x to y
    }

    private fun buildMapLine(vp: Viewport): String? {
        val maxTile = (1 shl vp.zoom) - 1
        val tx0 = floor(vp.x0 / 256.0).toInt()
        val tx1 = floor((vp.x0 + MAP_W - 1) / 256.0).toInt()
        val ty0 = floor(vp.y0 / 256.0).toInt().coerceIn(0, maxTile)
        val ty1 = floor((vp.y0 + MAP_H - 1) / 256.0).toInt().coerceIn(0, maxTile)

        val canvasW = (tx1 - tx0 + 1) * 256
        val canvasH = (ty1 - ty0 + 1) * 256
        val stitched = Bitmap.createBitmap(canvasW, canvasH, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(stitched)
        canvas.drawColor(Color.rgb(235, 235, 235))

        var gotAny = false
        for (ty in ty0..ty1) {
            for (tx in tx0..tx1) {
                val wx = ((tx % (maxTile + 1)) + (maxTile + 1)) % (maxTile + 1)
                val url = "https://server.arcgisonline.com/ArcGIS/rest/services/Canvas/World_Light_Gray_Base/MapServer/tile/${vp.zoom}/$ty/$wx"
                val tile = fetchBitmap(url) ?: continue
                gotAny = true
                canvas.drawBitmap(tile, ((tx - tx0) * 256).toFloat(), ((ty - ty0) * 256).toFloat(), null)
                tile.recycle()
            }
        }
        if (!gotAny) {
            stitched.recycle()
            return null
        }

        val ox = vp.x0 - tx0 * 256
        val oy = vp.y0 - ty0 * 256
        val pixels = IntArray(MAP_W * MAP_H)
        stitched.getPixels(pixels, 0, MAP_W, ox.coerceIn(0, canvasW - MAP_W), oy.coerceIn(0, canvasH - MAP_H), MAP_W, MAP_H)
        stitched.recycle()

        // Convert to luma table.
        val luma = IntArray(MAP_W * MAP_H) { i ->
            val c = pixels[i]
            (Color.red(c) * 30 + Color.green(c) * 59 + Color.blue(c) * 11) / 100
        }

        // Clean 1-bit cartography tuned for Esri World_Light_Gray_Base:
        // - Water/rivers/borders (luma < 220): crisp 1px shoreline + subtle 25% stipple interior
        // - Major roads (luma >= 249): delicate 50% dotted hairline so black plane icons pop!
        val raw = ByteArray((MAP_W * MAP_H) / 8)
        for (y in 0 until MAP_H) {
            val rowOff = y * MAP_W
            for (x in 0 until MAP_W) {
                val v = luma[rowOff + x]
                val ink = if (v < 220) {
                    val edge = (x > 0 && luma[rowOff + x - 1] >= 220) ||
                        (x + 1 < MAP_W && luma[rowOff + x + 1] >= 220) ||
                        (y > 0 && luma[rowOff - MAP_W + x] >= 220) ||
                        (y + 1 < MAP_H && luma[rowOff + MAP_W + x] >= 220)
                    edge || ((x and 1) == 0 && (y and 1) == 0)
                } else if (v >= 249) {
                    ((x + y) and 1) == 0
                } else {
                    false
                }
                if (ink) {
                    val idx = y * (MAP_W / 8) + (x ushr 3)
                    raw[idx] = (raw[idx].toInt() or (0x80 ushr (x and 7))).toByte()
                }
            }
        }

        val rle = packBitsRle(raw)
        val b64 = Base64.encodeToString(rle, Base64.NO_WRAP)
        // Guard against Reassembler::MAX (8192 bytes) on extreme noisy tiles.
        if (b64.length > 7800) return null
        return "FM\t${vp.zoom}\t${vp.radiusKm}\t$b64"
    }

    private fun packBitsRle(raw: ByteArray): ByteArray {
        val out = ByteArrayOutputStream(raw.size / 2)
        var i = 0
        val n = raw.size
        while (i < n) {
            var run = 1
            while (i + run < n && raw[i + run] == raw[i] && run < 130) run++
            if (run >= 3) {
                out.write(125 + run)
                out.write(raw[i].toInt() and 0xFF)
                i += run
            } else {
                val start = i
                while (i < n && i - start < 128) {
                    var r2 = 1
                    while (i + r2 < n && raw[i + r2] == raw[i] && r2 < 3) r2++
                    if (r2 >= 3) break
                    i++
                }
                out.write((i - start) - 1)
                out.write(raw, start, i - start)
            }
        }
        return out.toByteArray()
    }

    // --- ADS-B & Route HTTP ------------------------------------------------

    private data class RawAircraft(
        val callsign: String,
        val reg: String,
        val type: String,
        val desc: String,
        val lat: Double,
        val lon: Double,
        val track: Int,
        val altFt: Int,
        val gsKt: Int,
        val vrateFpm: Int,
    )

    private data class ProjectedPlane(
        val ac: RawAircraft,
        val x: Int,
        val y: Int,
        val distKm10: Int,
        val bearing: Int,
    )

    private fun fetchAircraft(lat: Double, lon: Double, nm: Int): List<RawAircraft>? {
        val latS = "%.4f".format(java.util.Locale.US, lat)
        val lonS = "%.4f".format(java.util.Locale.US, lon)
        val urls = listOf(
            "https://opendata.adsb.fi/api/v2/lat/$latS/lon/$lonS/dist/$nm",
            "https://api.adsb.lol/v2/point/$latS/$lonS/$nm",
        )
        for (u in urls) {
            val text = httpGetText(u, 8000) ?: continue
            val parsed = runCatching { parseAdsbJson(text) }.getOrNull()
            if (parsed != null) return parsed
        }
        return null
    }

    private fun parseAdsbJson(text: String): List<RawAircraft> {
        val root = JSONObject(text)
        val arr = root.optJSONArray("aircraft") ?: root.optJSONArray("ac") ?: return emptyList()
        val out = ArrayList<RawAircraft>(arr.length())
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            if (!o.has("lat") || !o.has("lon")) continue
            val lat = o.optDouble("lat", Double.NaN)
            val lon = o.optDouble("lon", Double.NaN)
            if (lat.isNaN() || lon.isNaN()) continue
            val cat = o.optString("category", "")
            // Skip ground service vehicles (C1..C3).
            if (cat.startsWith("C")) continue
            val callsign = o.optString("flight", "").trim().uppercase()
            val reg = o.optString("r", "").trim().uppercase()
            val type = o.optString("t", "").trim().uppercase()
            val desc = o.optString("desc", "").trim().take(30)
            val altRaw = o.opt("alt_baro")
            val altFt = when (altRaw) {
                is Number -> altRaw.toInt()
                is String -> if (altRaw == "ground") -1 else altRaw.toIntOrNull() ?: -1
                else -> o.optInt("alt_geom", -1)
            }
            val gsKt = o.optDouble("gs", 0.0).roundToInt().coerceIn(0, 2000)
            val track = ((o.optDouble("track", 0.0).roundToInt() % 360) + 360) % 360
            val vrate = o.optInt("baro_rate", o.optInt("geom_rate", 0)).coerceIn(-9999, 9999)
            out += RawAircraft(callsign, reg, type, desc, lat, lon, track, altFt, gsKt, vrate)
        }
        return out
    }

    private fun fetchRoute(callsign: String): String {
        val text = httpGetText("https://hexdb.io/api/v1/route/iata/$callsign", 5000) ?: return ""
        return runCatching {
            val o = JSONObject(text)
            o.optString("route", "").trim().uppercase().take(15)
        }.getOrDefault("")
    }

    private fun httpGetText(url: String, timeoutMs: Int): String? {
        var conn: HttpURLConnection? = null
        return try {
            conn = (URL(url).openConnection() as HttpURLConnection).apply {
                connectTimeout = timeoutMs
                readTimeout = timeoutMs
                setRequestProperty("User-Agent", UA)
            }
            if (conn.responseCode !in 200..299) return null
            conn.inputStream.bufferedReader().use { it.readText() }
        } catch (e: Exception) {
            Log.d(TAG, "HTTP $url failed: ${e.message}")
            null
        } finally {
            conn?.disconnect()
        }
    }

    private fun fetchBitmap(url: String): Bitmap? {
        var conn: HttpURLConnection? = null
        return try {
            conn = (URL(url).openConnection() as HttpURLConnection).apply {
                connectTimeout = 6000
                readTimeout = 6000
                setRequestProperty("User-Agent", UA)
            }
            if (conn.responseCode !in 200..299) return null
            conn.inputStream.use { BitmapFactory.decodeStream(it) }
        } catch (e: Exception) {
            Log.d(TAG, "Tile $url failed: ${e.message}")
            null
        } finally {
            conn?.disconnect()
        }
    }

    private fun cleanField(s: String): String =
        s.replace('\t', ' ').replace('\n', ' ').replace('\r', ' ').replace(NL, ' ').trim()

    private fun haversineKm(lat1: Double, lon1: Double, lat2: Double, lon2: Double): Double {
        if (lat1.isNaN() || lat2.isNaN()) return Double.MAX_VALUE
        val r = 6371.0
        val dLat = Math.toRadians(lat2 - lat1)
        val dLon = Math.toRadians(lon2 - lon1)
        val a = sin(dLat / 2) * sin(dLat / 2) +
            cos(Math.toRadians(lat1)) * cos(Math.toRadians(lat2)) * sin(dLon / 2) * sin(dLon / 2)
        return 2 * r * atan2(sqrt(a), sqrt(1 - a))
    }

    private fun bearingDeg(lat1: Double, lon1: Double, lat2: Double, lon2: Double): Int {
        val phi1 = Math.toRadians(lat1)
        val phi2 = Math.toRadians(lat2)
        val dLon = Math.toRadians(lon2 - lon1)
        val y = sin(dLon) * cos(phi2)
        val x = cos(phi1) * sin(phi2) - sin(phi1) * cos(phi2) * cos(dLon)
        val deg = Math.toDegrees(atan2(y, x)).roundToInt()
        return ((deg % 360) + 360) % 360
    }
}

package io.github.jrm224.einkcompanion

import android.content.Context
import android.os.PowerManager
import android.util.Base64
import com.google.ai.edge.litertlm.Backend
import com.google.ai.edge.litertlm.Content
import com.google.ai.edge.litertlm.Contents
import com.google.ai.edge.litertlm.ConversationConfig
import com.google.ai.edge.litertlm.Engine
import com.google.ai.edge.litertlm.EngineConfig
import com.google.ai.edge.litertlm.BenchmarkInfo
import com.google.ai.edge.litertlm.ExperimentalApi
import com.google.ai.edge.litertlm.ExperimentalFlags
import com.google.ai.edge.litertlm.Message
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/**
 * Gemma 4 on the phone (LiteRT-LM): the offline counterpart of
 * [GeminiClient.json]. Takes the same Gemini-style request (system prompt,
 * user/model turns of text and WAV audio, a response schema) and returns the
 * JSON object. The model file is copied onto the phone by hand (see
 * [modelFile]); without it [available] is false.
 */
@OptIn(ExperimentalApi::class) // the runtime's timing figures, for the log
object LocalLlm {
    /** The model, pushed with `adb push … /sdcard/Android/data/<app>/files/`. */
    fun modelFile(ctx: Context): File = File(ctx.getExternalFilesDir(null), model)

    fun available(ctx: Context) = modelFile(ctx).isFile

    /** Model file and backend (`gpu`, `cpu`); see [use]. */
    @Volatile private var model = "gemma-4-E4B-it.litertlm"
    @Volatile private var backendName = "gpu"

    private var engine: Engine? = null

    /** Switches model file and backend (the next request loads them). */
    @Synchronized fun use(model: String, backend: String) {
        if (model == this.model && backend == backendName) return
        engine?.close()
        engine = null
        this.model = model
        backendName = backend
    }

    /** The engine, loaded on first use (seconds) and then kept for the app's life. */
    @Synchronized private fun engine(ctx: Context): Engine = engine ?: run {
        val e = when (backendName) {
            "cpu" -> load(ctx, Backend.CPU(), "CPU")
            // The NPU needs a Tensor dispatch library matching LiteRT-LM; the published
            // one (litert-npu-runtime-google-tensor 2.3.2) is too old for 0.19 (2026-10-30).
            // GPU when it works (much faster prefill), else CPU.
            else -> runCatching { load(ctx, Backend.GPU(), "GPU") }
                .onFailure { LinkService.log("local llm: GPU failed (${it.message?.take(120)}), using CPU") }
                .getOrElse { load(ctx, Backend.CPU(), "CPU") }
        }
        e.also { engine = it }
    }

    private fun load(ctx: Context, backend: Backend, name: String): Engine {
        ExperimentalFlags.enableBenchmark = true
        val t0 = System.currentTimeMillis()
        val config = EngineConfig(modelPath = modelFile(ctx).path, backend = backend, audioBackend = Backend.CPU(), cacheDir = ctx.cacheDir.path)
        return Engine(config).also {
            it.initialize()
            LinkService.log("local llm: $model loaded on $name in ${System.currentTimeMillis() - t0} ms")
        }
    }

    private inline fun <T> withWakeLock(ctx: Context, tag: String, timeoutMs: Long, block: () -> T): T {
        val wl = ctx.getSystemService(PowerManager::class.java)
            ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, tag)
            ?.apply { setReferenceCounted(false); acquire(timeoutMs) }
        return try {
            block()
        } finally {
            runCatching { if (wl?.isHeld == true) wl.release() }
        }
    }

    /** Loads the model now (e.g. when the link comes up), so the first request isn't slow. */
    fun warmUp(ctx: Context) {
        if (available(ctx)) {
            withWakeLock(ctx, "eink:local_llm_warm", 30_000L) {
                runCatching { engine(ctx) }.onFailure { LinkService.log("local llm: load failed: $it") }
            }
        }
    }

    /** The model's plain-text reply to a Gemini-style request (system prompt, user/model turns). */
    fun text(ctx: Context, system: String, contents: JSONArray, what: String): Result<String> = withWakeLock(ctx, "eink:local_llm", 120_000L) {
        runCatching {
            if (!available(ctx)) throw Exception("Brak modelu na telefonie.")
            val t0 = System.currentTimeMillis()
            val turns = (0 until contents.length()).map { contents.getJSONObject(it) }
            val history = turns.dropLast(1).map { turn ->
                if (turn.optString("role") == "model") Message.model(parts(turn)) else Message.user(parts(turn))
            }
            val config = ConversationConfig(systemInstruction = Contents.of(system), initialMessages = history)
            val result: Pair<Message, BenchmarkInfo?> = synchronized(this) {
                engine(ctx).createConversation(config).use { conversation ->
                    Pair(conversation.sendMessage(parts(turns.last())), runCatching { conversation.getBenchmarkInfo() }.getOrNull())
                }
            }
            val (reply, timing) = result
            val text = reply.contents.contents.filterIsInstance<Content.Text>().joinToString("") { it.text }.trim()
            val t = timing?.let { b -> " (first token %.1f s, prefill %d tok at %.0f/s, decode %d tok at %.1f/s)".format(b.timeToFirstTokenInSecond, b.lastPrefillTokenCount, b.lastPrefillTokensPerSecond, b.lastDecodeTokenCount, b.lastDecodeTokensPerSecond) }.orEmpty()
            LinkService.log("local llm $what: ${System.currentTimeMillis() - t0} ms, ${text.length} chars$t")
            text
        }
    }

    /**
     * Like [GeminiClient.json]: the reply as a JSON object matching `schema`
     * (described in the prompt; the runtime's constrained JSON mode hung).
     */
    fun json(ctx: Context, system: String, contents: JSONArray, schema: JSONObject, what: String): Result<JSONObject> =
        text(ctx, "$system\n\nAnswer with only a JSON object matching this JSON Schema, nothing else:\n${jsonSchema(schema)}", contents, what).mapCatching { text ->
            val start = text.indexOf('{')
            val end = text.lastIndexOf('}')
            if (start < 0 || end < start) throw Exception("no JSON in: ${text.take(80)}")
            JSONObject(text.substring(start, end + 1))
        }

    /** A Gemini turn's parts (text, inline WAV audio) as LiteRT-LM contents. */
    private fun parts(turn: JSONObject): Contents {
        val parts = turn.optJSONArray("parts") ?: JSONArray()
        return Contents.of((0 until parts.length()).mapNotNull { i ->
            val p = parts.getJSONObject(i)
            val audio = p.optJSONObject("inline_data")
            when {
                p.has("text") -> Content.Text(p.getString("text"))
                audio != null -> Content.AudioBytes(Base64.decode(audio.getString("data"), Base64.DEFAULT))
                else -> null
            }
        })
    }

    /** Gemini's schema dialect (`"type": "OBJECT"`) as JSON Schema (`"object"`). */
    private fun jsonSchema(o: JSONObject): JSONObject = JSONObject().also { out ->
        for (key in o.keys()) {
            out.put(key, when (val v = o.get(key)) {
                is JSONObject -> if (key == "properties") JSONObject().also { p -> v.keys().forEach { p.put(it, jsonSchema(v.getJSONObject(it))) } } else jsonSchema(v)
                is String -> if (key == "type") v.lowercase() else v
                else -> v
            })
        }
    }
}

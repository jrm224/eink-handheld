package com.jeremimiller.einkcompanion

import android.util.AtomicFile
import java.io.File

/** Crash-safe JSON files: a write never leaves a half-written file behind. */
object Storage {
    fun write(f: File, text: String) {
        val af = AtomicFile(f)
        val out = af.startWrite()
        try {
            out.write(text.toByteArray())
            af.finishWrite(out)
        } catch (e: Exception) {
            af.failWrite(out)
            throw e
        }
    }

    /** The file's text, or null if it doesn't exist. */
    fun read(f: File): String? = runCatching { AtomicFile(f).readFully().decodeToString() }.getOrNull()

    /**
     * Parses `f` with `parse`. If it exists but can't be parsed, it is kept
     * aside as `<name>.corrupt-<time>` (rather than silently overwritten by
     * the next save) and null is returned.
     */
    fun <T> parseOrQuarantine(f: File, parse: (String) -> T): T? {
        val text = read(f) ?: return null
        return runCatching { parse(text) }.getOrElse {
            val aside = File(f.parentFile, "${f.name}.corrupt-${System.currentTimeMillis()}")
            f.renameTo(aside)
            LinkService.log("storage: ${f.name} unreadable ($it), kept as ${aside.name}")
            null
        }
    }
}

package io.github.jrm224.einkcompanion

/** Polish forms of a course language's name ("rosyjski", "języka rosyjskiego", "rosyjskim", "po rosyjsku"). */
data class Lang(val name: String, val genitive: String, val instrumental: String, val adverb: String) {
    companion object {
        private fun of(stem: String) = Lang("${stem}i", "${stem}iego", "${stem}im", "po ${stem}u")
        private val ALL = mapOf("ru-RU" to of("rosyjsk"), "de-DE" to of("niemieck"), "it-IT" to of("włosk"))
        private val OTHER = Lang("obcy", "obcego", "obcym", "w tym języku")

        /** The forms for a BCP 47 tag such as `ru-RU`. */
        operator fun get(tag: String?) = ALL[tag] ?: OTHER
    }
}

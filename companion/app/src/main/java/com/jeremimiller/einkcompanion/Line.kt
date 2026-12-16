package com.jeremimiller.einkcompanion

/** `s` as one field of a line to the handheld: tabs, newlines and markdown become spaces. */
fun field(s: String?) = s.orEmpty().replace(Regex("[\t\n\u001F*#`]+"), " ").trim()

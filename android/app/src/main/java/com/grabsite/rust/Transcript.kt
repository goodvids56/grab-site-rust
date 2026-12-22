package com.grabsite.rust

/**
 * The text on a very simple terminal: it understands \r, \b and tabs, leaves
 * out escape sequences, and forgets the oldest lines beyond [maxChars].
 */
class Transcript(private val maxChars: Int = 100_000) {
	private val done = StringBuilder()
	private val line = StringBuilder()
	private var column = 0
	private var escape = Escape.NONE

	private enum class Escape { NONE, START, CSI, OSC, OSC_END }

	fun append(text: String) {
		text.forEach(::put)
		if (done.length > maxChars) {
			// Cut a tenth more than needed, so that not every line needs a cut.
			val end = done.indexOf("\n", done.length - maxChars * 9 / 10)
			done.delete(0, if (end < 0) done.length else end + 1)
		}
	}

	private fun put(c: Char) {
		when (escape) {
			Escape.START -> escape = when (c) {
				'[' -> Escape.CSI
				']' -> Escape.OSC
				else -> Escape.NONE
			}
			Escape.CSI -> if (c in '@'..'~') escape = Escape.NONE
			Escape.OSC -> if (c == '\u0007') escape = Escape.NONE else if (c == '\u001b') escape = Escape.OSC_END
			Escape.OSC_END -> escape = Escape.NONE
			Escape.NONE -> when (c) {
				'\u001b' -> escape = Escape.START
				'\n' -> {
					done.append(line).append('\n')
					line.clear()
					column = 0
				}
				'\r' -> column = 0
				'\b' -> if (column > 0) column--
				'\t' -> do show(' ') while (column % 8 != 0)
				else -> if (c >= ' ') show(c)
			}
		}
	}

	private fun show(c: Char) {
		if (column < line.length) line.setCharAt(column, c) else line.append(c)
		column++
		// A program that never ends its line must not use up the memory.
		if (line.length >= maxChars / 10) put('\n')
	}

	/** Start a new line unless the cursor is at the start of one. */
	fun endLine() {
		if (line.isNotEmpty()) append("\n")
	}

	/** Whether the last thing shown asks for a password, so that the answer must not be shown. */
	val asksForPassword get() = PASSWORD.containsMatchIn(line)

	override fun toString() = "$done$line"

	private companion object {
		val PASSWORD = Regex("""pass(word|phrase)[^:]*:\s*$""", RegexOption.IGNORE_CASE)
	}
}

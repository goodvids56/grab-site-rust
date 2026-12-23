package com.grabsite.rust

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TranscriptTest {
	private fun shown(vararg parts: String) = Transcript().apply { parts.forEach(::append) }.toString()

	@Test
	fun controlCharacters() {
		assertEquals("one\ntwo", shown("one\r\ntwo"))
		assertEquals("90% done", shown("10% done\r90%"))
		assertEquals("abX", shown("abc\bX"))
		assertEquals("a       b", shown("a\tb"))
		assertEquals("ding", shown("di\u0007ng"))
	}

	@Test
	fun escapeSequencesAreLeftOut() {
		assertEquals("red plain", shown("\u001b[1;31mred\u001b[0m plain"))
		assertEquals("split", shown("sp\u001b", "[3", "1mlit"))
		assertEquals("titled", shown("\u001b]0;a title\u0007titled"))
		assertEquals("titled", shown("\u001b]0;a title\u001b\\titled"))
	}

	@Test
	fun oldLinesAreForgotten() {
		val t = Transcript(1000)
		for (i in 1..1000) t.append("line $i\n")
		val text = t.toString()
		assertTrue(text.length <= 1000)
		assertTrue(text.startsWith("line "))
		assertTrue(text.endsWith("line 1000\n"))
	}

	@Test
	fun aLineThatNeverEndsIsCut() {
		val t = Transcript(1000)
		t.append("x".repeat(100_000))
		assertTrue(t.toString().length <= 1100)
	}

	@Test
	fun passwordPrompts() {
		val t = Transcript()
		t.append("archive.org email address: ")
		assertFalse(t.asksForPassword)
		t.append("\narchive.org password: ")
		assertTrue(t.asksForPassword)
		t.append("\n")
		assertFalse(t.asksForPassword)
	}

	@Test
	fun endLineOnlyWhenNeeded() {
		val t = Transcript()
		t.endLine()
		t.append("a")
		t.endLine()
		t.endLine()
		assertEquals("a\n", t.toString())
	}
}

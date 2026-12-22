package com.grabsite.rust

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class GrabSiteTest {
	@Test
	fun guiUrl() {
		val url = "http://127.0.0.1:45533/#token=0123456789abcdef0123456789abcdef"
		assertEquals(url, GrabSite.guiUrl("\ngrab-site GUI: $url\nCrawls run in /data. Keep this running"))
		assertNull("the line is not complete yet", GrabSite.guiUrl("\ngrab-site GUI: ${url.dropLast(4)}"))
		assertNull(GrabSite.guiUrl("ERROR: Cannot listen on 127.0.0.1:45533\n"))
	}

	@Test
	fun termuxCommand() {
		assertEquals(
			"for p in grab-site gs-server gs-dump-urls gs-ia-upload; do " +
				"install -m 755 /data/app/x/lib/arm64/lib\$p.so \$PREFIX/bin/\$p; done",
			GrabSite.termuxCommand("/data/app/x/lib/arm64"),
		)
	}
}

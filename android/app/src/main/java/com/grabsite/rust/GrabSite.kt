package com.grabsite.rust

import android.content.Context
import android.system.ErrnoException
import android.system.Os
import java.io.File

/**
 * The grab-site programs packaged in this app, and the directories they use.
 *
 * Android only runs programs that were installed as native libraries, so
 * grab-site is libgrab-site.so in [libDir]. Links in [bin], which is on PATH,
 * give the programs their own names.
 */
class GrabSite(context: Context) {
	val home = homeDir(context)
	val crawls = crawlsDir(context)
	private val bin = File(home, "bin")
	private val temp = context.cacheDir
	private val libDir = File(context.applicationInfo.nativeLibraryDir)

	val environment = mapOf(
		"HOME" to home.path,
		"TMPDIR" to temp.path,
		"PATH" to "$bin:${System.getenv("PATH") ?: "/system/bin"}",
	)

	/** Make the directories and links. The app gets a new [libDir] with every update. */
	fun prepare() {
		crawls.mkdirs()
		bin.mkdirs()
		for (program in PROGRAMS) {
			val target = packaged(program).path
			val link = File(bin, program).path
			val current = try {
				Os.readlink(link)
			} catch (_: ErrnoException) {
				null
			}
			if (current != target) {
				File(link).delete()
				Os.symlink(target, link)
			}
		}
	}

	private fun packaged(program: String) = File(libDir, "lib$program.so")

	fun start(
		command: List<String>,
		dir: File = crawls,
		onOutput: (String) -> Unit,
		onExit: (Int) -> Unit,
	): Program {
		val program = if (command[0] in PROGRAMS) packaged(command[0]).path else command[0]
		return Program(listOf(program) + command.drop(1), dir, environment, onOutput, onExit)
	}

	/** A command for Termux that copies the programs there; other apps may read [libDir]. */
	fun termuxCommand() = termuxCommand(libDir.path)

	companion object {
		val PROGRAMS = listOf("grab-site", "gs-server", "gs-dump-urls", "gs-ia-upload")

		/** Canonical, because the shell's pwd is: /data/user/0 is a link to /data/data. */
		private fun homeDir(context: Context): File = context.filesDir.canonicalFile

		fun crawlsDir(context: Context) = File(homeDir(context), "crawls")

		fun termuxCommand(libDir: String) =
			"for p in ${PROGRAMS.joinToString(" ")}; do " +
				"install -m 755 $libDir/lib\$p.so \$PREFIX/bin/\$p; done"

		private val GUI_URL = Regex("""^grab-site GUI: (http://127\.0\.0\.1:\d+/#token=\w+)\s*$""", RegexOption.MULTILINE)

		/** The address in the output of grab-site --gui, once it is complete. */
		fun guiUrl(output: String) = GUI_URL.find(output.substringBeforeLast('\n', ""))?.groupValues?.get(1)
	}
}

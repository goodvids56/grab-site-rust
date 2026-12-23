package com.grabsite.rust

import android.os.Handler
import android.system.OsConstants
import java.io.File
import java.io.IOException

/**
 * The CLI: runs one command line at a time with Android's sh, like a terminal
 * without screen control. Used on the main thread only.
 */
class Shell(private val grabSite: GrabSite, private val handler: Handler, private val onChange: () -> Unit) {
	val transcript = Transcript()
	val history = ArrayList<String>()
	private val programs = ArrayList<Program>()

	/** The command that is running, if any. */
	private var running: Program? = null
	private var directory = grabSite.crawls

	val busy get() = running != null

	/** The current directory, as shown before the command. */
	val prompt: String
		get() {
			val path = directory.path
			val home = grabSite.home.path
			return if (path == home || path.startsWith("$home/")) "~" + path.removePrefix(home) else path
		}

	/** Run a command line, or, while a command is running, send it a line of input. */
	fun enter(line: String) {
		val program = running
		if (program != null) {
			transcript.append(if (transcript.asksForPassword) "\n" else "$line\n")
			program.send("$line\n")
		} else if (line.isNotBlank()) {
			history.remove(line)
			history.add(line)
			transcript.append("$prompt \$ $line\n")
			run(line)
		}
		onChange()
	}

	private fun run(line: String) {
		if (!directory.isDirectory) directory = grabSite.crawls
		val cwd = File(grabSite.home, ".cwd")
		cwd.delete()
		// The shell itself outlives ctrl-c, to say which directory it ended in.
		val script = "trap : INT; eval \"$1\"; s=$?; pwd > \"$2\"; exit \$s"
		val started = try {
			grabSite.start(
				listOf("sh", "-c", script, "sh", line, cwd.path),
				directory,
				onOutput = { text ->
					handler.post {
						transcript.append(text)
						onChange()
					}
				},
				onExit = { code -> handler.post { ended(cwd, code) } },
			)
		} catch (e: IOException) {
			transcript.append("$e\n")
			return
		}
		running = started
		programs.add(started)
	}

	private fun ended(cwd: File, code: Int) {
		running = null
		transcript.endLine()
		if (code != 0) transcript.append("[exit code $code]\n")
		if (cwd.isFile) directory = File(cwd.readText().trimEnd('\n'))
		onChange()
	}

	/** What ctrl-c does: ask the running command to stop. */
	fun interrupt() {
		if (busy) transcript.append("^C\n")
		running?.signal(OsConstants.SIGINT)
		onChange()
	}

	/** Kill everything that was started here, including what runs in the background. */
	fun kill() = programs.forEach { it.signal(OsConstants.SIGKILL) }
}

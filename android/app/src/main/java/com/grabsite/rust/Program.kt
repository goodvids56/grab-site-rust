package com.grabsite.rust

import android.system.ErrnoException
import android.system.Os
import java.io.File
import java.io.IOException
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

/**
 * A running program. It leads its own process group, so that a signal reaches
 * the programs it started too, as ctrl-c does in a terminal.
 *
 * [onOutput] gets its stdout and stderr, and [onExit] its exit code, both on
 * background threads.
 */
class Program(
	command: List<String>,
	dir: File,
	environment: Map<String, String>,
	onOutput: (String) -> Unit,
	onExit: (Int) -> Unit,
) {
	private val process: Process

	/** Its process id, which is also its group's; 0 until it has said so. */
	@Volatile
	private var pid = 0

	/** A signal sent before the process id was known. */
	private var pending: Int? = null

	init {
		// The shell says its process id, which Java does not know, and then becomes the program.
		val launcher = listOf("setsid", "sh", "-c", "echo $$; exec \"$@\"", "sh")
		process = ProcessBuilder(launcher + command)
			.directory(dir)
			.redirectErrorStream(true)
			.apply { environment().putAll(environment) }
			.start()
		val reader = thread(name = "output of ${command[0]}") {
			try {
				process.inputStream.reader().use { out ->
					val first = StringBuilder()
					while (true) {
						val c = out.read()
						if (c < 0 || c == '\n'.code) break
						first.append(c.toChar())
					}
					first.toString().toIntOrNull()?.let(::started)
					val buf = CharArray(8192)
					while (true) {
						val n = out.read(buf)
						if (n < 0) break
						onOutput(String(buf, 0, n))
					}
				}
			} catch (_: IOException) {
				// The program was killed.
			}
		}
		thread(name = "wait for ${command[0]}") {
			val code = process.waitFor()
			// A program left in the background (with &) may keep the output open.
			reader.join(TimeUnit.SECONDS.toMillis(1))
			onExit(code)
		}
	}

	@Synchronized
	private fun started(id: Int) {
		pid = id
		pending?.let(::signal)
	}

	/** Send a signal to the program and everything it started. */
	@Synchronized
	fun signal(signal: Int) {
		if (pid == 0) {
			pending = signal
			return
		}
		try {
			Os.kill(-pid, signal)
		} catch (_: ErrnoException) {
			// They have all ended.
		}
	}

	/** Write to the program's stdin, on a background thread. */
	fun send(text: String) {
		thread(name = "input") {
			try {
				process.outputStream.write(text.toByteArray())
				process.outputStream.flush()
			} catch (_: IOException) {
				// It ended, or closed its stdin.
			}
		}
	}
}

package com.grabsite.rust

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Binder
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.system.OsConstants
import org.json.JSONException
import org.json.JSONObject
import java.io.IOException
import java.net.HttpURLConnection
import java.net.InetSocketAddress
import java.net.Socket
import java.net.URL
import kotlin.concurrent.thread

/** A server that the app runs: where its page is, or why it is not there. */
class Server {
	var program: Program? = null

	/** The address of its page, once it answers. */
	var url: String? = null

	/** Its last output, for when it stops by itself. */
	val output = Transcript(4000)

	val running get() = program != null
}

/**
 * Runs `grab-site --gui`, `gs-server` and the CLI's commands, in the
 * foreground so that crawls go on when the app is not on the screen.
 *
 * Everything in here happens on the main thread, except where it says so.
 */
class CrawlService : Service() {
	inner class LocalBinder : Binder() {
		val service get() = this@CrawlService
	}

	lateinit var grabSite: GrabSite
		private set
	lateinit var shell: Shell
		private set
	val gui = Server()
	val dashboard = Server()

	/** Called after anything shown on the screen has changed. */
	var listener: (() -> Unit)? = null

	/** Called when everything has stopped after [quit]. */
	var onQuit: (() -> Unit)? = null

	private val handler = Handler(Looper.getMainLooper())
	private lateinit var wakeLock: PowerManager.WakeLock
	private var runningCrawls = 0

	/** Whether everything is being stopped, and [quit] will not wait any longer. */
	var quitting = false
		private set
	private var changePosted = false
	private var shown: Any? = null

	/** Whether to run gs-server. */
	var dashboardOn: Boolean
		get() = preferences().getBoolean("dashboard", true)
		set(on) {
			preferences().edit().putBoolean("dashboard", on).apply()
			if (on) startDashboard() else stopDashboard()
			changed()
		}

	private fun preferences() = getSharedPreferences("settings", Context.MODE_PRIVATE)

	override fun onCreate() {
		super.onCreate()
		grabSite = GrabSite(this).apply { prepare() }
		shell = Shell(grabSite, handler, ::changed)
		wakeLock = getSystemService(PowerManager::class.java)
			.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "grab-site:crawls")
			.apply { setReferenceCounted(false) }
		getSystemService(NotificationManager::class.java).createNotificationChannel(
			NotificationChannel(CHANNEL, getString(R.string.channel), NotificationManager.IMPORTANCE_LOW),
		)
		if (dashboardOn) startDashboard()
		startGui()
		handler.post(poll)
	}

	override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
		if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
			startForeground(NOTIFICATION, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
		} else {
			startForeground(NOTIFICATION, notification())
		}
		if (intent?.action == ACTION_QUIT) quit()
		return START_NOT_STICKY
	}

	override fun onBind(intent: Intent): IBinder = LocalBinder()

	/** The app was swiped away: go on only if there is something to do. */
	override fun onTaskRemoved(rootIntent: Intent?) {
		if (!working) quit()
	}

	override fun onDestroy() {
		handler.removeCallbacksAndMessages(null)
		killAll()
		wakeLock.release()
		super.onDestroy()
	}

	private val working get() = runningCrawls > 0 || shell.busy

	// --- grab-site --gui ---

	fun startGui() {
		if (gui.running || quitting) return
		start(gui, listOf("grab-site", "--gui", "--no-browser")) {
			gui.url = gui.url ?: GrabSite.guiUrl(gui.output.toString())
		}
	}

	private fun start(server: Server, command: List<String>, onOutput: () -> Unit = {}) {
		server.output.append("\n")
		var program: Program? = null
		try {
			program = grabSite.start(
				command,
				onOutput = { text ->
					handler.post {
						server.output.append(text)
						onOutput()
						changed()
					}
				},
				onExit = { code ->
					handler.post {
						if (server.program === program) {
							server.program = null
							server.url = null
							server.output.append("[exit code $code]\n")
							if (server === gui) runningCrawls = 0
							changed()
						}
					}
				},
			)
			server.program = program
		} catch (e: IOException) {
			server.output.append("$e\n")
		}
		changed()
	}

	// --- gs-server ---

	private fun startDashboard() {
		if (!dashboard.running && !quitting) start(dashboard, listOf("gs-server"))
	}

	private fun stopDashboard() {
		val program = dashboard.program
		dashboard.program = null
		dashboard.url = null
		program?.signal(OsConstants.SIGTERM)
	}

	// --- Watching the servers ---

	private val poll: Runnable = object : Runnable {
		override fun run() {
			val guiUrl = gui.url
			thread(name = "poll") {
				val crawls = guiUrl?.let(::countRunning)
				// Not necessarily the gs-server started here: if one runs in Termux, that one shows all crawls.
				val answers = answers(DASHBOARD_PORT)
				handler.post {
					if (crawls != null && gui.url == guiUrl) runningCrawls = crawls
					dashboard.url = DASHBOARD_URL.takeIf { answers && dashboardOn }
					changed()
				}
			}
			val settled = gui.url != null && (dashboard.url != null || !dashboardOn)
			handler.postDelayed(this, if (settled) POLL_MS else STARTING_POLL_MS)
		}
	}

	/** On a background thread. */
	private fun answers(port: Int) = try {
		Socket().use { it.connect(InetSocketAddress("127.0.0.1", port), 500) }
		true
	} catch (_: IOException) {
		false
	}

	/** How many crawls and uploads started from the page are running. On a background thread. */
	private fun countRunning(guiUrl: String): Int? = try {
		val (address, token) = guiUrl.split("#token=")
		val connection = URL("${address}api/jobs").openConnection() as HttpURLConnection
		connection.connectTimeout = 2000
		connection.readTimeout = 2000
		connection.setRequestProperty("X-Grab-Site-Token", token)
		val jobs = JSONObject(connection.inputStream.use { it.reader().readText() }).getJSONArray("jobs")
		(0 until jobs.length()).count { jobs.getJSONObject(it).getString("state") in listOf("running", "stopping") }
	} catch (_: IOException) {
		null
	} catch (_: JSONException) {
		null
	}

	/** Update the notification and the screen soon; a crawl's output comes in many small parts. */
	private fun changed() {
		if (changePosted) return
		changePosted = true
		handler.postDelayed({
			changePosted = false
			if (quitting && !gui.running && !shell.busy) {
				stopNow()
				return@postDelayed
			}
			@SuppressLint("WakelockTimeout") // Crawls take as long as they take.
			if (working) wakeLock.acquire() else wakeLock.release()
			val state = listOf(runningCrawls, shell.busy, quitting)
			if (state != shown) {
				shown = state
				getSystemService(NotificationManager::class.java).notify(NOTIFICATION, notification())
			}
			listener?.invoke()
		}, CHANGE_MS)
	}

	private fun notification(): Notification {
		val text = when {
			quitting -> getString(R.string.notification_stopping)
			runningCrawls > 0 -> resources.getQuantityString(R.plurals.notification_crawls, runningCrawls, runningCrawls)
			shell.busy -> getString(R.string.notification_cli)
			else -> getString(R.string.notification_idle)
		}
		val action = when {
			quitting -> R.string.notification_kill
			working -> R.string.notification_stop
			else -> R.string.notification_quit
		}
		val open = PendingIntent.getActivity(
			this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
		)
		val quit = PendingIntent.getService(
			this, 0, Intent(this, CrawlService::class.java).setAction(ACTION_QUIT), PendingIntent.FLAG_IMMUTABLE,
		)
		return Notification.Builder(this, CHANNEL)
			.setSmallIcon(R.drawable.ic_notification)
			.setColor(getColor(R.color.accent))
			.setContentTitle(text)
			.setContentIntent(open)
			.setOngoing(true)
			.setShowWhen(false)
			.addAction(Notification.Action.Builder(null, getString(action), quit).build())
			.build()
	}

	// --- Stopping ---

	/**
	 * Stop everything: crawls after their current downloads, like ctrl-c. The
	 * second time, right away.
	 */
	fun quit() {
		if (quitting) {
			stopNow()
			return
		}
		quitting = true
		shell.interrupt()
		gui.program?.signal(OsConstants.SIGINT)
		changed()
	}

	private fun stopNow() {
		killAll()
		stopForeground(STOP_FOREGROUND_REMOVE)
		stopSelf()
		onQuit?.invoke()
	}

	private fun killAll() {
		gui.program?.signal(OsConstants.SIGKILL)
		shell.kill()
		stopDashboard()
	}

	companion object {
		const val DASHBOARD_PORT = 29000
		const val DASHBOARD_URL = "http://127.0.0.1:$DASHBOARD_PORT/"
		private const val ACTION_QUIT = "com.grabsite.rust.QUIT"
		private const val CHANNEL = "crawls"
		private const val NOTIFICATION = 1
		private const val POLL_MS = 5000L
		private const val STARTING_POLL_MS = 300L
		private const val CHANGE_MS = 100L
	}
}

package com.grabsite.rust

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.IBinder
import android.provider.DocumentsContract
import android.text.InputType
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.inputmethod.EditorInfo
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.PopupMenu
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast

/**
 * Three tabs: the `grab-site --gui` page, the `gs-server` dashboard, and a
 * command line. All of the work is done by [CrawlService].
 */
class MainActivity : Activity() {
	private lateinit var gui: WebPage
	private lateinit var dashboard: WebPage
	private lateinit var cli: Cli
	private lateinit var tabs: Map<Int, View>
	private var selected = R.id.tab_gui
	private var service: CrawlService? = null

	private val connection = object : ServiceConnection {
		override fun onServiceConnected(name: ComponentName, binder: IBinder) {
			service = (binder as CrawlService.LocalBinder).service.also {
				it.listener = ::refresh
				it.onQuit = ::finishAndRemoveTask
			}
			refresh()
		}

		override fun onServiceDisconnected(name: ComponentName) {
			service = null
		}
	}

	override fun onCreate(state: Bundle?) {
		super.onCreate(state)
		setContentView(R.layout.main)
		gui = WebPage(findViewById(R.id.gui)) { service?.startGui() }
		dashboard = WebPage(findViewById(R.id.dashboard)) { service?.dashboardOn = true }
		cli = Cli(findViewById(R.id.cli))
		tabs = mapOf(R.id.tab_gui to gui.view, R.id.tab_dashboard to dashboard.view, R.id.tab_cli to cli.view)
		for (tab in tabs.keys) findViewById<View>(tab).setOnClickListener { select(tab) }
		findViewById<View>(R.id.tab_more).setOnClickListener(::showMenu)
		select(state?.getInt("tab") ?: R.id.tab_gui)
		keepClearOfSystemBars()
		checkWebView()
		if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
			checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
		) {
			requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 0)
		}
	}

	override fun onSaveInstanceState(state: Bundle) {
		super.onSaveInstanceState(state)
		state.putInt("tab", selected)
	}

	override fun onStart() {
		super.onStart()
		val intent = Intent(this, CrawlService::class.java)
		startForegroundService(intent)
		bindService(intent, connection, BIND_AUTO_CREATE)
		gui.web.onResume()
		dashboard.web.onResume()
	}

	override fun onStop() {
		gui.web.onPause()
		dashboard.web.onPause()
		service?.let {
			it.listener = null
			it.onQuit = null
		}
		service = null
		unbindService(connection)
		super.onStop()
	}

	override fun onDestroy() {
		gui.web.destroy()
		dashboard.web.destroy()
		super.onDestroy()
	}

	private fun select(tab: Int) {
		selected = tab
		for ((id, page) in tabs) {
			findViewById<View>(id).isSelected = id == tab
			page.visibility = if (id == tab) View.VISIBLE else View.GONE
		}
		refresh()
	}

	/** The app draws behind the system bars on Android 15 and later, and must make room for the keyboard. */
	private fun keepClearOfSystemBars() {
		findViewById<View>(R.id.root).setOnApplyWindowInsetsListener { view, insets ->
			val keyboard: Boolean
			if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
				val i = insets.getInsets(
					WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout() or WindowInsets.Type.ime(),
				)
				view.setPadding(i.left, 0, i.right, i.bottom)
				findViewById<View>(R.id.pages).setPadding(0, i.top, 0, 0)
				keyboard = insets.isVisible(WindowInsets.Type.ime())
			} else {
				@Suppress("DEPRECATION")
				view.setPadding(
					insets.systemWindowInsetLeft, insets.systemWindowInsetTop,
					insets.systemWindowInsetRight, insets.systemWindowInsetBottom,
				)
				@Suppress("DEPRECATION")
				keyboard = insets.systemWindowInsetBottom > insets.stableInsetBottom
			}
			// The tabs would only take room away while typing.
			findViewById<View>(R.id.tabs).visibility = if (keyboard) View.GONE else View.VISIBLE
			if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) WindowInsets.CONSUMED else insets
		}
	}

	/** The pages use CSS from 2024; WebView is updated separately from Android. */
	private fun checkWebView() {
		val version = WebView.getCurrentWebViewPackage()?.versionName ?: return
		val major = version.substringBefore('.').toIntOrNull() ?: return
		if (major < 123) {
			AlertDialog.Builder(this)
				.setMessage(getString(R.string.old_webview, version))
				.setPositiveButton(android.R.string.ok, null)
				.show()
		}
	}

	/** Show the state of the service. */
	private fun refresh() {
		val service = service ?: return
		gui.show(
			service.gui.url,
			if (service.gui.running) getString(R.string.gui_starting)
			else getString(R.string.gui_stopped, service.gui.output.toString().trim()),
			if (service.gui.running) null else getString(R.string.gui_start),
		)
		dashboard.show(
			service.dashboard.url,
			when {
				!service.dashboardOn -> getString(R.string.dashboard_off)
				service.dashboard.running -> getString(R.string.dashboard_starting)
				else -> getString(R.string.dashboard_stopped, service.dashboard.output.toString().trim())
			},
			if (service.dashboard.running) null else getString(R.string.dashboard_start),
		)
		if (selected == R.id.tab_cli) cli.show(service.shell)
	}

	// --- Menu ---

	private fun showMenu(anchor: View) {
		val service = service ?: return
		PopupMenu(this, anchor).apply {
			menu.add(R.string.menu_dashboard).apply {
				isCheckable = true
				isChecked = service.dashboardOn
				setOnMenuItemClickListener {
					service.dashboardOn = !service.dashboardOn
					true
				}
			}
			item(R.string.menu_files) { openFiles(service) }
			item(R.string.menu_termux) { showTermux(service) }
			if (selected != R.id.tab_cli) {
				item(R.string.menu_reload) { (if (selected == R.id.tab_gui) gui else dashboard).web.reload() }
			}
			item(if (service.quitting) R.string.notification_kill else R.string.menu_quit) {
				if (!service.quitting) toast(getString(R.string.notification_stopping))
				service.quit()
			}
			show()
		}
	}

	private fun PopupMenu.item(title: Int, action: () -> Unit) {
		menu.add(title).setOnMenuItemClickListener {
			action()
			true
		}
	}

	private fun openFiles(service: CrawlService) {
		val root = DocumentsContract.buildRootUri("$packageName.crawls", CrawlsProvider.ROOT_ID)
		try {
			startActivity(
				Intent(Intent.ACTION_VIEW)
					.setDataAndType(root, DocumentsContract.Root.MIME_TYPE_ITEM)
					.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION),
			)
		} catch (_: ActivityNotFoundException) {
			toast(getString(R.string.no_files_app, service.grabSite.crawls))
		}
	}

	private fun showTermux(service: CrawlService) {
		val command = service.grabSite.termuxCommand()
		val termux = packageManager.getLaunchIntentForPackage("com.termux")
		val dialog = AlertDialog.Builder(this)
			.setTitle(R.string.termux_title)
			.setMessage(getString(R.string.termux_text, command))
			.setNeutralButton(R.string.termux_copy) { _, _ -> copy(command) }
			.setPositiveButton(if (termux == null) R.string.termux_get else R.string.termux_copy_open) { _, _ ->
				copy(command)
				open(termux ?: Intent(Intent.ACTION_VIEW, Uri.parse(TERMUX_URL)))
			}
			.setNegativeButton(android.R.string.cancel, null)
			.show()
		dialog.findViewById<TextView>(android.R.id.message)?.setTextIsSelectable(true)
	}

	private fun copy(text: String) {
		getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("grab-site", text))
		// Android 13 and later say so themselves.
		if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) toast(getString(R.string.copied))
	}

	private fun toast(text: String) = Toast.makeText(this, text, Toast.LENGTH_LONG).show()

	private fun open(intent: Intent) {
		try {
			startActivity(intent)
		} catch (e: ActivityNotFoundException) {
			toast(e.localizedMessage ?: e.toString())
		}
	}

	// --- Pages served by grab-site and gs-server ---

	@SuppressLint("SetJavaScriptEnabled") // It shows only the pages of our own programs.
	private inner class WebPage(val view: View, onStart: () -> Unit) {
		val web: WebView = view.findViewById(R.id.web)
		private val placeholder: View = view.findViewById(R.id.placeholder)
		private val message: TextView = view.findViewById(R.id.message)
		private val button: Button = view.findViewById(R.id.start)
		private var loaded: String? = null

		init {
			button.setOnClickListener { onStart() }
			web.settings.javaScriptEnabled = true
			web.settings.domStorageEnabled = true
			web.setBackgroundColor(getColor(R.color.page_bg))
			web.webChromeClient = WebChromeClient() // For confirm().
			web.webViewClient = object : WebViewClient() {
				override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
					val url = request.url
					if (isPage(url, loaded)) return false
					if (isPage(url, service?.dashboard?.url)) select(R.id.tab_dashboard)
					else open(Intent(Intent.ACTION_VIEW, url))
					return true
				}
			}
		}

		private fun isPage(url: Uri, page: String?) =
			page != null && url.scheme == "http" && url.authority == Uri.parse(page).authority

		/** Show the page at url, or without one a message, and a button with the text given. */
		fun show(url: String?, text: String, start: String?) {
			if (url != loaded) {
				loaded = url
				web.loadUrl(url ?: "about:blank")
			}
			web.visibility = if (url == null) View.GONE else View.VISIBLE
			placeholder.visibility = if (url == null) View.VISIBLE else View.GONE
			if (message.text.toString() != text) message.text = text
			button.text = start
			button.visibility = if (start == null) View.GONE else View.VISIBLE
		}
	}

	// --- The command line ---

	private inner class Cli(val view: View) {
		private val scroll: ScrollView = view.findViewById(R.id.scroll)
		private val output: TextView = view.findViewById(R.id.output)
		private val prompt: TextView = view.findViewById(R.id.prompt)
		private val input: EditText = view.findViewById(R.id.input)
		private val run: Button = view.findViewById(R.id.run)
		private val previous: Button = view.findViewById(R.id.previous)
		private val interrupt: Button = view.findViewById(R.id.interrupt)
		private var recalled = 0

		/** Whether to scroll along with the output: until the user scrolls up. */
		private var following = true
		private val normalInput = input.inputType

		init {
			run.setOnClickListener { enter() }
			input.setOnEditorActionListener { _, action, event ->
				if (action == EditorInfo.IME_ACTION_SEND || event?.action == KeyEvent.ACTION_DOWN) enter()
				true
			}
			previous.setOnClickListener {
				val history = service?.shell?.history.orEmpty()
				if (history.isNotEmpty()) {
					recalled = if (recalled < history.size) recalled + 1 else 1
					type(history[history.size - recalled])
				}
			}
			scroll.setOnScrollChangeListener { _, _, _, _, _ -> following = !scroll.canScrollVertically(1) }
			// More output, or the keyboard opened.
			val follow = View.OnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> if (following) toEnd() }
			output.addOnLayoutChangeListener(follow)
			scroll.addOnLayoutChangeListener(follow)
			interrupt.setOnClickListener { service?.shell?.interrupt() }
			val snippets: LinearLayout = view.findViewById(R.id.snippets)
			for (snippet in GrabSite.PROGRAMS + listOf("ls", "cd")) {
				val button = Button(this@MainActivity, null, 0, R.style.Btn)
				button.text = snippet
				button.setOnClickListener {
					type("$snippet ")
					input.requestFocus()
				}
				val params = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, dp(48))
				params.marginEnd = dp(6)
				snippets.addView(button, params)
			}
		}

		private fun toEnd() {
			scroll.post { scroll.scrollTo(0, output.height) }
		}

		private fun dp(n: Int) = (n * resources.displayMetrics.density).toInt()

		private fun type(text: String) {
			input.setText(text)
			input.setSelection(text.length)
		}

		private fun enter() {
			val shell = service?.shell ?: return
			val line = input.text.toString()
			input.text = null
			recalled = 0
			following = true
			toEnd()
			shell.enter(line)
		}

		fun show(shell: Shell) {
			val text = shell.transcript.toString().ifEmpty { getString(R.string.cli_intro) }
			// New text would undo a selection.
			if (!output.hasSelection() && output.text.toString() != text) output.text = text
			prompt.text = getString(R.string.cli_prompt, shell.prompt)
			prompt.visibility = if (shell.busy) View.GONE else View.VISIBLE
			previous.visibility = if (shell.busy) View.GONE else View.VISIBLE
			interrupt.visibility = if (shell.busy) View.VISIBLE else View.GONE
			run.setText(if (shell.busy) R.string.cli_send else R.string.cli_run)
			input.setHint(if (shell.busy) R.string.cli_input_hint else R.string.cli_hint)
			val type = if (shell.busy && shell.transcript.asksForPassword) {
				InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
			} else {
				normalInput
			}
			if (input.inputType != type) input.inputType = type
		}
	}

	private companion object {
		const val TERMUX_URL = "https://f-droid.org/packages/com.termux/"
	}
}

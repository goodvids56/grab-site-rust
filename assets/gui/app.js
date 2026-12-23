// The grab-site --gui page: starts crawls through the local API and shows
// their output. Crawl output is shown with textContent only, never as HTML.

import { buildArgs, commandLine, uploadArgs } from "./args.js";
import { THEMES, readStoredTheme, writeStoredTheme } from "../dashboard/theme.js";

const TOKEN = new URLSearchParams(location.hash.slice(1)).get("token") ?? "";
const POLL_MS = 1000;
const INFO_MS = 5000;
const LOG_LINES = 2000;

const $ = (id) => document.getElementById(id);

class ApiError extends Error {}

async function api(method, path, body) {
	let res;
	try {
		res = await fetch(path, {
			method,
			headers: {
				"X-Grab-Site-Token": TOKEN,
				...(body === undefined ? {} : { "Content-Type": "application/json" }),
			},
			body: body === undefined ? undefined : JSON.stringify(body),
		});
	} catch {
		throw new ApiError("grab-site --gui is not running; start it again and open the address it prints.");
	}
	const data = await res.json().catch(() => ({}));
	if (!res.ok) {
		throw new ApiError(data.error || `${res.status} ${res.statusText}`);
	}
	return data;
}

function showBanner(message) {
	const banner = $("banner");
	banner.textContent = message ?? "";
	banner.hidden = !message;
}

function showError(el, message) {
	el.textContent = message ?? "";
	el.hidden = !message;
}

// --- Theme, as on the dashboard ---

let theme = readStoredTheme();

function applyTheme() {
	const root = document.documentElement;
	if (theme === "auto") {
		delete root.dataset.theme;
	} else {
		root.dataset.theme = theme;
	}
	document.querySelector("[data-action=theme]").textContent = `Theme: ${theme}`;
}

document.querySelector("[data-action=theme]").addEventListener("click", () => {
	theme = THEMES[(THEMES.indexOf(theme) + 1) % THEMES.length];
	writeStoredTheme(theme);
	applyTheme();
});
applyTheme();

// --- The new crawl form ---

const form = $("new-crawl");
const iaSettings = $("ia-settings");

/** The values of the archive.org settings, for iaArgs(). */
function iaValues() {
	const values = {};
	for (const el of iaSettings.elements) {
		if (el.name) {
			values[el.name] = el.type === "checkbox" ? el.checked : el.value;
		}
	}
	return values;
}

function formValues() {
	const values = {};
	for (const el of form.elements) {
		if (!el.name) {
			continue;
		}
		values[el.name] = el.type === "checkbox" ? el.checked : el.value;
	}
	values.igsets = [...form.querySelectorAll("input[data-igset]:checked")].map((el) => el.dataset.igset);
	values.ia = iaValues();
	return values;
}

function updatePreview() {
	const values = formValues();
	const { options, urls } = buildArgs(values);
	$("preview").textContent = commandLine(options, urls, values.extra);
}

form.addEventListener("input", updatePreview);
iaSettings.addEventListener("input", updatePreview);
iaSettings.addEventListener("submit", (event) => event.preventDefault());
form.addEventListener("submit", async (event) => {
	event.preventDefault();
	const values = formValues();
	const { options, urls } = buildArgs(values);
	const button = form.querySelector("button[type=submit]");
	button.disabled = true;
	try {
		const { n } = await api("POST", "/api/start", { options, urls, extra: values.extra });
		showError($("start-error"), "");
		form.elements.urls.value = "";
		form.elements.inputFile.value = "";
		updatePreview();
		await pollNow();
		// On a phone, the crawls are far below the form.
		if (matchMedia("(width < 700px)").matches) {
			cards.get(n)?.el.scrollIntoView();
		}
	} catch (e) {
		showError($("start-error"), e.message);
	} finally {
		button.disabled = false;
	}
});

$("resume-crawl").addEventListener("submit", async (event) => {
	event.preventDefault();
	const f = event.target;
	const dir = `--dir=${f.elements.dir.value.trim()}`;
	const action = event.submitter?.value ?? "resume";
	if (action === "upload-delete" && !confirmDelete(f.elements.dir.value.trim())) {
		return;
	}
	const options = action === "resume"
		? ["--resume", dir]
		: ["--upload-only", dir, ...uploadArgs(iaValues(), action === "upload-delete")];
	try {
		await api("POST", "/api/start", { options, urls: [], extra: f.elements.extra.value });
		showError($("resume-error"), "");
		await pollNow();
	} catch (e) {
		showError($("resume-error"), e.message);
	}
});

/** Ask before an upload that deletes the crawl's files. */
function confirmDelete(dir) {
	return confirm(
		`Upload the crawl in ${dir} to archive.org, and delete each of its WARCs, meta WARC and CDX ` +
		"from the disk as soon as archive.org has it?\n\nFiles that fail to upload are kept. " +
		"The rest of the crawl directory (its URL queue and control files) is kept.",
	);
}

// --- archive.org keys ---

async function loadIa() {
	let ia;
	try {
		ia = await api("GET", "/api/ia");
	} catch (e) {
		showBanner(e.message);
		return;
	}
	const keys = $("ia-keys");
	keys.textContent = ia.source
		? `Keys: from ${ia.source}`
		: `Keys: ${ia.problem}. Log in below to upload.`;
	keys.classList.toggle("job-info-fatal", !ia.source);
	$("ia-save-path").textContent = ia.save_path ?? "(no home directory)";
	if (!ia.source) {
		$("ia-login").open = true;
	}
}

for (const id of ["ia-login-form", "ia-keys-form"]) {
	$(id).addEventListener("submit", async (event) => {
		event.preventDefault();
		const f = event.target;
		const body = {};
		for (const el of f.elements) {
			if (el.name) {
				body[el.name] = el.value;
			}
		}
		const button = f.querySelector("button");
		button.disabled = true;
		try {
			await api("POST", "/api/ia/login", body);
			showError($("ia-login-error"), "");
			f.reset();
			$("ia-login").open = false;
			await loadIa();
		} catch (e) {
			showError($("ia-login-error"), e.message);
		} finally {
			button.disabled = false;
		}
	});
}

// --- Server info and the dashboard ---

async function loadInfo(first) {
	let info;
	try {
		info = await api("GET", "/api/info");
	} catch (e) {
		showBanner(e.message);
		return;
	}
	if (first) {
		$("version").textContent = `v${info.version}`;
		$("version").title = "grab-site version";
		$("cwd").textContent = info.cwd;
		const box = $("igsets");
		for (const name of info.ignore_sets) {
			const label = document.createElement("label");
			const input = document.createElement("input");
			input.type = "checkbox";
			input.dataset.igset = name;
			label.append(input, ` ${name}`);
			box.append(label);
		}
	}
	const link = $("dashboard-link");
	link.hidden = !(info.dashboard_url && info.dashboard_up);
	if (info.dashboard_url) {
		link.href = info.dashboard_url;
	}
	const state = $("dashboard-state");
	state.hidden = info.dashboard_up;
	state.textContent = "Dashboard: gs-server is not running";
	$("start-gs-server").hidden = info.dashboard_up || !info.gs_server_available;
}

$("start-gs-server").addEventListener("click", async () => {
	try {
		await api("POST", "/api/gs-server");
		setTimeout(() => loadInfo(false), 700);
	} catch (e) {
		showBanner(e.message);
	}
});

// --- Crawls ---

const cards = new Map(); // job number -> { el, job, lastSeq, log }

/** The status after the URL, in the words of the dashboard's stats line. */
function statusText(job) {
	const time = new Date(job.started_at * 1000).toTimeString().slice(0, 5);
	const what = job.kind === "upload" ? "upload" : "crawl";
	switch (job.state) {
		case "running":
			return `${what} running since ${time}`;
		case "stopping":
			return `${what} stopping after the current downloads…`;
		case "finished":
			return `${what} finished; started ${time}`;
		case "killed":
			return `${what} killed; started ${time}`;
		default:
			return job.exit_code === null
				? `${what} failed; started ${time}`
				: `${what} failed with exit code ${job.exit_code}; started ${time}`;
	}
}

/** The colors of the dashboard's stats line. */
const INFO_CLASS = {
	finished: "job-info-done",
	failed: "job-info-fatal",
	killed: "job-info-aborted",
};

function makeCard(job) {
	const el = $("job-template").content.firstElementChild.cloneNode(true);
	const card = { el, job, lastSeq: null, log: el.querySelector(".log") };
	el.addEventListener("click", (event) => {
		const action = event.target.closest("button[data-action]")?.dataset.action;
		if (action) {
			act(card, action, event.target);
		}
	});
	el.querySelector(".controls").addEventListener("toggle", (event) => {
		if (event.target.open) {
			loadControls(card);
		}
	});
	$("logs").prepend(el);
	return card;
}

function updateCard(card, job) {
	card.job = job;
	const { el } = card;
	const info = el.querySelector(".job-info");
	info.classList.remove(...Object.values(INFO_CLASS));
	if (INFO_CLASS[job.state]) {
		info.classList.add(INFO_CLASS[job.state]);
	}
	el.dataset.state = job.state;
	el.querySelector(".status").textContent = statusText(job);
	el.querySelector(".label").textContent = job.label;
	el.querySelector(".job-ident").textContent = job.ident ?? `#${job.n}`;
	el.querySelector(".dir").textContent = job.dir;
	el.querySelector(".command").textContent = job.command;
	const running = job.state === "running" || job.state === "stopping";
	const upload = job.kind === "upload";
	el.querySelector("[data-action=stop]").hidden = upload || job.state !== "running";
	el.querySelector("[data-action=kill]").hidden = !running;
	el.querySelector("[data-action=upload]").hidden = upload || job.state !== "finished";
	el.querySelector("[data-action=upload-delete]").hidden = upload || job.state !== "finished";
	const resume = el.querySelector("[data-action=resume]");
	resume.hidden = running || job.state === "finished";
	resume.textContent = upload ? "Retry" : "Resume";
	resume.title = upload ? "Upload again the files that were not uploaded" : "Run the crawl again with --resume";
	el.querySelector(".controls").hidden = upload;
	el.querySelector("[data-action=dismiss]").hidden = running;
}

async function act(card, action, button) {
	const errorEl = card.el.querySelector(".job-error");
	const n = card.job.n;
	if (action === "kill" && !confirm(`Kill crawl ${n} now, without waiting for its downloads? --resume can continue it later.`)) {
		return;
	}
	if (action === "upload-delete" && !confirmDelete(card.job.dir)) {
		return;
	}
	button.disabled = true;
	try {
		if (action === "save-controls") {
			await saveControls(card);
		} else if (action === "upload" || action === "upload-delete") {
			const options = uploadArgs(iaValues(), action === "upload-delete");
			await api("POST", `/api/jobs/${n}/upload`, { options });
		} else {
			await api("POST", `/api/jobs/${n}/${action}`);
		}
		showError(errorEl, "");
		await pollNow();
	} catch (e) {
		showError(errorEl, e.message);
	} finally {
		button.disabled = false;
	}
}

async function loadControls(card) {
	const errorEl = card.el.querySelector(".job-error");
	try {
		const c = await api("GET", `/api/jobs/${card.job.n}/controls`);
		const box = card.el.querySelector(".controls");
		box.querySelector("[name=delay]").value = c.delay ?? "";
		box.querySelector("[name=concurrency]").value = c.concurrency ?? "";
		box.querySelector("[name=ignores]").value = c.ignores ?? "";
		showError(errorEl, c.exists ? "" : "The crawl directory does not exist yet.");
	} catch (e) {
		showError(errorEl, e.message);
	}
}

async function saveControls(card) {
	const box = card.el.querySelector(".controls");
	const body = { ignores: box.querySelector("[name=ignores]").value };
	for (const name of ["delay", "concurrency"]) {
		const value = box.querySelector(`[name=${name}]`).value.trim();
		if (value !== "") {
			body[name] = value;
		}
	}
	await api("POST", `/api/jobs/${card.job.n}/controls`, body);
	const saved = box.querySelector(".saved");
	saved.hidden = false;
	setTimeout(() => {
		saved.hidden = true;
	}, 2000);
}

async function loadLog(card) {
	const query = card.lastSeq === null ? "" : `?after=${card.lastSeq}`;
	const data = await api("GET", `/api/jobs/${card.job.n}/log${query}`);
	if (!data.lines.length) {
		return;
	}
	const log = card.log;
	const atBottom = log.scrollTop + log.clientHeight >= log.scrollHeight - 4;
	const fragment = document.createDocumentFragment();
	for (const [seq, fromStderr, text] of data.lines) {
		const line = document.createElement("div");
		line.textContent = text;
		// As the dashboard shows them: fetches plain, messages shaded.
		let kind = "line-stdout";
		if (fromStderr) {
			kind = /^(ERROR|CRITICAL)/.test(text) ? "line-error" : "line-warning";
		} else if (/^(https?:\/\/|\s)/.test(text)) {
			kind = "";
		}
		line.className = `line ${kind}`;
		fragment.append(line);
		card.lastSeq = seq;
	}
	log.append(fragment);
	while (log.childElementCount > LOG_LINES) {
		log.firstElementChild.remove();
	}
	if (atBottom) {
		log.scrollTop = log.scrollHeight;
	}
}

/** The refresh that is under way, if any. */
let polling = null;

/** Refresh the crawls, unless that is under way already. */
function poll() {
	polling ??= refresh().finally(() => {
		polling = null;
	});
	return polling;
}

/** Refresh the crawls so that they show what was just done. */
async function pollNow() {
	// A refresh that is under way may have asked before that.
	await polling;
	await poll();
}

async function refresh() {
	try {
		const { jobs } = await api("GET", "/api/jobs");
		showBanner("");
		const seen = new Set();
		for (const job of jobs) {
			seen.add(job.n);
			let card = cards.get(job.n);
			if (!card) {
				card = makeCard(job);
				cards.set(job.n, card);
			}
			updateCard(card, job);
			if (job.last_seq !== null && job.last_seq !== card.lastSeq) {
				await loadLog(card);
			}
		}
		for (const [n, card] of cards) {
			if (!seen.has(n)) {
				card.el.remove();
				cards.delete(n);
			}
		}
		$("no-crawls").hidden = cards.size > 0;
		const crawls = jobs.filter((j) => j.kind !== "upload").length;
		$("num-jobs").textContent = `${crawls} ${crawls === 1 ? "crawl" : "crawls"}`;
	} catch (e) {
		showBanner(e.message);
	}
}

if (!TOKEN) {
	showBanner("This address has no token. Open the address that grab-site --gui printed.");
} else {
	updatePreview();
	loadInfo(true);
	loadIa();
	poll();
	setInterval(poll, POLL_MS);
	setInterval(() => loadInfo(false), INFO_MS);
}

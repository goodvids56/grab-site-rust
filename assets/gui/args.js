// Turns the values of the grab-site --gui form into grab-site arguments.
// Kept free of the DOM so tests/js/gui-args.test.mjs can run it in node.

// grab-site's defaults; a field left at its default adds no option.
export const DEFAULTS = Object.freeze({
	concurrency: "2",
	delay: "0",
	level: "inf",
	pageRequisitesLevel: "5",
	maxContentLength: "-1",
	warcMaxSize: "5368709120",
});

const FLAGS = [
	["one", "--1"],
	["noGlobalIgset", "--no-global-igset"],
	["noOffsiteLinks", "--no-offsite-links"],
	["noVideo", "--no-video"],
	["noSitemaps", "--no-sitemaps"],
	["noDupespotter", "--no-dupespotter"],
	["igon", "--igon"],
	["debug", "--debug"],
];

const VALUES = [
	["concurrency", "concurrency"],
	["delay", "delay"],
	["level", "level"],
	["pageRequisitesLevel", "page-requisites-level"],
	["maxContentLength", "max-content-length"],
	["warcMaxSize", "warc-max-size"],
	["inputFile", "input-file"],
	["dir", "dir"],
	["finishedWarcDir", "finished-warc-dir"],
	["importIgnores", "import-ignores"],
	["ua", "ua"],
];

/**
 * The --ia-* options for archive.org settings: the item, its metadata, which
 * files to upload, and what to do after. Shared by crawls started with
 * --upload-to-ia and by uploads of finished crawls (--upload-only).
 */
export function iaArgs(ia = {}) {
	const options = [];
	const one = (name, value) => {
		value = String(value ?? "").trim();
		if (value) {
			options.push(`--ia-${name}=${value}`);
		}
	};
	one("item", ia.item);
	for (const c of String(ia.collections ?? "").split(/[\s,]+/).filter(Boolean)) {
		options.push(`--ia-collection=${c}`);
	}
	one("title", ia.title);
	one("description", ia.description);
	one("mediatype", ia.mediatype);
	for (const subject of String(ia.subjects ?? "").split(",").map((x) => x.trim()).filter(Boolean)) {
		options.push(`--ia-subject=${subject}`);
	}
	const files = ["warc", "meta", "cdx"].filter((f) => ia[f] ?? true);
	if (files.length < 3) {
		options.push(`--ia-files=${files.join(",")}`);
	}
	if (ia.derive === false) {
		options.push("--no-ia-derive");
	}
	if (ia.deleteAfterUpload) {
		options.push("--ia-delete-after-upload");
	}
	return options;
}

/**
 * The --ia-* options for uploading a finished crawl (--upload-only); with
 * deleteAfter, each file is deleted once archive.org has it.
 */
export function uploadArgs(ia = {}, deleteAfter = false) {
	return iaArgs({ ...ia, deleteAfterUpload: Boolean(ia.deleteAfterUpload || deleteAfter) });
}

/** Split the start URL box: one or more URLs per line, separated by spaces. */
export function splitUrls(text) {
	return String(text ?? "").split(/\s+/).filter(Boolean);
}

/**
 * The box of ignore set URLs, for --igsets: separated by spaces, new lines or
 * commas. A comma inside a URL is escaped, as commas separate ignore sets.
 */
export function splitIgsetUrls(text) {
	return String(text ?? "")
		.split(/\s+|,+(?=https?:\/\/)/i)
		.map((url) => url.replace(/^,+|,+$/g, "").replaceAll(",", "%2C"))
		.filter(Boolean);
}

/** The patterns in the box of the crawl's own ignores, one per line. */
export function splitIgnores(text) {
	return String(text ?? "")
		.split(/\r?\n/)
		.filter((line) => line.trim() && !line.trim().startsWith("#"));
}

/**
 * The options and start URLs for a form's values. Every option is written
 * as --name=value, so a value that starts with "-" is never taken for an option.
 */
export function buildArgs(form) {
	const options = [];
	for (const [key, name] of VALUES) {
		const value = String(form[key] ?? "").trim();
		if (value !== "" && value !== DEFAULTS[key]) {
			options.push(`--${name}=${value}`);
		}
	}
	const igsets = [...(form.igsets ?? []).filter(Boolean), ...splitIgsetUrls(form.igsetUrls)];
	if (igsets.length) {
		options.push(`--igsets=${igsets.join(",")}`);
	}
	for (const pattern of splitIgnores(form.ignores)) {
		options.push(`--ignore=${pattern}`);
	}
	for (const [key, flag] of FLAGS) {
		if (form[key]) {
			options.push(flag);
		}
	}
	if (form.uploadToIa) {
		options.push("--upload-to-ia", ...iaArgs(form.ia));
		if (form.ia?.atEnd) {
			options.push("--ia-upload-at-end");
		}
	}
	return { options, urls: splitUrls(form.urls) };
}

/** Quote a word for a POSIX shell, only when it needs quoting. */
export function shellQuote(word) {
	if (/^[A-Za-z0-9_\-+=.,/:@%]+$/.test(word)) {
		return word;
	}
	return `'${word.replaceAll("'", `'\\''`)}'`;
}

/** The command line a form stands for, for showing on the page. */
export function commandLine(options, urls, extra = "") {
	const words = ["grab-site", ...options.map(shellQuote)];
	if (extra.trim()) {
		words.push(extra.trim());
	}
	if (urls.some((u) => u.startsWith("-"))) {
		words.push("--");
	}
	words.push(...urls.map(shellQuote));
	return words.join(" ");
}

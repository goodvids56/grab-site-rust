grab-site
=========

[![Tests][ci-image]][ci-url]

grab-site is an easy preconfigured web crawler designed for backing up websites.
Give grab-site a URL and it will recursively crawl the site and write
[WARC files](https://www.archiveteam.org/index.php?title=The_WARC_Ecosystem).
grab-site 4 is a Rust rewrite with its own crawl engine; earlier versions used
[wpull](https://github.com/chfoo/wpull) for crawling.

grab-site gives you

*	a dashboard with all of your crawls, showing which URLs are being
	grabbed, how many URLs are left in the queue, and more.

*	the ability to add ignore patterns when the crawl is already running.
	This allows you to skip the crawling of junk URLs that would
	otherwise prevent your crawl from ever finishing.  See below.

*	an extensively tested default ignore set ([global](ignore_sets/global))
	as well as additional (optional) ignore sets for forums, reddit, etc.

*	duplicate page detection: links are not followed on pages whose
	content duplicates an already-seen page.

The URL queue is kept on disk instead of in memory.  If you're really lucky,
grab-site will manage to crawl a site with ~10M pages.

![dashboard screenshot](https://raw.githubusercontent.com/goodvids56/grab-site-rust/master/images/dashboard.png)

Note: if you have any problems whatsoever installing or getting grab-site to run,
please [file an issue](https://github.com/goodvids56/grab-site-rust/issues) - thank you!

grab-site 4 is written in Rust. It is four self-contained programs
(`grab-site`, `gs-server`, `gs-dump-urls` and `gs-ia-upload`) with no runtime dependencies:
no Python, no libxml2, no re2. The dashboard, ignore sets and default cookies are
compiled into the binaries. It crawls about 30-40 times faster than grab-site 3,
with less than half the memory (see [BENCHMARKS.md](BENCHMARKS.md)).
grab-site 3 and earlier were written in Python on top
of wpull; crawl directories made by grab-site 3 can still be resumed and inspected
(see [Upgrading from grab-site 3](#upgrading-from-grab-site-3)).

**Contents**

- [Install a pre-built binary](#install-a-pre-built-binary)
- [Build from source (Linux, macOS, Windows)](#build-from-source-linux-macos-windows)
- [Running on Windows](#running-on-windows)
- [Running on Android](#running-on-android)
- [Run with Docker](#run-with-docker)
- [Upgrade an existing install](#upgrade-an-existing-install)
- [Upgrading from grab-site 3](#upgrading-from-grab-site-3)
- [Usage](#usage)
  - [`grab-site` options, ordered by importance](#grab-site-options-ordered-by-importance)
  - [Warnings](#warnings)
  - [Tips for specific websites](#tips-for-specific-websites)
- [Starting crawls from a web page (`--gui`)](#starting-crawls-from-a-web-page---gui)
- [Uploading to archive.org](#uploading-to-archiveorg)
- [Changing ignores during the crawl](#changing-ignores-during-the-crawl)
- [Inspecting the URL queue](#inspecting-the-url-queue)
- [Preventing a crawl from queuing any more URLs](#preventing-a-crawl-from-queuing-any-more-urls)
- [Stopping a crawl](#stopping-a-crawl)
- [Advanced `gs-server` options](#advanced-gs-server-options)
- [Viewing the content in your WARC archives](#viewing-the-content-in-your-warc-archives)
- [Inspecting WARC files in the terminal](#inspecting-warc-files-in-the-terminal)
- [Automatically pausing grab-site processes when free disk is low](#automatically-pausing-grab-site-processes-when-free-disk-is-low)
- [Development](#development)
- [Thanks](#thanks)
- [Help](#help)



Install a pre-built binary
---

Download the archive for your platform (Linux x86_64 or aarch64, macOS on Apple
silicon, Windows x86_64) from the [releases page](https://github.com/goodvids56/grab-site-rust/releases),
then put the four programs on your `PATH`:

```
tar xzf grab-site-*.tar.gz
cp grab-site-*/grab-site grab-site-*/gs-server grab-site-*/gs-dump-urls grab-site-*/gs-ia-upload ~/.local/bin/
```

On Windows, run `grab-site-*-windows-setup.exe`. It installs the programs for
your user (no administrator needed) in a folder you can choose, adds them to your
`PATH`, and puts a *grab-site* shortcut in the Start menu that opens
[the page for starting crawls](#starting-crawls-from-a-web-page---gui) and keeps
crawls in `%USERPROFILE%\grab-site`. The installer is not signed, so Windows
SmartScreen may warn about it: choose *More info*, then *Run anyway*. Without the
installer, extract the `.zip` (in PowerShell: `Expand-Archive grab-site-*.zip`)
and add the folder holding `grab-site.exe`, `gs-server.exe`,
`gs-dump-urls.exe` and `gs-ia-upload.exe` to your `PATH`, or run them from that folder.

![the Windows installer: choosing the folder, and updating](https://raw.githubusercontent.com/goodvids56/grab-site-rust/master/images/windows-installer.png)


Build from source (Linux, macOS, Windows)
---

Install Rust with [rustup](https://rustup.rs/) (Rust 1.85 or newer), and a C
compiler (`build-essential` on Debian/Ubuntu, the Xcode command line tools on
macOS, the Visual Studio C++ build tools on Windows, which rustup offers to
install) for the bundled SQLite and LMDB. Then, as a **non-root** user:

```
cargo install --locked --git https://github.com/goodvids56/grab-site-rust
```

This puts `grab-site`, `gs-server`, `gs-dump-urls` and `gs-ia-upload` in `~/.cargo/bin`
(`%USERPROFILE%\.cargo\bin` on Windows), which rustup adds to your `PATH`.


Running on Windows
---

grab-site runs natively on Windows 10 and later; WSL is not needed. Everything
in this README works the same way, with these differences:

- Set environment variables such as `GRAB_SITE_PORT` with
  `$env:GRAB_SITE_PORT = "29001"` in PowerShell, or `set GRAB_SITE_PORT=29001`
  in `cmd.exe`.
- Ctrl+C stops a crawl after the current downloads, as on Linux. Ctrl+Break,
  closing the console window, logging off or shutting down stops it
  immediately, like SIGTERM; `--resume` fetches the interrupted URLs again.
- To create the control files that `touch` creates elsewhere, use
  `New-Item DIR\stop` in PowerShell, or `type nul > DIR\stop` in `cmd.exe`.
  Control files such as `DIR\ignores` may be edited with any editor, including
  Notepad; Windows line endings are fine.
- The sample script for pausing crawls when the disk fills up is
  [`extra_docs/pause_resume_grab_sites.ps1`](extra_docs/pause_resume_grab_sites.ps1).
- `grab-site --gui` gives you a page in your browser for starting and
  stopping crawls, if you'd rather not use PowerShell; see
  [Starting crawls from a web page](#starting-crawls-from-a-web-page---gui).
- Windows Defender and other virus scanners can slow a crawl down a lot while
  they scan every WARC and database write. Consider excluding the folder you
  crawl into.


Running on Android
---

The Android app holds all four programs, and runs on 64-bit phones and tablets
with Android 8.0 or later.  Download `grab-site-*-android.apk` from the
[releases page](https://github.com/goodvids56/grab-site-rust/releases) and open
it.  The app has three tabs:

*	**Crawls**: the page of [`grab-site --gui`](#starting-crawls-from-a-web-page---gui),
	for starting, watching, stopping, resuming and uploading crawls.
*	**Dashboard**: the `gs-server` dashboard, with every running crawl.  Turn
	it off with *Run the dashboard* in the **More** menu.
*	**CLI**: a command line with `grab-site`, `gs-server`, `gs-dump-urls`,
	`gs-ia-upload` and Android's own `sh`, `ls`, `rm` and so on.  The Ctrl-C
	button stops a crawl after its current downloads.  It is not a full terminal:
	programs that draw on the whole screen don't work in it.

<img src="https://raw.githubusercontent.com/goodvids56/grab-site-rust/master/images/android-crawls.png" width="200" alt="the Crawls tab"> <img src="https://raw.githubusercontent.com/goodvids56/grab-site-rust/master/images/android-crawl.png" width="200" alt="a finished crawl in the Crawls tab"> <img src="https://raw.githubusercontent.com/goodvids56/grab-site-rust/master/images/android-dashboard.png" width="200" alt="the Dashboard tab"> <img src="https://raw.githubusercontent.com/goodvids56/grab-site-rust/master/images/android-cli.png" width="200" alt="the CLI tab">

Crawls go on while the app is in the background or the screen is off; a
notification shows how many are running and has a Stop button.  If Android
stops the app anyway (some phones do this to save battery; exempt grab-site
from battery optimization in the system settings), continue the crawl under
*Resume or upload a crawl* with its directory's name, or with `--resume`.

Crawls are kept in the app's own storage, which is **deleted when you uninstall
the app**.  *Crawl files* in the **More** menu opens them in Android's Files
app, where you can copy WARCs elsewhere, edit a crawl's control files, or delete
crawls.

<img src="https://raw.githubusercontent.com/goodvids56/grab-site-rust/master/images/android-files.png" width="200" alt="the crawl directories in the Files app"> <img src="https://raw.githubusercontent.com/goodvids56/grab-site-rust/master/images/android-termux.png" width="200" alt="the command for Termux">

### Termux

grab-site also runs in [Termux](https://termux.dev/), in any of these ways:

*	If you have the app, choose *Use in Termux…* in its **More** menu, and
	paste the command it gives you into Termux.  This copies the four programs
	out of the app into `$PREFIX/bin`; do it again after updating the app.
*	Without the app, download `grab-site-*-aarch64-linux-android.tar.gz` from
	the releases page, then extract it and copy the programs to `$PREFIX/bin`:

	```
	tar xzf grab-site-*-aarch64-linux-android.tar.gz
	cp grab-site-*-aarch64-linux-android/g* $PREFIX/bin/
	```

*	Or build from source: `pkg install rust clang`, then the `cargo install`
	command [above](#build-from-source-linux-macos-windows), and add
	`~/.cargo/bin` to your `PATH`.

Everything in this README then works as on Linux.  Crawls in Termux show up on
the app's dashboard while the app is running, because both use port 29000; or
run `gs-server` in Termux and open <http://127.0.0.1:29000/>.  Run
`termux-wake-lock` before a long crawl so that it goes on with the screen off.


Run with Docker
---

A prebuilt image is published to the GitHub Container Registry
(`ghcr.io/goodvids56/grab-site-rust`) from the `master` branch; version tags are
published too.  It includes `grab-site`, `gs-server`, `gs-dump-urls` and `gs-ia-upload`.

Crawl output goes in the container's `/data` directory, so mount a host
directory there.  The container runs as UID 1000, so make sure that user can
write to it:

```
mkdir -p crawls
docker run --rm -u "$(id -u):$(id -g)" -v "$PWD/crawls:/data" \
    ghcr.io/goodvids56/grab-site-rust https://example.com/
```

The image's entrypoint is `grab-site`, so any `grab-site` option can follow the
image name (see [Usage](#usage)).

To use the dashboard, start `gs-server` in its own container and point the
crawls at it with `GRAB_SITE_HOST`:

```
docker network create grab-site
docker run -d --name gs-server --network grab-site -p 29000:29000 \
    --entrypoint gs-server ghcr.io/goodvids56/grab-site-rust
docker run --rm --network grab-site -e GRAB_SITE_HOST=gs-server \
    -u "$(id -u):$(id -g)" -v "$PWD/crawls:/data" \
    ghcr.io/goodvids56/grab-site-rust https://example.com/
```

Then open <http://127.0.0.1:29000/>.  `gs-server` listens on all interfaces
inside the container; use `-p 127.0.0.1:29000:29000` to keep the dashboard
reachable only from your own machine.

To build the image yourself:

```
docker build -t grab-site .
```

To change ignores or the delay of a running crawl, edit the files in that crawl's
directory under `crawls/` on the host, as described in
[Changing ignores during the crawl](#changing-ignores-during-the-crawl).  To
stop a crawl gracefully, run it with `-it` and press ctrl-c.  `docker stop`
sends SIGTERM, which stops the crawl immediately instead.



Upgrade an existing install
---

Download a newer release, or run the `cargo install` command above again.
On Windows, run the newer `grab-site-*-windows-setup.exe`: it finds the installed
version and updates it, keeping your crawls and settings.  On Android, open the
newer `.apk`.

After upgrading, stop `gs-server` with `kill` or ctrl-c, then start it again.
Existing `grab-site` crawls will automatically reconnect to the new server.



Upgrading from grab-site 3
---

The crawl directory layout is unchanged: the URL queue is still `DIR/wpull.db`
(same schema), the duplicate page database is still the LMDB `DIR/dupes_db`, and
the control files are the same. So `gs-dump-urls` reads grab-site 3 crawls, and
`grab-site --resume` continues them. `gs-server` speaks the same protocol, so a
grab-site 4 dashboard shows grab-site 3 crawls and the other way around.

What changed:

*	grab-site has its own crawl engine instead of wpull, so `--wpull-args`
	accepts only the wpull options that make sense for it (listed under
	[`--wpull-args`](#grab-site-options-ordered-by-importance)); anything else is
	an error instead of being passed on.
*	`--debug`: print a lot of debug information.

*	`--help`: print help text.

### Resuming an interrupted crawl

If a crawl was interrupted (machine reboot, killed process, crash), continue it
with `--resume` and the same `--dir` it was started with:

```
grab-site --dir=/path/to/DIR --resume
```

Resuming reuses the crawl's URL queue (`DIR/wpull.db`), so URLs that were
already fetched are not fetched again and URLs that were in flight are retried.
New WARC segments are written next to the existing ones, and control files such
as `ignores` and `delay` are kept as you last edited them.

`START_URL`, `--input-file` and `--id` are read from `DIR`, so do not pass them.
Options that are not stored in `DIR` (`--level`, `--page-requisites-level`,
`--ua`, `--warc-max-size`, `--wpull-args`, `--finished-warc-dir`, the
`--upload-to-ia` options, ...) must be
repeated if you used non-default values.  Crawls started before `--resume`
existed can be resumed too, as long as `DIR` still has its `wpull.db` and a `.cdx` file.

### Ignore sets from URLs

Besides the names of the [included ignore sets](ignore_sets), `--igsets` takes
`http://` and `https://` URLs of text files, such as a list you share between
crawls:

```
grab-site --igsets=forums,https://example.com/my-ignores.txt https://example.net/
```

The file has one [regular expression](https://docs.rs/regex/latest/regex/#syntax)
per line, like the [included ones](ignore_sets/forums); blank lines and lines
that start with `#` are skipped.  Link to the raw text, not to a web page that
shows it (on GitHub, use the "Raw" link).  Write a comma inside a URL as `%2C`.

The file is downloaded once, before the crawl begins, and kept in
`DIR/igsets_from_urls/`, which `--resume` uses.

To give a crawl its own ignores from the start, use `--ignore=REGEX` (more than
once for more patterns), or `--import-ignores=FILE` for a local file.  With
`--no-global-igset`, only the ignores you chose are used.

### Warnings

If you pay no attention to your crawls, a crawl may head down some infinite bot
trap and stay there forever.  The site owner may eventually notice high CPU use
or log activity, then IP-ban you.

grab-site does not respect `robots.txt` files, because they frequently
[whitelist only approved robots](https://github.com/robots.txt),
[hide pages embarrassing to the site owner](https://web.archive.org/web/20140401024610/http://www.thecrimson.com/robots.txt),
or block image or stylesheet resources needed for proper archival.
[See also](https://www.archiveteam.org/index.php?title=Robots.txt).
Because of this, very rarely you might run into a robot honeypot and receive
an abuse@ complaint.  Your host may require a prompt response to such a complaint
for your server to stay online.  Therefore, we recommend against crawling the
web from a server that hosts your critical infrastructure.

Don't run grab-site on GCE (Google Compute Engine); as happened to me, your
entire API project may get nuked after a few days of crawling the web, with
no recourse.  Good alternatives include OVH ([OVH](https://www.ovh.com/us/dedicated-servers/),
[So You Start](https://www.soyoustart.com/us/essential-servers/),
[Kimsufi](https://www.kimsufi.com/us/en/index.xml)), and online.net's
[dedicated](https://www.online.net/en/dedicated-server) and
[Scaleway](https://www.scaleway.com/) offerings.

### Tips for specific websites

#### Website requiring login / cookies

Log in to the website in Chrome or Firefox.  Use the cookies.txt extension
[for Chrome](https://github.com/daftano/cookies.txt) or
[for Firefox](https://addons.mozilla.org/en-US/firefox/addon/cookies-txt/)
extension to copy Netscape-format cookies.  Paste the cookies data into a new
file.  Start grab-site with `--wpull-args=--load-cookies=ABSOLUTE_PATH_TO_COOKIES_FILE`.

#### Static websites; WordPress blogs; Discourse forums

The defaults usually work fine.

#### Blogger / blogspot.com blogs

The defaults work fine except for blogs with a JavaScript-only Dynamic Views theme.

Some blogspot.com blogs use "[Dynamic Views](https://support.google.com/blogger/answer/1229061?hl=en)"
themes that require JavaScript and serve absolutely no HTML content.  In rare
cases, you can get JavaScript-free pages by appending `?m=1`
([example](https://happinessbeyondthought.blogspot.com/?m=1)).  Otherwise, you
can archive parts of these blogs through Google Cache instead
([example](https://webcache.googleusercontent.com/search?q=cache:http://blog.datomic.com/))
or by using https://archive.is/ instead of grab-site.

#### Tumblr blogs

Either don't crawl from Europe (because tumblr redirects to a GDPR `/privacy/consent` page), or add `Googlebot` to the user agent:

```
--ua "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:64.0) Gecko/20100101 Firefox/70.0 but not really nor Googlebot/2.1"
```

Use [`--igsets=singletumblr`](ignore_sets/singletumblr)
to avoid crawling the homepages of other tumblr blogs.

If you don't care about who liked or reblogged a post, add `\?from_c=` to the
crawl's `ignores`.

Some tumblr blogs appear to require JavaScript, but they are actually just
hiding the page content with CSS.  You are still likely to get a complete crawl.
(See the links in the page source for https://X.tumblr.com/archive).

#### Subreddits

Use [`--igsets=reddit`](ignore_sets/reddit)
and add a `/` at the end of the URL to avoid crawling all subreddits.

When crawling a subreddit, you **must** get the casing of the subreddit right
for the recursive crawl to work.  For example,

```
grab-site https://www.reddit.com/r/Oculus/ --igsets=reddit
```

will crawl only a few pages instead of the entire subreddit.  The correct casing is:

```
grab-site https://www.reddit.com/r/oculus/ --igsets=reddit
```

You can hover over the "Hot"/"New"/... links at the top of the page to see the correct casing.

#### Directory listings ("Index of ...")

Use `--no-dupespotter` to avoid triggering false positives on the duplicate
page detector.  Without it, the crawl may miss large parts of the directory tree.

#### Very large websites

Use `--no-offsite-links` to stay on the main website and avoid crawling linked pages on other domains.

#### Websites that are likely to ban you for crawling fast

Use `--concurrency=1 --delay=500-1500`.

#### MediaWiki sites with English language

Use [`--igsets=mediawiki`](ignore_sets/mediawiki).
Note that this ignore set ignores old page revisions.

#### MediaWiki sites with non-English language

You will probably have to add ignores with translated `Special:*` URLs based on
[ignore_sets/mediawiki](ignore_sets/mediawiki).

#### Forums that aren't Discourse

Forums require more manual intervention with ignore patterns.
[`--igsets=forums`](ignore_sets/forums)
is often useful for most forums, but you will have to add other ignore
patterns, including one to ignore individual-forum-post pages if there are
too many posts to crawl.  (Generally, crawling the thread pages is enough.)

#### GitHub issues / pull requests

Find the highest issue number from an issues page ([example](https://github.com/rust-lang/rust/issues)) and use:

```
grab-site --1 https://github.com/rust-lang/rust/issues/{1..30000}
```

This relies on your shell to expand the argument to thousands of arguments.
If there are too many arguments, you may have to write the URLs to a file
and use `grab-site -i` instead:

```
for i in {1..30000}; do echo https://github.com/rust-lang/rust/issues/$i >> .urls; done
grab-site --1 -i .urls
```

#### Websites whose domains have just expired but are still up at the webhost

Use a [DNS history](https://www.google.com/search?q=historical+OR+history+dns)
service to find the old IP address (the DNS "A" record) for the domain.  Add a
line to your `/etc/hosts` to point the domain to the old IP.  grab-site uses the system resolver, so it respects `/etc/hosts`.

#### twitter.com/user

Use [snscrape](https://github.com/JustAnotherArchivist/snscrape) to get a list
of tweets for a user.  Redirect `snscrape`'s output to a list of URLs with
`> urls` and pass this file to `grab-site --1 -i urls`.

Alternatively, use [webrecorder.io](https://webrecorder.io/) instead of
grab-site.  It has an autoscroll feature and you can download the WARCs.

Keep in mind that scrolling `twitter.com/user` returns a maximum of 3200 tweets,
while a [from:user](https://twitter.com/search?q=from%3Ainternetarchive&src=typd&f=realtime&qf=off&lang=en)
query can return more.



Starting crawls from a web page (`--gui`)
---

If you'd rather not use the command line, run

```
grab-site --gui
```

and grab-site opens a page in your web browser, in the dashboard's style,
where you can:

*	start crawls by filling in a form (start URLs or an input file, concurrency,
	delay, ignore sets, `--1` and the other options), and see the
	equivalent command line as you type;
*	watch each crawl's output, and stop it after its current downloads
	(like ctrl-c) or kill it right away;
*	change a running crawl's ignores, delay and concurrency (the
	[control files](#changing-ignores-during-the-crawl) in its directory);
*	resume a stopped, killed or failed crawl, or any crawl directory with
	`--resume`;
*	[upload to archive.org](#uploading-to-archiveorg): log in once (the keys
	are saved where `gs-ia-upload login` saves them), choose the item, its
	collections, title, description and subjects, and either upload while
	crawling or upload a finished crawl with its Upload button (which runs
	`grab-site --upload-only`), or with Upload and delete, which deletes each
	file from the disk once archive.org has it;
*	start `gs-server` if the dashboard isn't running yet, and open it.

![the grab-site --gui form](https://raw.githubusercontent.com/goodvids56/grab-site-rust/master/images/gui.png)

![crawls and an upload in grab-site --gui](https://raw.githubusercontent.com/goodvids56/grab-site-rust/master/images/gui-crawls.png)

Crawls run in the directory you started `grab-site --gui` in, as separate
`grab-site` processes, each in the directory grab-site would have chosen (or
the one you give).  Keep `grab-site --gui` running while you use the page.
Press ctrl-c to quit: running crawls are stopped after their current downloads
first (press ctrl-c again to quit right away), and a `gs-server` started from
the page is stopped too.

The page is served on `127.0.0.1` only, at an address with a secret token that
`grab-site --gui` prints, such as `http://127.0.0.1:45533/#token=...`; other
web sites and other users' browsers cannot start crawls through it.  Options:

*	`--gui-port=PORT`: listen on this port instead of any free one.

*	`--no-browser`: only print the address; open it yourself, for example
	when grab-site runs on another machine reached over `ssh -L`.



Uploading to archive.org
---

Like [ArchiveBot](https://wiki.archiveteam.org/index.php/ArchiveBot), grab-site
can upload its WARCs to an item on the [Internet Archive](https://archive.org/).
Add `--upload-to-ia`:

```
grab-site --upload-to-ia https://example.com/
```

Each WARC is uploaded as soon as it is finished (every `--warc-max-size` bytes),
while the crawl goes on; when the crawl is over, the last WARC, the meta WARC
holding the crawl log, and the CDX index follow.  grab-site waits for the
uploads before it exits; press ctrl-c to stop waiting.  Uploads are tried again
after network errors and archive.org's "slow down" answers.  Uploaded files are
listed in `DIR/ia_uploaded`.  If uploads were interrupted, `grab-site --resume
--upload-to-ia` (with the same `--ia-*` options) uploads the WARCs that were
missed, and `gs-ia-upload upload` can upload any file by hand.

To upload a crawl that is over, whether it ran without `--upload-to-ia` or
some of its uploads failed, use `--upload-only` with its directory:

```
grab-site --upload-only --dir=DIR --ia-item=my-crawl
```

This uploads the WARCs, the meta WARC and the CDX that are not listed in
`DIR/ia_uploaded` (choose with `--ia-files`), into `--ia-item`, or else the
item the crawl uploaded into, or else the default item; the other `--ia-*`
options work as with `--upload-to-ia`.  Run it again to retry files that
failed.  Add `--finished-warc-dir` if the crawl moved its WARCs there.  A crawl
that was interrupted must be finished with `--resume` first.

To free the disk space as you go, add `--ia-delete-after-upload`: each WARC,
meta WARC and CDX is deleted as soon as archive.org has it, both while
crawling with `--upload-to-ia` and with `--upload-only`.  A file whose upload
fails is kept, and the rest of the crawl directory (the URL queue, logs and
control files) is never deleted:

```
grab-site --upload-only --dir=DIR --ia-delete-after-upload
```

### Logging in

grab-site uses your archive.org account's S3 keys, which you can see at
<https://archive.org/account/s3.php>.  It looks for them in this order:

1.	the file given with `--ia-config FILE`;
2.	the `IA_ACCESS_KEY` and `IA_SECRET_KEY` environment variables;
3.	the `IA_EMAIL` and `IA_PASSWORD` environment variables, with which it
	logs in to archive.org to fetch the keys;
4.	the config file of the [`ia` tool](https://archive.org/developers/internetarchive/),
	`$IA_CONFIG_FILE`, `~/.config/internetarchive/ia.ini`, `~/.config/ia.ini`
	or `~/.ia`.  If you already ran `ia configure`, nothing else is needed.

The easiest way is to log in once with your email address and password:

```
gs-ia-upload login
```

which asks for them and saves the keys to `~/.config/internetarchive/ia.ini`
(readable only by you).  Keys and passwords are never taken from the command
line, because grab-site records its command line in every WARC.

grab-site finds the keys (logging in if needed) before it creates `DIR`, so
missing keys or a wrong password fail right away.  Keys that are present but
wrong are only noticed at the first upload; the crawl's files are then kept,
and the error says how to upload them later.

### Choosing the item and its metadata

| Option | Effect |
| --- | --- |
| `--ia-item ITEM` | The item to upload into, created if needed (default `webcrawl-{domain}-{datetime}`). |
| `--ia-collection NAME` | The collection; repeat for several (default `opensource_media`). |
| `--ia-title TITLE` | The title (default `Web Crawl {domain} {date} {time}`). |
| `--ia-description TEXT` | The description (default `Web crawl of {url} on {date} {time}`). |
| `--ia-subject SUBJECT` | A subject (keyword); repeat for several (default `Web Crawl` and `{domain}`). |
| `--ia-mediatype TYPE` | The media type (default `web`). |
| `--ia-meta KEY:VALUE` | Any other metadata field; repeat for several values. Replaces the default of the same key, such as `scanner`. |
| `--ia-files LIST` | Which files to upload: any of `warc`, `meta` and `cdx` (default all three). |
| `--ia-upload-at-end` | Upload nothing until the crawl is over. |
| `--no-ia-derive` | Don't ask archive.org to derive (index) the item after the last upload; by default it does. |
| `--ia-delete-after-upload` | Delete each local file once it is uploaded, to save disk space. |
| `--ia-tries NUM` | Tries per file before giving up (default 10; waits start at 30 s and double, up to 10 minutes). |
| `--ia-config FILE` | Read the keys from this ia.ini-style file. |

`--ia-item`, `--ia-title`, `--ia-description`, `--ia-subject` and the values
of `--ia-meta` may hold these placeholders:

| Placeholder | Example |
| --- | --- |
| `{url}`, the start URL | `https://www.example.com/` |
| `{domain}`, its host name | `www.example.com` |
| `{date}`, when the crawl started (UTC) | `2026-12-10` |
| `{time}`, when the crawl started (UTC) | `14:03:22` |
| `{datetime}`, both together | `20261210140322` |
| `{id}`, the crawl id | `3f2a9c1e7b0d4c55a1e2f3b4c5d6e7f8` |
| `{id8}`, its first 8 characters | `3f2a9c1e` |
| `{warc_name}`, the WARC files' base name | `www.example.com-2026-12-10-3f2a9c1e` |

For a crawl of a local `--input-file`, `{domain}` is the file's name.  In
`--ia-item`, characters that identifiers can't hold become `-`, and the
default item's domain is shortened if the identifier would be longer than
archive.org's 100 characters.

With no `--ia-*` options, a crawl of `https://www.example.com/` started at
14:03:22 UTC on 2026-12-10 goes into this item:

| Field | Value |
| --- | --- |
| identifier | `webcrawl-www.example.com-20261210140322` |
| mediatype | `web` |
| collection | `opensource_media` |
| title | `Web Crawl www.example.com 2026-12-10 14:03:22` |
| description | `Web crawl of https://www.example.com/ on 2026-12-10 14:03:22` |
| date | `2026-12-10` |
| subject | `Web Crawl`, `www.example.com` |
| scanner | `https://github.com/goodvids56/grab-site-rust (grab site rust) 4.1.0` (the running version) |

The item is remembered in `DIR/ia_item`, so `--resume` keeps uploading into
it.  An example with other settings:

```
grab-site --upload-to-ia --ia-item 'mysite-crawl-{domain}-{date}' \
    --ia-title 'Crawl of {domain}' --ia-subject 'web crawl' --ia-subject '{domain}' \
    --ia-meta language:eng --ia-delete-after-upload https://example.com/
```

Metadata is set when the first upload creates the item; later uploads to an
existing item don't change it.

Note that items in your own account are not added to the Wayback Machine:
only uploads to collections approved by archive.org are.  The WARCs can still
be downloaded and replayed (see
[Viewing the content in your WARC archives](#viewing-the-content-in-your-warc-archives)).

### `gs-ia-upload`

`gs-ia-upload upload` uploads files you already have, such as the WARCs in a
`--finished-warc-dir`.  It takes the same `--ia-*` options; `--ia-item` is
required, the title defaults to the item's name, and `{date}` and `{time}`
are when the upload started:

```
gs-ia-upload upload --ia-item my-item --ia-collection my_collection DIR/*.warc.gz DIR/*.cdx
```



Changing ignores during the crawl
---
While the crawl is running, you can edit `DIR/ignores` and `DIR/igsets`; the
changes will be applied within a few seconds.

`DIR/igsets` is a comma-separated list of ignore sets to use: names, or
[URLs of text files](#ignore-sets-from-urls).

`DIR/ignores` is a newline-separated list of [regular expressions](https://docs.rs/regex/latest/regex/#syntax)
to use in addition to the ignore sets.  Lookaround and backreferences work too.

You can `rm DIR/igoff` to display all URLs that are being filtered out
by the ignores, and `touch DIR/igoff` to turn it back off.

Note that ignores will not apply to any of the crawl's start URLs.



Inspecting the URL queue
---
Inspecting the URL queue is usually not necessary, but may be helpful
for adding ignores before grab-site crawls a large number of junk URLs.

To dump the queue, run:

```
gs-dump-urls DIR/wpull.db todo
```

Four other statuses can be used besides `todo`:
`done`, `error`, `in_progress`, and `skipped`.

You may want to pipe the output to `sort` and `less`:

```
gs-dump-urls DIR/wpull.db todo | sort | less -S
```



Preventing a crawl from queuing any more URLs
---
`rm DIR/scrape`.  Responses will no longer be scraped for URLs.  Scraping cannot
be re-enabled for a crawl.



Stopping a crawl
---
You can `touch DIR/stop` or press ctrl-c, which will do the same.  You will
have to wait for the current downloads to finish.  (On Windows, see
[Running on Windows](#running-on-windows).)



Advanced `gs-server` options
---
These environmental variables control what `gs-server` listens on:

*	`GRAB_SITE_INTERFACE` (default `127.0.0.1`; the Docker image sets `0.0.0.0`).  The dashboard has no authentication, so only expose it on a network you trust.
*	`GRAB_SITE_PORT` (default `29000`).  May be a comma-separated list of ports to listen on.

These environmental variables control which server each `grab-site` process connects to:

*	`GRAB_SITE_HOST` (default `127.0.0.1`)
*	`GRAB_SITE_PORT` (default `29000`).  If it is a comma-separated list such as
	`29000,29001`, `grab-site` connects to the first port.



Viewing the content in your WARC archives
---

Try [ReplayWeb.page](https://replayweb.page/) or [webrecorder-player](https://github.com/webrecorder/webrecorder-player).



Inspecting WARC files in the terminal
---
`zless` is a wrapper over `less` that can be used to view raw WARC content:

```
zless DIR/FILE.warc.gz
```

`zless -S` will turn off line wrapping.

Note that grab-site requests uncompressed HTTP responses to avoid
double-compression in .warc.gz files and to make zless output more useful.
However, some servers will send compressed responses anyway.



Automatically pausing grab-site processes when free disk is low
---

If you automatically upload and remove finished .warc.gz files, you can still
run into a situation where grab-site processes fill up your disk faster than
your uploader process can handle.  To prevent this situation, you can customize
and run [this script](https://github.com/goodvids56/grab-site-rust/blob/master/extra_docs/pause_resume_grab_sites.sh)
([this one](https://github.com/goodvids56/grab-site-rust/blob/master/extra_docs/pause_resume_grab_sites.ps1)
on Windows), which will pause and resume grab-site processes as your free disk
space crosses a threshold value.



Development
---

```
cargo test                          # unit tests and end-to-end crawls of a local site
node --test tests/js/*.test.mjs     # dashboard JavaScript tests
cargo clippy --all-targets -- -D warnings
```

The crawl engine lives in `src/crawler.rs` (scheduling, scope and grab-site's
control files), `src/http.rs` (an HTTP/1.1 client that keeps the exact bytes for
the WARC), `src/links.rs` (link extraction), `src/warc.rs` and `src/db.rs`. The
dashboard's browser code is in `assets/dashboard/`.

The Android app is in `android/`.  To build it, install the Android SDK (set
`ANDROID_HOME`) with the NDK version named in `android/app/build.gradle.kts`, JDK
17 or later, and the Rust targets, then run Gradle, which also builds the
programs with `android/build-native.sh`:

```
rustup target add aarch64-linux-android x86_64-linux-android
cd android
./gradlew assembleDebug testDebugUnitTest lintDebug
```

The APK is `app/build/outputs/apk/debug/app-debug.apk`.  Add
`-PgrabSite.abis=arm64-v8a` to build for phones only.
`android/test-on-device.sh` tests it on a phone or an emulator.

`dupespotter URL1 URL2` (built with the other programs, and not installed by
default) shows how two pages differ after duplicate-page processing, which helps
when tuning `src/dupespotter.rs`.

The Windows installer is made from `installer/grab-site.iss` with [Inno
Setup](https://jrsoftware.org/isinfo.php). Every run of the Tests workflow has an
installer among its artifacts that shows the commit and the run's number as its
version.

To make a release, bump `version` in `Cargo.toml` (and run `cargo check` to update
`Cargo.lock`), merge that to `master`, then open the repository's **Actions** tab,
pick **Build and Release Binaries** and click **Run workflow**. That tags the
commit `v` + the version, builds Linux, macOS, Windows and Android binaries, publishes a
GitHub Release with generated notes and the binaries attached, and builds the
Docker image for the tag. Publishing a release by hand on GitHub also builds and
attaches the binaries.

Android installs an update only if it is signed with the same key as the app it
replaces.  Make a key once with `keytool -genkeypair -v -keystore release.jks
-alias grab-site -keyalg RSA -keysize 4096 -validity 20000`, keep it safe, and
add these repository secrets: `ANDROID_KEYSTORE_BASE64` (the output of `base64
-w0 release.jks`), `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` and
`ANDROID_KEY_PASSWORD`.  Without them the APK is signed with a different
temporary key in every release, and users have to uninstall the app, and with it
their crawls, to update.



Thanks
---

grab-site 1-3 were made possible only because of [wpull](https://github.com/chfoo/wpull),
written by [Christopher Foo](https://github.com/chfoo) who spent a year
making something much better than wget.  ArchiveTeam's most pressing
issue with wget at the time was that it kept the entire URL queue in memory
instead of on disk.  wpull has many other advantages over wget, including
better link extraction and Python hooks.

Thanks to [David Yip](https://github.com/yipdw), who created
[ArchiveBot](https://github.com/ArchiveTeam/ArchiveBot).  The wpull
hooks in ArchiveBot served as the basis for grab-site.  The original ArchiveBot
dashboard inspired the newer dashboard now used in both projects.

Thanks to [Falcon Darkstar Momot](https://github.com/falconkirtaran) for
the many wpull 2.x fixes that were rolled into
[ArchiveTeam/wpull](https://github.com/ArchiveTeam/wpull).

Thanks to [JustAnotherArchivist](https://github.com/JustAnotherArchivist)
for investigating my wpull issues.

Thanks to [BrowserStack](https://www.browserstack.com/) for providing free
browser testing for grab-site, which we use to make sure the dashboard works
in various browsers.

[<img src="https://user-images.githubusercontent.com/211271/29110431-887941d2-7cde-11e7-8c2f-199d85c5a3b5.png" height="30" alt="BrowserStack Logo">](https://www.browserstack.com/)



Help
---
grab-site bugs and questions are welcome in
[grab-site-rust/issues](https://github.com/goodvids56/grab-site-rust/issues).

Terminal output in your bug report should be surrounded by triple backquotes, like this:

<pre>
```
very
long
output
```
</pre>

Please report security bugs as regular bugs.


[ci-image]: https://github.com/goodvids56/grab-site-rust/actions/workflows/tests.yml/badge.svg
[ci-url]: https://github.com/goodvids56/grab-site-rust/actions/workflows/tests.yml

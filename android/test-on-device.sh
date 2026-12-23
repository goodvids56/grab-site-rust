#!/usr/bin/env bash
# End-to-end test of the app on the device or emulator that adb is connected
# to: crawl URL from the CLI and from the Crawls page, look for the crawls on
# the dashboard, and quit. Screenshots of each step go to OUT_DIR.
#
# The site at URL should be small. On an emulator, 10.0.2.2 is the computer it
# runs on:
#
#     cargo run --example bench_site 8000 20
#     android/test-on-device.sh app-debug.apk http://10.0.2.2:8000/ screenshots
#
# The app must be a debug build, and is uninstalled first, with its crawls.

set -euo pipefail

if [ $# -ne 3 ]; then
	echo "usage: $0 DEBUG_APK URL OUT_DIR" >&2
	exit 2
fi
apk=$1
url=$2
out=$3
app=com.grabsite.rust
# Emulators without hardware acceleration need more.
timeout=${TIMEOUT:-60}
mkdir -p "$out"

shot() {
	adb exec-out screencap -p > "$out/$1.png"
}

fail() {
	echo "FAILED: $*" >&2
	shot failure || true
	echo "On the screen:" >&2
	grep -oE '(text|resource-id)="[^"]+"' "$out/screen.xml" >&2 || true
	adb logcat -d > "$out/logcat.txt" || true
	exit 1
}

# Print the center of the first thing in screen.xml whose text, description or
# resource id matches a regular expression.
find_in_dump() {
	python3 - "$out/screen.xml" "$1" <<-'PY'
		import re, sys
		import xml.etree.ElementTree as ET
		for node in ET.parse(sys.argv[1]).iter("node"):
		    if any(re.search(sys.argv[2], node.get(a, "")) for a in ("text", "content-desc", "resource-id")):
		        x1, y1, x2, y2 = map(int, re.findall(r"\d+", node.get("bounds")))
		        if x2 > x1 and y2 > y1:
		            print((x1 + x2) // 2, (y1 + y2) // 2)
		            sys.exit()
		sys.exit(1)
	PY
}

# The same for what is on the screen now.
find_on_screen() {
	adb shell uiautomator dump /data/local/tmp/screen.xml > /dev/null 2>&1 || return 1
	adb exec-out cat /data/local/tmp/screen.xml > "$out/screen.xml"
	# Android's own System UI can be too slow just after an emulator starts,
	# and the dialog about it covers the app. Other apps' dialogs, such as
	# this app's, are left to fail the test.
	if find_in_dump "^System UI isn't responding" > /dev/null; then
		echo "System UI isn't responding: waiting for it" >&2
		# shellcheck disable=SC2046 # Two numbers.
		adb shell input tap $(find_in_dump ':id/aerr_wait$')
		return 1
	fi
	find_in_dump "$1"
}

wait_for() {
	local end=$((SECONDS + timeout))
	until position=$(find_on_screen "$1"); do
		[ $SECONDS -lt $end ] || fail "no \"$1\" on the screen"
		sleep 1
	done
	echo "found \"$1\""
}

tap() {
	wait_for "$1"
	# shellcheck disable=SC2086 # Two numbers.
	adb shell input tap $position
}

# Like tap, for something further down the page.
scroll_and_tap() {
	for _ in 1 2 3 4 5 6 7 8; do
		if position=$(find_on_screen "$1"); then
			# shellcheck disable=SC2086
			adb shell input tap $position
			return
		fi
		adb shell input swipe 400 1100 400 500 500
		sleep 1
	done
	fail "no \"$1\" on the page"
}

type_text() {
	adb shell input text "'${1// /%s}'"
}

# Total and idle CPU time of the device since it started.
cpu_times() {
	adb shell cat /proc/stat | awk '$1 == "cpu" { print $2 + $3 + $4 + $5 + $6 + $7 + $8 + $9, $5 + $6 }'
}

# An emulator is busy for a while after it says it has booted, and Android says
# that an app started then isn't responding, however quick the app is.
wait_until_idle() {
	local end=$((SECONDS + timeout)) total idle total_before idle_before percent
	read -r total_before idle_before < <(cpu_times)
	while [ $SECONDS -lt $end ]; do
		sleep 5
		read -r total idle < <(cpu_times)
		percent=$((100 * (idle - idle_before) / (total - total_before)))
		echo "the device is $percent% idle"
		[ $percent -lt 60 ] || return 0
		total_before=$total
		idle_before=$idle
	done
	echo "the device is still busy after $timeout seconds: testing anyway" >&2
}

in_app() {
	adb shell run-as "$app" "$@"
}

adb uninstall "$app" > /dev/null 2>&1 || true
adb logcat -c || true
adb install -g "$apk"
wait_until_idle
adb shell am start -W -n "$app/.MainActivity"

wait_for '^New crawl$'
shot crawls-new

echo "--- CLI"
tap ':id/tab_cli$'
tap ':id/input$'
type_text "grab-site --1 $url"
tap ':id/run$'
wait_for 'with exit code 0'
adb shell input keyevent KEYCODE_BACK # Hide the keyboard.
wait_for ':id/tab_cli$'
shot cli
in_app find files/crawls -name '*.warc.gz' -size +0 | grep . || fail "the CLI crawl wrote no WARC"

echo "--- Crawls page"
tap ':id/tab_gui$'
tap '^Start URLs'
sleep 1
type_text "$url"
adb shell input keyevent KEYCODE_BACK
scroll_and_tap '^Start crawl$'
wait_for 'crawl finished|crawl running'
shot crawls-running
adb shell cmd statusbar expand-notifications
sleep 2
shot notification
adb shell cmd statusbar collapse

echo "--- Dashboard"
tap ':id/tab_dashboard$'
wait_for 'Finished grab'
shot dashboard

echo "--- Files app"
tap ':id/tab_more$'
wait_for 'Use in Termux'
shot more
tap '^Crawl files$'
wait_for '-20[0-9][0-9]-[0-9][0-9]-[0-9][0-9]-'
shot files
adb shell am start -W -n "$app/.MainActivity"

echo "--- Termux command"
tap ':id/tab_more$'
tap 'Use in Termux'
wait_for 'install -m 755'
shot termux
command=$(python3 - "$out/screen.xml" <<-'PY'
	import re, sys
	import xml.etree.ElementTree as ET
	texts = " ".join(n.get("text", "") for n in ET.parse(sys.argv[1]).iter("node"))
	print(re.search(r"for p in .*?; done", texts)[0])
PY
)
# Termux is another app, and so is the shell.
prefix=/data/local/tmp/prefix
adb shell "rm -rf $prefix; mkdir -p $prefix/bin; export PREFIX=$prefix; $command"
for program in grab-site gs-server gs-dump-urls gs-ia-upload; do
	adb shell "$prefix/bin/$program" --version || fail "$program does not run outside the app"
done
adb shell input keyevent KEYCODE_BACK

echo "--- Dark theme"
tap ':id/tab_cli$'
adb shell cmd uimode night yes
wait_for 'with exit code 0'
shot dark
adb shell cmd uimode night no
wait_for 'with exit code 0'

echo "--- Quit during a crawl"
finished() {
	# The meta WARC is written when a crawl ends properly.
	in_app find files/crawls -name '*-meta.warc.gz' | wc -l
}
before=$(finished)
tap ':id/input$'
type_text "grab-site --delay=1500 --concurrency=1 $url"
tap ':id/run$'
wait_for ':id/interrupt$'
sleep 5
[ "$(finished)" = "$before" ] || fail "the crawl is already over"
adb shell input keyevent KEYCODE_BACK
tap ':id/tab_more$'
tap 'Stop everything and quit'
end=$((SECONDS + timeout))
while adb shell ps -A -o NAME | grep -E 'grab-site|gs-server'; do
	[ $SECONDS -lt $end ] || fail "programs are still running after quitting"
	sleep 1
done
[ "$(finished)" = $((before + 1)) ] || fail "the crawl did not finish properly"
if adb logcat -d -b crash | grep -A5 "$app"; then
	fail "the app crashed"
fi
if adb logcat -d | grep "ANR in $app"; then
	fail "the app stopped responding"
fi
echo "OK"

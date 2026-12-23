#!/usr/bin/env bash
# Build the grab-site programs for Android and put them in OUT_DIR/ABI, named
# the way an APK needs them: Android only runs programs that are packaged as
# native libraries, so grab-site becomes libgrab-site.so.
#
# Gradle runs this; to build only the programs (for Termux, say), run
#
#     ANDROID_NDK_HOME=... android/build-native.sh OUT_DIR arm64-v8a
#
# Needs the NDK and the Rust targets:
#
#     rustup target add aarch64-linux-android x86_64-linux-android

set -euo pipefail

# Android 8.0, the oldest version the app installs on.
API=26

if [ $# -lt 2 ] || [ -z "${ANDROID_NDK_HOME:-}" ]; then
	echo "usage: ANDROID_NDK_HOME=... $0 OUT_DIR ABI..." >&2
	exit 2
fi
mkdir -p "$1"
out=$(cd "$1" && pwd)
shift

bin=$(echo "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/bin)
if [ ! -d "$bin" ]; then
	echo "$0: no NDK toolchain in $ANDROID_NDK_HOME" >&2
	exit 1
fi

cd "$(dirname "$0")/.."

for abi in "$@"; do
	case $abi in
		arm64-v8a) target=aarch64-linux-android ;;
		x86_64) target=x86_64-linux-android ;;
		*) echo "$0: unknown ABI $abi" >&2; exit 2 ;;
	esac
	env_target=${target//-/_}
	export "CC_$env_target=$bin/$target$API-clang"
	export "AR_$env_target=$bin/llvm-ar"
	export "CARGO_TARGET_${env_target^^}_LINKER=$bin/$target$API-clang"
	# Newer phones have 16 KB memory pages.
	export "CARGO_TARGET_${env_target^^}_RUSTFLAGS=-C link-arg=-Wl,-z,max-page-size=16384"

	cargo build --release --locked --target "$target" \
		--bin grab-site --bin gs-server --bin gs-dump-urls --bin gs-ia-upload
	mkdir -p "$out/$abi"
	for program in grab-site gs-server gs-dump-urls gs-ia-upload; do
		"$bin/llvm-strip" -o "$out/$abi/lib$program.so" "${CARGO_TARGET_DIR:-target}/$target/release/$program"
	done
done

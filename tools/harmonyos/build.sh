#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")/../.."
source tools/harmonyos/env.sh

fail() {
	echo "harmonyos: $*" >&2
	exit 1
}

for tool in cargo jq ohpm hvigorw java rsync unzip "$CC_aarch64_unknown_linux_ohos" "$ohos_llvm"/llvm-{strip,readelf,nm}; do
	command -v "$tool" >/dev/null || fail "Missing $tool. Check DEVECO_HOME and the Native SDK."
done
library=$(
	cargo rustc --locked --lib --target "$ohos_target" -p stencil-ohos --message-format=json-render-diagnostics -- \
		-C link-arg=-Wl,-z,defs,-soname,libstencil_ohos.so |
		jq -r 'select(.reason == "compiler-artifact" and .target.name == "stencil_ohos")
			| .filenames[] | select(endswith("/libstencil_ohos.so"))'
)
[[ -s $library ]] || fail "Expected one Cargo artifact for libstencil_ohos.so"

out="$PWD/target/harmonyos"
mkdir -p "$out"
app=$(mktemp -d "$out/project.XXXXXX")
rsync -a --exclude-from=tools/harmonyos/project/.gitignore tools/harmonyos/project/ "$app/"
libs="$app/entry/libs/arm64-v8a"
mkdir -p "$libs" "$app/AppScope/resources/base/media" "$app/entry/src/main/resources/rawfile"
cp app/tern/assets/icon/web/icon-192.png "$app/AppScope/resources/base/media/stencil.png"
cp LICENSE THIRD-PARTY-NOTICES.txt "$app/entry/src/main/resources/rawfile/"
"$ohos_llvm/llvm-strip" --strip-unneeded -o "$libs/libstencil_ohos.so" "$library"
if "$ohos_llvm/llvm-readelf" -d "$libs/libstencil_ohos.so" | grep -F 'Shared library: [libc++_shared.so]' >/dev/null; then
	cp "$OHOS_NDK_HOME/llvm/lib/aarch64-linux-ohos/libc++_shared.so" "$libs/"
fi

cd "$app"
ohpm install
hvigorw --mode module -p product=default -p module=entry@default -p buildMode=debug assembleHap --no-daemon
hap="$app/entry/build/default/outputs/default/entry-default-unsigned.hap"
[[ -s $hap ]] || fail "Missing unsigned debug HAP"
unzip -tq "$hap"

export LC_ALL=C
check=$(mktemp -d "$out/check.XXXXXX")
trap 'rm -rf "$check"' EXIT
for lib in libentry.so "$libs"/*.so; do
	lib=${lib##*/}
	unzip -p "$hap" "libs/arm64-v8a/$lib" >"$check/$lib"
	"$ohos_llvm/llvm-readelf" -h "$check/$lib" | awk '
		$1 == "Class:" { elf64 = $2 == "ELF64" }
		$1 == "Type:" { shared = $2 == "DYN" }
		$1 == "Machine:" { arm64 = $2 == "AArch64" }
		END { exit !(elf64 && shared && arm64) }
	' || fail "Expected ARM64 shared library: $lib"
done
"$ohos_llvm/llvm-readelf" -d "$check/libentry.so" | grep -F 'Shared library: [libstencil_ohos.so]' >/dev/null ||
	fail "libentry.so must link against libstencil_ohos.so by name"

printf 'stencil_ohos_%s\n' init config foreground insets surface_created surface_changed surface_destroyed \
	touch key window_focus keyboard keyboard_end back low_memory locale | sort >"$check/expected"
"$ohos_llvm/llvm-nm" -D -j --undefined-only "$check/libentry.so" | awk '/^(stencil|tern)_ohos_/' | sort >"$check/imports"
"$ohos_llvm/llvm-nm" -D -j --defined-only "$check/libstencil_ohos.so" | awk '/^(stencil|tern)_ohos_/' | sort >"$check/exports"
diff -u "$check/expected" "$check/imports"
diff -u "$check/expected" "$check/exports"

cp "$hap" "$out/stencil-ohos-unsigned.hap"
echo "Unsigned HAP: $out/stencil-ohos-unsigned.hap"
echo "DevEco project: $app"

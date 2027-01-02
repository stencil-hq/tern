#!/usr/bin/env bash
# Builds Tern.apk, boots an emulator, installs and launches the app, then
# screenshots it.
#
#   tools/android/run-emu.sh [--avd NAME] [--shot FILE] [--wait SECONDS] [--release]
#
# NAME defaults to the running emulator, else the first AVD (`emulator
# -list-avds`). The screenshot goes to FILE (target/android/shot.png) after
# SECONDS (5). Tern's log is `adb logcat -s tern`.
set -euo pipefail
cd "$(dirname "$0")/../.."
source tools/android/env.sh

avd='' shot=target/android/shot.png wait=5 build=()
while (($#)); do
	case $1 in
	--avd) avd=$2; shift ;;
	--shot) shot=$2; shift ;;
	--wait) wait=$2; shift ;;
	--release) build+=(--release) ;;
	*) echo "run-emu.sh: unknown argument $1" >&2; exit 2 ;;
	esac
	shift
done

tools/android/build.sh ${build[@]+"${build[@]}"}

serial=$(adb devices | awk '$1 ~ /^emulator-/ && $2 == "device" {print $1; exit}')
if [[ -z $serial ]]; then
	avd=${avd:-$(emulator -list-avds | head -1)}
	if [[ -z $avd ]]; then
		echo "run-emu.sh: no AVD (avdmanager create avd -n tern -k 'system-images;android-34;google_apis;arm64-v8a')" >&2
		exit 1
	fi
	echo "booting $avd"
	nohup emulator -avd "$avd" -gpu host -no-snapshot-save -no-boot-anim >target/android/emulator.log 2>&1 &
	adb wait-for-device
	until [[ $(adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r') == 1 ]]; do
		sleep 1
	done
	serial=$(adb devices | awk '$1 ~ /^emulator-/ && $2 == "device" {print $1; exit}')
fi
export ANDROID_SERIAL=$serial

adb install -r -t target/android/Tern.apk >/dev/null
adb logcat -c
# As the home screen does: through the launcher alias, not the activity itself.
adb shell am start -S -W -a android.intent.action.MAIN -c android.intent.category.LAUNCHER \
	-n so.stencil.tern/.LauncherDefault >/dev/null
sleep "$wait"
mkdir -p "$(dirname "$shot")"
adb exec-out screencap -p >"$shot"
echo "$shot"
if ! adb shell pidof so.stencil.tern >/dev/null; then
	echo "run-emu.sh: Tern is not running; its log:" >&2
	adb logcat -d -s tern AndroidRuntime DEBUG | tail -40 >&2
	exit 1
fi

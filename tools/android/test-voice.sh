#!/usr/bin/env bash
# Runs what keeps a voice call going (VoiceService, VoiceRoute) in the built APK on
# a running emulator, under an instrumentation (tests/VoiceServiceTest.java): the
# service starts from the visible activity as a microphone foreground service,
# goes on at Home, lets a locked phone show its notification, gives the audio mode
# back when stopped, ends the call when the system silences its microphone, but not
# when it silences another recording (Android 12+, by blocking the microphone for a
# moment), refuses a call from off the screen or without the microphone permission,
# asks for that once for each answer, and starts no call by the command of the one
# before. The emulator may speak any language: the test reads none of its words.
#
#   tools/android/test-voice.sh
#
# Requires target/android/Tern.apk (tools/android/build.sh, signed with the debug
# keystore), the Android SDK and JDK (tools/android/env.sh), uv (for the resource
# generator, on Python 3.11+) and one booted emulator on adb ($ANDROID_SERIAL picks
# one) with a newer Android than 11, which lacks `pm set-permission-flags`. Installs
# the APK there and sets its microphone, camera and notification permissions. Leaves
# no other files or packages behind, nor the microphone blocked.
set -euo pipefail
cd "$(dirname "$0")/../.."
source tools/android/env.sh

if (($#)); then
	echo "usage: tools/android/test-voice.sh" >&2
	exit 2
fi
if [[ $(adb get-serialno) != emulator-* ]]; then
	echo "test-voice.sh: changes the app's permissions: run it on an emulator" >&2
	exit 1
fi
package=so.stencil.tern
microphone=android.permission.RECORD_AUDIO
android_jar=$(ls -d "$ANDROID_HOME"/platforms/android-* | sort -V | tail -1)/android.jar
tools=$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)
work=$(mktemp -d)
# An interrupted test runs on until the app is stopped, and may block the microphone.
trap 'rm -rf "$work"
	adb shell am force-stop $package >/dev/null 2>&1 || true
	adb uninstall $package.test >/dev/null 2>&1 || true
	adb shell cmd sensor_privacy disable 0 microphone >/dev/null 2>&1 || true' EXIT

# The test alone, compiled against the production sources: the app's own classes
# are the ones that run.
uv run tools/android/notification-resources.py "$work/res"
cat >"$work/AndroidManifest.xml" <<EOF
<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="$package.test">
	<uses-sdk android:minSdkVersion="28" android:targetSdkVersion="34" />
	<application />
	<instrumentation android:name="so.stencil.platform.VoiceServiceTest" android:targetPackage="$package" />
</manifest>
EOF
"$tools/aapt2" compile --dir "$work/res" -o "$work/res.zip"
"$tools/aapt2" link --java "$work" --custom-package so.stencil.platform -o "$work/test.apk" \
	-I "$android_jar" --manifest "$work/AndroidManifest.xml" "$work/res.zip"
mkdir "$work/classes"
tools/android/file-media.sh "$work"
source tools/android/deps.sh
javac --release 8 -nowarn -classpath "$android_jar:$work/webkit.jar" -d "$work/classes" \
	$(find lib/platform/src/android/java -name '*.java') \
	"$work/so/stencil/platform/FileMediaCatalog.java" \
	"$work/so/stencil/platform/R.java" tools/android/tests/VoiceServiceTest.java
"$tools/d8" --min-api 28 --lib "$android_jar" --classpath "$work/classes" --output "$work" \
	"$work"/classes/so/stencil/platform/VoiceServiceTest*.class
(cd "$work" && zip -q test.apk classes.dex)
"$tools/zipalign" -f 4 "$work/test.apk" "$work/aligned.apk"
"$tools/apksigner" sign --ks "$HOME/.android/debug.keystore" --ks-pass pass:android \
	--ks-key-alias androiddebugkey --out "$work/test.apk" "$work/aligned.apk"

adb install -r -t target/android/Tern.apk >/dev/null
adb install -r -t "$work/test.apk" >/dev/null
run() {
	local out
	out=$(adb shell am instrument -w "$@" "$package.test/so.stencil.platform.VoiceServiceTest")
	# Both words are the test's own; a failure's report has the second, whatever else
	# it says.
	if [[ $out != *passed* || $out == *FAILED* ]]; then
		echo "test-voice.sh: $out" >&2
		exit 1
	fi
}
# Refused for good, the system answers without asking the user.
adb shell pm revoke "$package" "$microphone"
adb shell pm set-permission-flags "$package" "$microphone" user-fixed
adb shell pm revoke "$package" android.permission.CAMERA
adb shell pm clear-permission-flags "$package" android.permission.CAMERA user-set user-fixed
run -e denied 1
adb shell pm clear-permission-flags "$package" "$microphone" user-fixed
# Last, as it blocks the microphone: the system may ask to allow that once the run is
# over, in front of what runs by then.
adb shell pm grant "$package" "$microphone"
run
echo "Android voice service regression passed"

#!/usr/bin/env bash
# Tests the Swift that Tern's iOS extensions share (tools/ios/extensions),
# on this Mac: compiles it with tools/ios/extensions/tests/main.swift for
# macOS and runs the result against the known-answer vectors beside it
# (sealed-v1.json, a notification's sealed payload, the one the host's
# sealer is tested with in app/tern/src/daemon/push/testdata;
# activity-v1.json, a Live Activity's content state whose clear members
# disagree with its sealed text). It checks the opener (the vector's
# plaintext, a changed kind, grant or id, short payloads, other keys), the
# key store's value, what the notification extension shows, the `seq` rule,
# what the Live Activity shows (the sealed state when the text opens, the
# fallback sentence and no buttons when it does not) and its word-boundary
# cuts; and the share extension's inbox (the representation it takes of an
# image, the names it gives, staging and handing a share over, transcoding
# to JPEG). Needs no simulator and no Xcode project.
#
#   tools/ios/test-extensions.sh
set -euo pipefail
cd "$(dirname "$0")/../.."
source tools/ios/env.sh

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
xcrun --sdk macosx swiftc -O -wmo -module-name TernExtensionsTest -o "$work/extensions-test" \
	tools/ios/extensions/shared/KeyStore.swift \
	tools/ios/extensions/shared/Sealed.swift \
	tools/ios/extensions/shared/SeqLedger.swift \
	tools/ios/extensions/shared/ActivityState.swift \
	tools/ios/extensions/shared/ActivityText.swift \
	tools/ios/extensions/shared/Inbox.swift \
	tools/ios/extensions/activity/ActivityScene.swift \
	tools/ios/extensions/activity/WordCuts.swift \
	tools/ios/extensions/notify/NotificationService.swift \
	tools/ios/extensions/bridge/VolumeSteps.swift \
	tools/ios/extensions/tests/main.swift
"$work/extensions-test" tools/ios/extensions/tests/sealed-v1.json tools/ios/extensions/tests/activity-v1.json

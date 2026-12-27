#!/usr/bin/env bash
set -euo pipefail
if [[ "${GITHUB_ACTIONS:-}" != true || "${RUNNER_ENVIRONMENT:-}" != github-hosted ]]; then
  echo 'Android UI smoke is restricted to disposable GitHub-hosted runners.' >&2
  exit 1
fi
mkdir -p .artifacts/android-ui

dump_window() {
  adb shell uiautomator dump /sdcard/lab-window.xml >/dev/null &&
    adb pull /sdcard/lab-window.xml .artifacts/android-ui/window.xml >/dev/null
}

failure_evidence() {
  adb logcat -d -s AndroidRuntime > .artifacts/android-ui/crash.txt || true
  adb exec-out screencap -p > .artifacts/android-ui/failure.png || true
  adb shell dumpsys connectivity > .artifacts/android-ui/network.txt || true
}
trap failure_evidence ERR

wait_for_text() {
  local expected="$1"
  for attempt in $(seq 1 45); do
    if dump_window && grep -Fq "$expected" .artifacts/android-ui/window.xml; then return; fi
    sleep 1
  done
  echo "Required actual app surface did not appear: $expected" >&2
  return 1
}

wait_for_cloud_dashboard() {
  for attempt in $(seq 1 45); do
    if dump_window && grep -Fq 'Computer Lab' .artifacts/android-ui/window.xml &&
        ! grep -Eq 'Cloud error:|Offline:|Connecting to cloud|Cached readings are not live|Authorization or connection unavailable' .artifacts/android-ui/window.xml; then
      return
    fi
    sleep 1
  done
  echo 'The actual fixed-lab dashboard did not establish live cloud authorization.' >&2
  return 1
}

tap_label() {
  local coordinates
  coordinates=$(python3 - "$1" <<'PY'
import re
import sys
import xml.etree.ElementTree as E
root = E.parse('.artifacts/android-ui/window.xml').getroot()
items = [node for node in root.iter('node') if node.attrib.get('text') == sys.argv[1]]
if not items:
    raise SystemExit('Missing actual navigation label: ' + sys.argv[1])
node = max(items, key=lambda item: int(re.findall(r'\d+', item.attrib['bounds'])[1]))
a, b, c, d = map(int, re.findall(r'\d+', node.attrib['bounds']))
print((a + c) // 2, (b + d) // 2)
PY
)
  adb shell input tap $coordinates
}

adb install -r android/app/build/outputs/apk/debug/app-debug.apk
adb logcat -c
adb shell am start -W -n dev.labminion.admin/.MainActivity
wait_for_cloud_dashboard
adb exec-out screencap -p > .artifacts/android-ui/overview.png
for destination in 'Devices|Search computers' 'Alerts|Include resolved' 'More|Lab work desk'; do
  tab="${destination%%|*}"
  tap_label "$tab"
  wait_for_text "${destination#*|}"
  adb exec-out screencap -p > ".artifacts/android-ui/${tab,,}.png"
done
for destination in 'Repairs|Repair history' 'Audit|audit events' 'Connection|LAN discovery'; do
  tab="${destination%%|*}"
  tap_label "$tab"
  wait_for_text "${destination#*|}"
  adb exec-out screencap -p > ".artifacts/android-ui/${tab,,}.png"
done
tap_label 'Overview'
wait_for_cloud_dashboard

# The release update must retain the authorization created by the one-use QA code.
# A different signer fails adb install; cleared app data cannot redeem the code twice.
adb shell am force-stop dev.labminion.admin
adb install -r android/app/build/outputs/apk/release/app-release.apk
adb shell am start -W -n dev.labminion.admin/.MainActivity
wait_for_cloud_dashboard
adb exec-out screencap -p > .artifacts/android-ui/release-update.png
adb shell input keyevent KEYCODE_HOME
adb shell am start -W -n dev.labminion.admin/.MainActivity
wait_for_cloud_dashboard
adb logcat -d -s AndroidRuntime > .artifacts/android-ui/crash.txt
if grep -q 'FATAL EXCEPTION' .artifacts/android-ui/crash.txt; then
  echo 'Android runtime crashed during real UI smoke.' >&2
  exit 1
fi
echo 'UI PASS: actual cloud authorization and navigation, signed release in-place update retaining credentials, foreground resume.'

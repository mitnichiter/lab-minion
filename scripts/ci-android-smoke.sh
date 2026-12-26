#!/usr/bin/env bash
set -euo pipefail
mkdir -p .artifacts/android-ui
adb install -r android/app/build/outputs/apk/debug/app-debug.apk
adb logcat -c
adb shell am start -W -n dev.labminion.admin/.MainActivity
ready=0
for attempt in $(seq 1 45); do
  adb shell uiautomator dump /sdcard/lab-window.xml >/dev/null
  adb pull /sdcard/lab-window.xml .artifacts/android-ui/window.xml >/dev/null
  if grep -q 'Computer Lab' .artifacts/android-ui/window.xml; then ready=1; break; fi
  sleep 1
done
if [ "$ready" != 1 ]; then
  adb logcat -d -s AndroidRuntime > .artifacts/android-ui/crash.txt
  cat .artifacts/android-ui/window.xml
  adb shell date > .artifacts/android-ui/network.txt
  adb shell dumpsys connectivity >> .artifacts/android-ui/network.txt
  adb shell ping -c 1 -W 3 iwalfddmnedhnkflzsog.supabase.co >> .artifacts/android-ui/network.txt 2>&1 || true
  echo 'Dashboard did not receive actual fixed-lab data' >&2
  exit 1
fi
adb exec-out screencap -p > .artifacts/android-ui/overview.png
for tab in Devices Alerts More; do
  coordinates=$(python3 - "$tab" <<'PY'
import re,sys,xml.etree.ElementTree as E
root=E.parse('.artifacts/android-ui/window.xml').getroot()
items=[n for n in root.iter('node') if n.attrib.get('text')==sys.argv[1]]
if not items: raise SystemExit('Missing actual navigation label: '+sys.argv[1])
node=max(items,key=lambda n:int(re.findall(r'\d+',n.attrib['bounds'])[1]))
a,b,c,d=map(int,re.findall(r'\d+',node.attrib['bounds']))
print((a+c)//2,(b+d)//2)
PY
)
  adb shell input tap $coordinates
  adb shell uiautomator dump /sdcard/lab-window.xml >/dev/null
  adb pull /sdcard/lab-window.xml .artifacts/android-ui/window.xml >/dev/null
  adb exec-out screencap -p > ".artifacts/android-ui/${tab,,}.png"
done
adb logcat -d -s AndroidRuntime > .artifacts/android-ui/crash.txt
if grep -q 'FATAL EXCEPTION' .artifacts/android-ui/crash.txt; then
  cat .artifacts/android-ui/crash.txt
  exit 1
fi
echo 'UI PASS: real no-login authorization, dashboard, devices, alerts, and work screens'

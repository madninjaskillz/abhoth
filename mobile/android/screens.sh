#!/usr/bin/env bash
# The phone app's screens on the emulator (D160), against the fixture hub the workflow started
# (cargo test -p orca-webui --test synced -- --ignored phone_fixture; it printed
# "PHONE_FIXTURE <hub> <key>" into $RUNNER_TEMP/fixture.log). The app is signed in by writing its
# device.json (the hub at the host's 10.0.2.2), then screens.mjs drives it over DevTools. Last:
# the key revoked (back to the connect page) and the hub gone (the offline page).
# Screenshots go to $RUNNER_TEMP/apk/screens.
set -u
out="$RUNNER_TEMP/apk/screens"
mkdir -p "$out"
pkg=app.abhoth.mobile
line=$(grep -m1 PHONE_FIXTURE "$RUNNER_TEMP/fixture.log" || true)
key=$(echo "$line" | awk '{print $3}')
hub=$(echo "$line" | awk '{print $2}')
if [ -z "$key" ]; then
  echo "no fixture hub"; tail -20 "$RUNNER_TEMP/fixture.log"; exit 1
fi
port=${hub##*:}
here=$(cd "$(dirname "$0")" && pwd)

sign_in() { # <key>
  local dir
  adb shell monkey -p $pkg -c android.intent.category.LAUNCHER 1 >/dev/null
  sleep 12
  dir=$(adb shell run-as $pkg cat files/abhoth-device-dir | tr -d '\r')
  adb shell am force-stop $pkg
  printf '{"hub":"http://10.0.2.2:%s","key":"%s","username":"admin","deviceName":"Abhoth on Android"}' "$port" "$1" |
    adb shell "run-as $pkg sh -c 'cat > $dir/device.json'"
  adb shell monkey -p $pkg -c android.intent.category.LAUNCHER 1 >/dev/null
  sleep 20
}

devtools() {
  local pid sock
  pid=$(adb shell pidof $pkg | tr -d '\r')
  sock=$(adb shell cat /proc/net/unix | grep -o "webview_devtools_remote_$pid" | head -1)
  echo "devtools: $sock"
  adb forward --remove-all
  adb forward tcp:9222 "localabstract:$sock"
}

adb shell pm grant $pkg android.permission.RECORD_AUDIO
adb shell pm grant $pkg android.permission.POST_NOTIFICATIONS
sign_in "$key"
devtools
node "$here/screens.mjs" 9222 "$out" || echo "screens.mjs failed"

# The key revoked at the hub: the next call is refused, the app signs out, the connect page.
id=$(curl -s -H "Authorization: Bearer $key" "$hub/api/account/keys" |
  python3 -c 'import json,sys; v=json.load(sys.stdin); ks=v if isinstance(v,list) else v.get("keys",[]); print(next((k["id"] for k in ks if k.get("kind")=="device"), ks[-1]["id"] if ks else ""))')
echo "revoking key $id"
curl -s -o /dev/null -w "revoke: %{http_code}\n" -X DELETE -H "Authorization: Bearer $key" "$hub/api/account/keys/$id"
adb shell am force-stop $pkg
adb shell monkey -p $pkg -c android.intent.category.LAUNCHER 1 >/dev/null
sleep 20
adb exec-out screencap -p > "$out/17-signed-out.png"

# The hub gone: the offline page.
pkill -f phone_fixture || true
sleep 2
sign_in "abk_gone"
adb exec-out screencap -p > "$out/18-offline.png"
ls -la "$out"

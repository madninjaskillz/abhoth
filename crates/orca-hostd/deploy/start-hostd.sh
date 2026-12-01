#!/bin/sh
# POSTINIT command: (re)creates the transient abhoth-hostd unit. The binary sits next to this
# script; APPS is two levels up ($APPS/abhoth/bin/start-hostd.sh).
H=$(cd "$(dirname "$0")/.." && pwd)
APPS=$(dirname "$H")
systemctl stop abhoth-hostd 2>/dev/null
systemctl reset-failed abhoth-hostd 2>/dev/null
install -d -m 0750 /run/abhoth
if getent group abhoth-exec >/dev/null 2>&1; then chgrp abhoth-exec /run/abhoth && chmod g+s /run/abhoth; fi
# The engines' API key. Engine containers bind-mount /run/abhoth/secrets/engine_key, and /run is
# a tmpfs, so after a reboot it is gone until something writes it; a container started before
# then makes Docker create an empty DIRECTORY there, and the engine starts without a key. Copy
# it from persistent storage here (POSTINIT, before the router starts engines), replacing such a
# directory. $H/etc/engine-key.source holds the source file's path (line 1, not the key) and the
# file's owner as uid:gid (line 2: the user the engine containers run as, since they read it
# with `cat`; default root:root); without it nothing is written. Failures are logged and do
# not stop hostd.
if [ -s "$H/etc/engine-key.source" ]; then
  KS=$(sed -n 1p "$H/etc/engine-key.source")
  KO=$(sed -n 2p "$H/etc/engine-key.source")
  KD=/run/abhoth/secrets
  if [ -s "$KS" ]; then
    install -d -m 0700 -o root -g root "$KD"
    if [ -d "$KD/engine_key" ] && [ ! -L "$KD/engine_key" ]; then rmdir "$KD/engine_key"; fi
    KT=$(mktemp "$KD/.engine_key.XXXXXX") && cat "$KS" > "$KT" && chown "${KO:-0:0}" "$KT" \
      && chmod 0400 "$KT" \
      && mv -f "$KT" "$KD/engine_key" || echo "start-hostd: could not write $KD/engine_key" >&2
  else
    echo "start-hostd: engine key source $KS is missing or empty" >&2
  fi
fi
exec systemd-run --unit=abhoth-hostd --description="abhoth hostd (GPU clocks, fans, telemetry)" \
  -p Type=notify -p NotifyAccess=main -p WatchdogSec=10 \
  -p Restart=always -p RestartSec=2 -p TimeoutStopSec=30 -p KillMode=mixed \
  "$H/bin/abhoth-hostd" run --apps "$APPS" --clocks "${HOSTD_CLOCKS:-on}"

#!/bin/sh
# abhoth-vmtele: runs INSIDE a VM that holds a passed-through GPU. Writes one nvidia-smi
# CSV line per GPU per second to the virtio-serial port org.abhoth.tele; hostd on the host reads
# it (crates/orca-hostd/src/vmtele.rs) and feeds the card's fan from it.
#
# The field list must match hostd's sample::gpu::QUERY_FIELDS exactly (a unit test checks it).
# Install: /usr/local/bin/abhoth-vmtele (0755) + abhoth-vmtele.service, then
#   systemctl enable --now abhoth-vmtele
set -u
PORT=/dev/virtio-ports/org.abhoth.tele
FIELDS="index,uuid,pci.bus_id,name,temperature.gpu,temperature.memory,power.draw,enforced.power.limit,clocks.sm,clocks.mem,clocks.max.sm,utilization.gpu,utilization.memory,memory.used,memory.total,fan.speed,pstate,clocks_event_reasons.active,persistence_mode,clocks.applications.graphics,clocks.applications.memory"
# Xids: the kernel's "NVRM: Xid (PCI:0000:01:00.0): 31, ..." lines are forwarded as
#   xid,<uuid>,<code>,<bus>,<rest of the line>
# (hostd's VM watchdog acts on them). A virtio port has one writer: both share fd 3.
xid_follow() {
  journalctl -k -f -n 0 -o cat 2>/dev/null | while IFS= read -r l; do
    # Match "Xid (PCI:" alone: journald may take a leading "NVRM:" as the syslog identifier
    # (it does for lines written to /dev/kmsg), and -o cat then prints the message without it.
    case "$l" in *"Xid (PCI:"*) ;; *) continue ;; esac
    bus=$(printf '%s' "$l" | sed -n 's/.*Xid (PCI:\([0-9a-fA-F:.]*\)).*/\1/p')
    code=$(printf '%s' "$l" | sed -n 's/.*Xid (PCI:[^)]*): *\([0-9]*\).*/\1/p')
    rest=$(printf '%s' "$l" | sed -n 's/.*Xid (PCI:[^)]*): *[0-9]*,* *//p' | tr -d '\r' | cut -c1-200)
    short=$(printf '%s' "$bus" | tr 'A-F' 'a-f' | sed 's/^0000://')
    uuid=$(nvidia-smi --query-gpu=pci.bus_id,uuid --format=csv,noheader 2>/dev/null \
      | tr 'A-F' 'a-f' | awk -F', *' -v b="$short" 'index($1, b) { print $2 }' | head -1)
    [ -n "$code" ] || continue
    [ -n "$uuid" ] || uuid="GPU-unknown-$short"
    echo "xid,$(printf '%s' "$uuid" | sed 's/^gpu-/GPU-/'),$code,$bus,$rest" >&3
  done
}
while :; do
  if [ ! -e "$PORT" ]; then
    sleep 5
    continue
  fi
  exec 3>"$PORT" || { sleep 5; continue; }
  xid_follow &
  follower=$!
  # -lms keeps one nvidia-smi alive (no per-second process start). If it exits (driver reload,
  # port closed), start again after a pause; hostd treats the gap as missing data (fail-safe).
  nvidia-smi --query-gpu="$FIELDS" --format=csv,noheader,nounits -lms 1000 >&3 2>/dev/null
  kill "$follower" 2>/dev/null
  pkill -P "$follower" 2>/dev/null
  exec 3>&-
  sleep 2
done

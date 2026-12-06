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
while :; do
  if [ ! -e "$PORT" ]; then
    sleep 5
    continue
  fi
  # -lms keeps one nvidia-smi alive (no per-second process start). If it exits (driver reload,
  # port closed), start again after a pause; hostd treats the gap as missing data (fail-safe).
  nvidia-smi --query-gpu="$FIELDS" --format=csv,noheader,nounits -lms 1000 >"$PORT" 2>/dev/null
  sleep 2
done

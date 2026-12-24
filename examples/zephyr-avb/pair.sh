#!/bin/bash
# Runs two of the device in QEMU on one Ethernet, until interrupted:
#   pair.sh <build directory> [first port]
# Their OCA ports are the first port of this machine's, 65010 unless given, and the next.
# What each says on its console is prefixed with its number. $QEMU may say which QEMU.
#
# $BRIDGE may name a bridge of this machine's to join them to instead, such as br0, so that
# they are on its network, with addresses from its DHCP server, and found there by mDNS. QEMU's
# qemu-bridge-helper has to be allowed to do that. AVB's traffic goes there too.
set -eu
elf=$1/zephyr/zephyr.elf
port=${2:-65010}
[ -f "$elf" ] || { echo "no $elf: build it first" >&2; exit 1; }
link=$(mktemp -d)
pids=()
trap 'kill "${pids[@]}" 2>/dev/null; wait; rm -r "$link"' EXIT
trap exit INT TERM

device() {
  local number=$1 other=$2; shift 2
  "${QEMU:-qemu-system-arm}" -machine mps2-an385 -cpu cortex-m3 -display none -monitor none \
    -serial "file:$link/console$number" -kernel "$elf" \
    -netdev "dgram,id=link,local.type=unix,local.path=$link/$number,remote.type=unix,remote.path=$link/$other" \
    "$@" &
  pids+=($!)
  touch "$link/console$number"
  tail -n +1 -f --pid $! "$link/console$number" | sed -u "s/^/$number: /" &
}

forward() { echo "hostfwd=tcp:127.0.0.1:$1-$2:65000,hostfwd=udp:127.0.0.1:$1-$2:65000"; }

# The first is also joined to QEMU's own network, by which both get to this machine. Its
# DHCP server gives out addresses in the order they are asked for, hence the wait. They are kept
# from sending to anywhere else: this machine's network would hear their mDNS, and addresses that
# it cannot get to.
network="user,id=user,restrict=on,$(forward "$port" 10.0.2.15),$(forward $((port + 1)) 10.0.2.16)"
if [ -n "${BRIDGE:-}" ]; then
  network="bridge,id=user,br=$BRIDGE,helper=${BRIDGE_HELPER:-/usr/lib/qemu/qemu-bridge-helper}"
fi
device 1 2 -net nic,model=lan9118,macaddr=52:54:00:00:00:01,netdev=hub \
  -netdev "$network" \
  -netdev hubport,id=hub,hubid=0 \
  -netdev hubport,id=hub-user,hubid=0,netdev=user \
  -netdev hubport,id=hub-link,hubid=0,netdev=link
until grep -q address "$link/console1"; do sleep 0.2; done
device 2 1 -net nic,model=lan9118,macaddr=52:54:00:00:00:02,netdev=link
wait -n "${pids[@]}"

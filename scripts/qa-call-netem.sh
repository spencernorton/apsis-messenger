#!/bin/sh
# qa-call-netem.sh — run the QA sandbox's call probe over an impaired link.
#
# Opt-in and not part of CI: needs sudo to create a private network
# namespace. Nothing outside that namespace is changed, and it is deleted on
# exit.
#
# Usage:
#   scripts/qa-call-netem.sh [latency|jitter] [qa-sandbox.sh options]
#
#   latency  300 ms each way (600 ms round trip)
#   jitter   150 ms each way, +/-40 ms jitter, 2% loss
set -eu

profile="${1:-latency}"
[ $# -eq 0 ] || shift
case "$profile" in
    latency) netem="delay 300ms" ;;
    jitter) netem="delay 150ms 40ms loss 2%" ;;
    *) sed -n '2,12p' "$0"; exit 2 ;;
esac

here="$(cd "$(dirname "$0")" && pwd)"
ns="messenger-qa-$$"
cleanup() { sudo ip netns del "$ns" 2>/dev/null || true; }
trap cleanup EXIT INT TERM

sudo ip netns add "$ns"
sudo ip -n "$ns" link set lo up
# ICE skips loopback addresses, so the namespace gets one routable address.
# Traffic to a local address still crosses lo, which is where the impairment sits.
sudo ip -n "$ns" link add qa0 type dummy
sudo ip -n "$ns" addr add 198.51.100.1/24 dev qa0
sudo ip -n "$ns" link set qa0 up
sudo ip -n "$ns" route add default dev qa0
# shellcheck disable=SC2086 # netem takes its settings as separate words
sudo ip netns exec "$ns" tc qdisc add dev lo root netem $netem

echo "==> Call probe over netem ($netem) in namespace $ns"
sudo ip netns exec "$ns" sudo -u "$(id -un)" env \
    PATH="$PATH" HOME="$HOME" LD_LIBRARY_PATH="${LD_LIBRARY_PATH:-}" \
    PAPER_PLANE_QA_ONLY=call-latency \
    ${GST_DEBUG:+GST_DEBUG="$GST_DEBUG"} ${GST_DEBUG_FILE:+GST_DEBUG_FILE="$GST_DEBUG_FILE"} \
    "$here/qa-sandbox.sh" "$@"

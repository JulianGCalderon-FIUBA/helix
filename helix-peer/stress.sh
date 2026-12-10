#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat >&2 <<EOF
Usage: $0 [-n peers] [-d duration] [-i interval]
EOF
    exit 2
}

peers=3
duration=60
interval=500
while getopts "n:d:i:h" opt; do
    case "$opt" in
    n) peers=$OPTARG ;;
    d) duration=$OPTARG ;;
    i) interval=$OPTARG ;;
    *) usage ;;
    esac
done
shift $((OPTIND - 1))
[[ $# -eq 0 && $peers =~ ^[0-9]+$ ]] || usage

cd "$(dirname "${BASH_SOURCE[0]}")/.."

echo "building..."
HELIX_DISABLE_AUTO_GRAMMAR_BUILD=1 cargo build -p helix-peer
peer=target/debug/hx-peer
flags=(--duration "$duration" --interval "$interval")

export RUST_LOG=${RUST_LOG:-warn,helix_p2p=debug,helix_view=info,hx_peer=info}

dir=$(mktemp -d)
echo "output: $dir"

# stops any peer still running if the script exits
trap 'kill $(jobs -p) 2>/dev/null || true' EXIT
trap 'exit 130' INT TERM

echo "starting the host..."
"$peer" --name host "${flags[@]}" --report "$dir/host.json" --log "$dir/host.log" >"$dir/ticket" &
host=$!
until [[ -s $dir/ticket ]]; do
    kill -0 "$host" 2>/dev/null || exit 1
    sleep 0.5
done
ticket=$(head -n 1 "$dir/ticket")
echo "ticket: $ticket"

echo "starting $peers peers..."
for ((i = 1; i <= peers; i++)); do
    "$peer" --name "peer$i" --ticket "$ticket" "${flags[@]}" \
        --report "$dir/peer$i.json" --log "$dir/peer$i.log" &
done

echo "running..."
wait
echo "finished"

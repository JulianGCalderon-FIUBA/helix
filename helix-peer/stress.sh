#!/usr/bin/env bash
set -euo pipefail

usage() {
    echo "Usage: $0 [-d duration]" >&2
    exit 2
}

duration=30
while getopts "d:h" opt; do
    case "$opt" in
    d) duration=$OPTARG ;;
    *) usage ;;
    esac
done

cd "$(dirname "${BASH_SOURCE[0]}")/.."

echo "building..."
HELIX_DISABLE_AUTO_GRAMMAR_BUILD=1 cargo build -p helix-peer
peer=target/debug/hx-peer

export RUST_LOG=${RUST_LOG:-warn,helix_p2p=info,helix_view=info,hx_peer=info}

dir=$(mktemp -d)
echo "output: $dir"

# stops any peer still running if the script exits
trap 'kill $(jobs -p) 2>/dev/null || true' EXIT
trap 'exit 130' INT TERM

echo "starting the host..."
"$peer" --name host --duration "$duration" --report "$dir/host.json" --log "$dir/host.log" >"$dir/ticket" &
host=$!
until [[ -s $dir/ticket ]]; do
    kill -0 "$host" 2>/dev/null || exit 1
    sleep 0.5
done
ticket=$(head -n 1 "$dir/ticket")
echo "ticket: $ticket"

echo "starting peers..."
for name in a b c; do
    "$peer" --name "$name" --ticket "$ticket" --duration "$duration" \
        --report "$dir/$name.json" --log "$dir/$name.log" &
done

echo "running..."
wait
echo "finished"

#!/bin/bash
# Runs AES70.js's device tests against the `actuators` example.
# Usage: aes70js.sh <AES70.js checkout> <actuators binary> [port]
set -u
suite=$1 example=$2 port=${3:-65000}

"$example" "$port" >/dev/null &
trap 'kill $!' EXIT
for _ in $(seq 50); do
    (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null && break
    sleep 0.1
done

result=0
for url in "tcp:127.0.0.1:$port" "udp:127.0.0.1:$port"; do
    output=$(timeout 60 node "$suite/tests/device.js" "$url" 2>&1)
    echo "$output"
    # The suite exits with 0 whatever it finds, so anything it says that is not expected is a
    # failure. It wants an event though these are set to the value that they have.
    unexpected=$(sed -E "s/PropertyChanged event was not received for '(DelayTime|Position)'//" <<<"$output" |
        grep -vE '^(Testing device at .*|DONE\.|  \w+\s*(OK \([0-9]+ ms\))?|OK \([0-9]+ ms\)|\s*)$')
    if [ -n "$unexpected" ] || ! grep -q '^DONE\.$' <<<"$output"; then
        echo "FAILED over $url: $unexpected"
        result=1
    fi
done
exit $result

# Only run inside the test's new unprivileged user and network namespaces.
# The parent namespace has no external interface. Give the simulated phone
# a private link to the editor and block unsolicited unicast to the editor.
set -eu
if [[ /proc/self/ns/net -ef /proc/1/ns/net ]] || [[ $(ip -o link show | wc -l) != 1 ]]; then
    echo "Run via the isolated Rust test only" >&2
    exit 1
fi
unshare -n sleep 600 &
phone=$!
trap 'kill ${host:+"$host"} "$phone" 2>/dev/null || true' EXIT
for i in {1..100}; do
    [[ /proc/$phone/ns/net -ef /proc/self/ns/net ]] || break
    sleep 0.01
done
ip link add editor type veth peer name device netns "$phone"
ip addr add 192.168.77.1/24 dev editor
ip link set editor up
ip link set lo up
nsenter -t "$phone" -n ip addr add 192.168.77.2/24 dev device
nsenter -t "$phone" -n ip link set device up
nsenter -t "$phone" -n ip link set lo up
nft -f - <<'RULES'
table inet simulation {
  chain input {
    type filter hook input priority filter; policy drop;
    iifname lo accept
    ct state established,related accept
    ip daddr 224.0.0.251 udp dport 5353 accept
  }
}
RULES
test_args=(--ignored --exact device_play::tests::editor_dials_device_behind_firewall --nocapture)
RUSTUDIO_TEST_LAN_ROLE=host "$1" "${test_args[@]}" &
host=$!
RUSTUDIO_TEST_LAN_ROLE=phone nsenter -t "$phone" -n "$1" "${test_args[@]}"
wait "$host"

#!/usr/bin/env bash
# Send records to a real broker and read them back, with and without a schema
# registry, and look at the messages with another client.
#
# Needs a broker on $BROKERS (localhost:9092) and python3. Uses the registry at
# $REGISTRY, or tools/mock-registry.py when that isn't set.
set -euo pipefail
cd "$(dirname "$0")/.."
BIN=${COBDATA:-target/release/cobdata}
BROKERS=${BROKERS:-localhost:9092}
TMP=$(mktemp -d)
trap 'kill ${MOCK:-} 2>/dev/null || true; rm -rf "$TMP"' EXIT
if [ -z "${REGISTRY:-}" ]; then
    python3 tools/mock-registry.py 18081 & MOCK=$!
    REGISTRY=http://localhost:18081
    for _ in $(seq 50); do curl -fs "$REGISTRY/subjects" >/dev/null && break; sleep 0.1; done
fi
OPTS=(-c examples/orders.cpy --when 'CARD-DETAIL: PAY-BY-CARD' --when 'TRANSFER-DETAIL: PAY-BY-TRANSFER' --recfm vb --brokers "$BROKERS")
T=cobdata-test-$$-$RANDOM
N=${N:-20000}

python3 - "$N" >"$TMP/in.jsonl" <<'PY'
import json, sys
for i in range(int(sys.argv[1])):
    o = {"order_id": i, "order_date": 20261201, "customer": {"cust_name": f"Customer {i}", "country": "NL"},
         "total": i / 4, "discount": 0, "weight": i / 8, "pay_type": "CT"[i % 2]}
    o |= {"transfer_detail": {"bank_code": "ABNA", "transfer_ref": i}} if i % 2 else {"card_detail": {"card_last_4": i % 10000, "card_expires": 1228}}
    o["lines_t"] = [{"sku": f"S{k}", "qty": k, "price": k + 0.5} for k in range(i % 5)]
    print(json.dumps(o))
PY
"$BIN" convert "${OPTS[@]}" -q "$TMP/in.jsonl" "$TMP/in.vb"

echo "== with a schema registry"
"$BIN" convert "${OPTS[@]}" --registry "$REGISTRY" --key order_id "$TMP/in.vb" "kafka:$T"
"$BIN" convert "${OPTS[@]}" --registry "$REGISTRY" "kafka:$T" "$TMP/back.vb"
cmp "$TMP/in.vb" "$TMP/back.vb"
echo "== a second run appends"
"$BIN" convert "${OPTS[@]}" --registry "$REGISTRY" "$TMP/in.vb" "kafka:$T"
test "$("$BIN" convert "${OPTS[@]}" -q --registry "$REGISTRY" "kafka:$T" - | wc -l)" = $((2 * N))
echo "== a copybook that has gained a field reads the old messages"
sed '/PAY-TYPE  /i\           05  CHANNEL             PIC X(3).' examples/orders.cpy >"$TMP/orders2.cpy"
"$BIN" convert "${OPTS[@]}" -c "$TMP/orders2.cpy" --fill zeros --registry "$REGISTRY" "kafka:$T" "$TMP/new.vb"
"$BIN" convert "${OPTS[@]}" -c "$TMP/orders2.cpy" -q "$TMP/new.vb" "$TMP/new.jsonl"
test "$(grep -c '"channel":""' "$TMP/new.jsonl")" = $((2 * N))
echo "== without a registry"
"$BIN" convert "${OPTS[@]}" "$TMP/in.vb" "kafka:$T-bare"
"$BIN" convert "${OPTS[@]}" "kafka:$T-bare" "$TMP/bare.vb"
cmp "$TMP/in.vb" "$TMP/bare.vb"
if "$BIN" convert "${OPTS[@]}" --registry "$REGISTRY" "kafka:$T-bare" "$TMP/x.vb" 2>"$TMP/err"; then exit 1; fi
grep -q 'schema registry' "$TMP/err"
echo "== a topic that isn't there"
if "$BIN" convert "${OPTS[@]}" "kafka:$T-none" "$TMP/x.vb" 2>"$TMP/err"; then exit 1; fi
grep -q "there is no topic" "$TMP/err"
echo "all good"

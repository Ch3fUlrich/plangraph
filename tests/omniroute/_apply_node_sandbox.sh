# shellcheck shell=bash
# Stand-in OmniRoute CLI + REST gateway for apply.sh tests (tests/omniroute/test_apply_nodes.py).
# Moved from AutoOS tests/linux/34-ai-services.sh (_node_sandbox and helpers, sha b778a652) with the
# OmniRoute setup; the stand-ins reproduce the gateway contract described there. Source with ROOT set.

GATE_STUB_HOST_BINS='docker systemctl ssh npx node'
gate_stubs_make() {
    local _d="$1" _b _bins
    shift
    _bins="${*:-$GATE_STUB_HOST_BINS}"
    mkdir -p "$_d"
    : >"$_d/calls.log"
    for _b in $_bins; do
        printf '#!/bin/sh\nprintf "%%s %%s\\n" "%s" "$*" >>"%s/calls.log"\nexit 0\n' \
            "$_b" "$_d" >"$_d/$_b"
        chmod +x "$_d/$_b"
    done
}

_node_registry() {
    python3 - "$ROOT/catalog/ai-registry.json" "$1/registry.json" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1], encoding="utf-8"))
doc.setdefault("routes", {}).setdefault("spark-1.3-contributor", {})["unavailable_legs"] = {}
json.dump(doc, open(sys.argv[2], "w", encoding="utf-8"), indent=2)
PY
}

_node_sandbox() {
    local d
    d="$(mktemp -d)"
    mkdir -p "$d/bin"
    # D-852: a cleared D-825 gate hands apply.sh the gateway-start path next, and
    # that is a docker/systemctl call through the ai-stack helper. The host-mutating
    # set is stand-ins here; curl stays the case's own, which answers /api/health.
    gate_stubs_make "$d/hstub" $GATE_STUB_HOST_BINS
    : >"$d/calls.log"
    : >"$d/curl.log"
    : >"$d/argv.log"
    : >"$d/bearer.log"
    printf '[]\n' >"$d/nodes.json"
    printf '[]\n' >"$d/connections.json"
    printf '%s\n' openai meta-llama muse-code free-ai opencode-zen cheaperinference groq \
        >"$d/builtins.txt"
    cat >"$d/bin/omniroute" <<'NODECLI'
#!/usr/bin/env bash
d="$(cd "$(dirname "$0")/.." && pwd)"
printf '%s\n' "$*" >>"$d/calls.log"
printf '%s\n' "$*" >>"$d/argv.log"
if [[ "${1:-} ${2:-}" == "providers list" ]]; then
    # APPLYADOPT A: this is the divergence the live host shows today — the CLI
    # answers from its own ~/.omniroute store while the dockerised gateway's
    # REST list holds twice as many connections. $d/local_stale makes the list
    # answer nothing while /api/providers still serves connections.json, so a
    # test can tell the two sources apart.
    [[ -f "$d/local_stale" ]] && exit 0
    # The real columns (measured 2026-09-28): 8-char hex id, provider, name,
    # status. A node-bound connection's provider is its node id, which is why
    # apply.sh's own "already registered" scan cannot see it and the REST
    # connection check has to.
    python3 - "$d/connections.json" <<'PY'
import json, sys
for c in json.load(open(sys.argv[1], encoding="utf-8")):
    print("  %s %-22s %-16s active"
          % (str(c.get("id", ""))[:8], c.get("provider", ""), c.get("name", "")))
PY
    exit 0
fi
if [[ "${1:-} ${2:-}" == "providers available" ]]; then
    # The real CLI prints its .env banner, then the JSON document.
    printf '  Loaded env from /home/autoos-test/.omniroute/.env\n'
    # no_available: the banner with no document after it - what a CLI that
    # cannot answer the question at all looks like.
    [[ -f "$d/no_available" ]] && exit 0
    python3 - "$d/builtins.txt" <<'PY'
import json, sys
rows = [{"id": s, "name": s, "category": "api-key", "alias": s}
        for s in (l.strip() for l in open(sys.argv[1], encoding="utf-8")) if s]
print(json.dumps({"count": len(rows), "categories": ["api-key"], "providers": rows},
                 indent=2))
PY
    exit 0
fi
if [[ "${1:-} ${2:-}" == "providers add" ]]; then
    provider="${3:-}"
    shift 3
    name="$provider" cred=""
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --name) name="${2:-}"; shift 2 ;;
            --credential-env) cred="${2:-}"; shift 2 ;;
            *) shift ;;
        esac
    done
    if [[ -f "$d/fail_add" ]]; then
        key=""
        [[ -n "$cred" ]] && key="${!cred:-}"
        printf 'Error: no active credentials for %s (key %s)\n' "$provider" "$key" >&2
        exit 1
    fi
    known=0
    grep -qxF "$provider" "$d/builtins.txt" && known=1
    if [[ $known -eq 0 ]] && python3 - "$d/nodes.json" "$provider" <<'PY'
import json, sys
ids = [n.get("id") for n in json.load(open(sys.argv[1], encoding="utf-8"))]
sys.exit(0 if sys.argv[2] in ids else 1)
PY
    then known=1; fi
    if [[ $known -eq 0 ]]; then
        printf 'Error: Unknown provider: %s\n' "$provider" >&2
        exit 1
    fi
    python3 - "$d/connections.json" "$provider" "$name" <<'PY'
import json, sys
rows = json.load(open(sys.argv[1], encoding="utf-8"))
rows.append({"id": "%08x" % (len(rows) + 0xabcd), "provider": sys.argv[2],
             "name": sys.argv[3], "apiKey": "***", "isActive": True})
json.dump(rows, open(sys.argv[1], "w"), indent=1)
PY
    printf "Added provider connection '%s'.\n" "$name"
    exit 0
fi
exit 0
NODECLI
    cat >"$d/bin/curl" <<'NODECURL'
#!/usr/bin/env bash
d="$(cd "$(dirname "$0")/.." && pwd)"
printf '%s\n' "$*" >>"$d/argv.log"
method=GET url="" out="" fmt="" fail=0 has_body=0 cfg=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        -X|--request) method="${2:-GET}"; shift 2 ;;
        -o|--output) out="${2:-}"; shift 2 ;;
        -w|--write-out) fmt="${2:-}"; shift 2 ;;
        --config|-K) cfg="${2:-}"; shift 2 ;;
        --data|--data-raw|--data-binary|--data-urlencode) has_body=1; shift 2 ;;
        -m|--max-time|-H|--header) shift 2 ;;
        --fail) fail=1; shift ;;
        -s|-S) shift ;;
        -sf|-fs|-sS|-fsS) fail=1; shift ;;
        *) url="$1"; shift ;;
    esac
done
printf '%s %s\n' "$method" "$url" >>"$d/curl.log"
reply="" code=200
case "$url" in
    */api/health) reply='{"status":"ok"}' ;;
    */v1/models)
        # APPLYADOPT-2 H: this read carries the omniroute *client* key. The
        # stand-in takes the bearer out of apply.sh's own curl --config file and
        # records what it found, so a key sent as -H argv (readable in `ps` for
        # the lifetime of the call) cannot pass: with $d/require_bearer an empty
        # bearer answers 401.
        bearer=""
        [[ -n "$cfg" && -f "$cfg" ]] && bearer="$(sed -n 's/.*Bearer //p' "$cfg" |
            head -n 1 | tr -d '"')"
        printf 'bearer=%s\n' "${bearer:-none}" >>"$d/bearer.log"
        if [[ -f "$d/require_bearer" && -z "$bearer" ]]; then
            reply='{"error":"no bearer in the request"}'; code=401
        elif [[ -f "$d/models.json" ]]; then reply="$(cat "$d/models.json")"
        else reply='{"data":[]}'; fi ;;
    */api/provider-nodes*)
        if [[ "$method" == "GET" ]]; then
            if [[ -f "$d/stall" ]]; then
                # A call in flight: apply.sh is interrupted (SIGTERM) while its
                # two mktemp files - the curl config holding the manage key and
                # the response file - still exist. Marks the moment it started
                # answering, then answers two seconds later, so the test can
                # kill the run in between and still have a live process.
                rm -f "$d/stall"
                : >"$d/curl-stalled"
                sleep 2
            fi
            # The live shape (measured 2026-09-28): {"nodes":[…],"total":N,
            # "ccCompatibleProviderEnabled":false}.
            reply="$(python3 - "$d/nodes.json" <<'PY'
import json, sys
rows = json.load(open(sys.argv[1], encoding="utf-8"))
print(json.dumps({"nodes": rows, "total": len(rows),
                  "ccCompatibleProviderEnabled": False}))
PY
)"
        else
            req=""
            [[ $has_body -eq 1 ]] && req="$(cat)"
            printf '%s' "$req" >"$d/last_body.json"
            if [[ -f "$d/reserved" ]]; then
                # The gateway refuses a prefix that collides with one of its
                # reserved ids (omniroute src/shared/constants/
                # reservedProviderPrefixes.ts). This stand-in additionally
                # echoes the bearer token it refused with - read out of the very
                # curl config file apply.sh wrote - because that is the worst
                # case apply's redaction has to survive: a 4xx body that repeats
                # the request's own credential.
                bearer=""
                [[ -f "$cfg" ]] && bearer="$(sed -n 's/.*Bearer //p' "$cfg" |
                    head -n 1 | tr -d '"')"
                reply="$(python3 - "$req" "$bearer" <<'RESPY'
import json, sys
try:
    prefix = json.loads(sys.argv[1] or "{}").get("prefix", "?")
except ValueError:
    prefix = "?"
print(json.dumps({"error": {"message": '"%s" is a reserved provider prefix '
                                      '(refused with token %s)' % (prefix, sys.argv[2])}}))
RESPY
)"
                code=400
            else
                reply="$(python3 - "$d/nodes.json" "$d/builtins.txt" "$req" <<'PY'
import json, sys
try:
    body = json.loads(sys.argv[3] or "{}")
except ValueError:
    print(json.dumps({"error": {"message": "request body is not JSON"}}))
    sys.exit(1)
built = {l.strip() for l in open(sys.argv[2], encoding="utf-8") if l.strip()}
missing = [k for k in ("name", "prefix", "baseUrl") if not body.get(k)]
if missing:
    print(json.dumps({"error": {"message": "Missing " + ", ".join(missing)}}))
    sys.exit(1)
if body["prefix"] in built:
    print(json.dumps({"error": {"message":
          '"%s" is a reserved provider prefix' % body["prefix"]}}))
    sys.exit(1)
if body.get("type", "openai-compatible") == "openai-compatible" and not body.get("apiType"):
    print(json.dumps({"error": {"message": "Invalid OpenAI compatible API type"}}))
    sys.exit(1)
nodes = json.load(open(sys.argv[1], encoding="utf-8"))
node = {"id": "openai-compatible-chat-%08d" % (len(nodes) + 1),
        "type": body.get("type", "openai-compatible"), "apiType": body["apiType"],
        "name": body["name"], "prefix": body["prefix"], "baseUrl": body["baseUrl"]}
nodes.append(node)
json.dump(nodes, open(sys.argv[1], "w"), indent=1)
print(json.dumps(node))
PY
)" && code=201 || code=400
            fi
        fi ;;
    */api/providers*)
        # The live shape: {"connections":[…],"total":N}. The stored apiKey is a
        # stand-in, never a real value, and apply.sh must not print this body.
        # $d/no_rest makes the gateway refuse the read (a wrong-scope key, a
        # 5xx) instead: /api/health still answers, so the gateway reads "up".
        if [[ -f "$d/no_rest" ]]; then
            reply='{"error":"HTTP 503"}'
            code=503
        else
            # $d/partial_total reports a page that served fewer connections
            # than the document counts (APPLYADOPT-2 E): the shape of a
            # truncated list, which must not be read as "these are all there
            # is".
            reply="$(python3 - "$d/connections.json" <<'PY'
import json, os, sys
rows = json.load(open(sys.argv[1], encoding="utf-8"))
total = len(rows)
path = os.path.join(os.path.dirname(os.path.abspath(sys.argv[1])), "partial_total")
if os.path.exists(path):
    total = len(rows) + int(open(path, encoding="utf-8").read().strip() or 0)
print(json.dumps({"connections": rows, "total": total}))
PY
)"
        fi ;;
    *) reply='{}' ;;
esac
if [[ -n "$out" ]]; then printf '%s' "$reply" >"$out"; else printf '%s' "$reply"; fi
# -w is honoured for the one format apply.sh asks for, the status code.
[[ -n "$fmt" ]] && printf '%s' "$code"
[[ $fail -eq 1 && $code -ge 400 ]] && exit 22
exit 0
NODECURL
    chmod +x "$d/bin/omniroute" "$d/bin/curl"
    _node_registry "$d"
    printf '%s\n' "$d"
}
# _node_apply <dir> [apply args] - apply.sh against the two stand-ins. The
# manage key is the env var the CLI would inherit (OMNIROUTE_API_KEY), so the
# test can grep every recorded argv for it and show it never went there. The
# stand-in curl answers /api/health, so the gateway is "up" on a closed port.
# _node_apply <dir> [apply args] - apply.sh against the two stand-ins. A mutating run gets an
# offline GO for this checkout's HEAD (the gate still verifies the sha).
_node_apply() {
    local d="$1"
    shift
    local -a go=()
    [[ " $* " == *" --dry-run "* ]] || go=(--go OS-0 --go-sha "$(git -C "$ROOT" rev-parse HEAD)" --go-offline)
    PATH="$d/bin:$d/hstub:$PATH" AUTOOS_OMNIROUTE_URL="http://127.0.0.1:1" AUTOOS_KEYS_FILE="$d/keys.yml" \
        AUTOOS_REGISTRY_FILE="$d/registry.json" \
        OMNIROUTE_API_KEY="fake-manage-key-MUSEREG" \
        bash "$ROOT/deploy/omniroute/apply.sh" "$@" ${go[@]+"${go[@]}"} 2>&1
}
_node_post_count() {
    grep -c '^POST .*/api/provider-nodes' "$1/curl.log"
}
# _node_base_from_keys <dir> - meta_api stands in for a self-hosted provider (test data only).
_node_base_from_keys() {
    python3 - "$1/registry.json" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1], encoding="utf-8"))
doc["providers"]["meta_api"]["api_base"] = None
doc["providers"]["meta_api"]["base_from_keys"] = True
json.dump(doc, open(sys.argv[1], "w", encoding="utf-8"), indent=2)
PY
}

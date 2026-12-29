#!/usr/bin/env bash
# Checks for real what the runners of ../compose.yaml reach and what they do
# not reach.
#
#   bash examples/docker-claude/test/network.sh [--keep]
#
# It needs Docker 28 or newer, Docker Compose and the internet, and it uses the
# Docker that the environment names. It starts the example with a Crystalline
# of its own and a stand-in for Claude Code, so it needs no account. The only
# thing it sends to api.anthropic.com is a TLS handshake. At the end it removes
# its containers, networks, volumes and the images it built. --keep leaves them
# there. When a check or a step fails, it prints the proxy's log without the
# tokens before it removes anything.
#
# CRYSTALLINE_TAG picks the Crystalline image (default 0.41.0).
set -euo pipefail

keep=no
case "${1:-}" in
  '') ;;
  --keep) keep=yes ;;
  *)
    echo 'usage: network.sh [--keep]' >&2
    exit 2
    ;;
esac

example="$(cd "$(dirname "$0")/.." && pwd)"
# Docker mounts files from here, so the path must not go through a link.
TEST_FILES="$(cd "$(mktemp -d)" && pwd -P)"
: >"$TEST_FILES/no-env"
# These win over the person's own .env, which --env-file leaves out as well.
export TEST_FILES CRYSTALLINE_HOST=crystalline.test CRYSTALLINE_PATH=''
export CRYSTALLINE_TAG="${CRYSTALLINE_TAG:-0.41.0}"

compose() {
  docker compose -p crystalline-runner-test --env-file "$TEST_FILES/no-env" \
    -f "$example/compose.yaml" -f "$example/test/compose.test.yaml" "$@"
}

down() { compose down --volumes --remove-orphans --rmi local --timeout 10; }

# Drops every line that holds one of the test's tokens.
without_tokens() { grep -vF -f <(cat "$TEST_FILES"/*-token) || true; }

started=no
cleanup() {
  code=$?
  trap - EXIT
  if [ "$started" = yes ] && [ "$code" -ne 0 ]; then
    echo "The proxy's log:" >&2
    compose logs --no-log-prefix proxy 2>&1 | without_tokens >&2 || true
    echo "network.sh failed. The reason is above the proxy's log: the FAIL lines, or the last message of the step that failed." >&2
  fi
  if [ "$started" = yes ] && [ "$keep" = yes ]; then
    echo "Left running as the Compose project crystalline-runner-test, files in $TEST_FILES."
    exit "$code"
  fi
  if [ "$started" = yes ]; then
    down >"$TEST_FILES/down" 2>&1 || {
      cat "$TEST_FILES/down" >&2
      code=1
    }
  fi
  rm -rf "$TEST_FILES"
  exit "$code"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

passed=0
failed=0
pass() {
  passed=$((passed + 1))
  echo "ok    $1"
}
fail() {
  failed=$((failed + 1))
  echo "FAIL  $1: $2" >&2
}

# expect <what> <pattern> <command...>: the output of the command must match the
# whole pattern. An error of the command itself never matches.
expect() {
  local what="$1" pattern="$2" output shown
  shift 2
  output="$("$@" 2>&1)" || output="$output (exit code $?)"
  if grep -Eqx -- "$pattern" <<<"${output//$'\n'/ }"; then
    pass "$what"
  else
    shown="$(without_tokens <<<"$output")"
    [ "$shown" = "$output" ] || shown="$shown (without the lines that hold a token)"
    fail "$what" "got '$shown', wanted '$pattern'"
  fi
}

# wait_for <seconds> <what> <command...>: tries again until the command works.
wait_for() {
  local limit="$1" what="$2" start="$SECONDS"
  shift 2
  until "$@" >"$TEST_FILES/wait" 2>&1; do
    if [ $((SECONDS - start)) -ge "$limit" ]; then
      echo "Gave up after $limit seconds waiting for $what:" >&2
      without_tokens <"$TEST_FILES/wait" >&2
      compose logs --tail 30 2>&1 | without_tokens >&2 || true
      exit 1
    fi
    sleep 2
  done
}

runner() { compose exec -T reflect "$@"; }
probe() { runner node /probe.mjs "$@"; }
outside() { compose exec -T caddy "$@"; }

# Without -n Squid asks for the name of an address, and whoever owns an address
# chooses that name. No test from here can show it, so look at the file.
if [ "$(grep -c '^acl [a-z]* dstdomain' "$example/squid.conf")" = 2 ] &&
  [ "$(grep -c '^acl [a-z]* dstdomain -n ' "$example/squid.conf")" = 2 ]; then
  pass 'both host rules of squid.conf have -n'
else
  fail 'both host rules of squid.conf have -n' 'one is missing'
fi

server="$(docker version --format '{{.Server.Version}}')"
if [ "${server%%.*}" -lt 28 ]; then
  echo "This Docker server is $server. The example needs Docker 28 or newer." >&2
  exit 2
fi

# Start.
echo 'sk-ant-oat01-made-up-for-the-network-test' >"$TEST_FILES/claude-token"
started=yes
# What a run with --keep left there.
down >/dev/null 2>&1
compose build --quiet
compose up --detach --quiet-pull crystalline caddy proxy
root=/data/caddy/pki/authorities/local/root.crt
wait_for 120 "Caddy's certificate" outside test -s "$root"
outside cat "$root" >"$TEST_FILES/caddy-root.crt"
wait_for 180 'Crystalline' outside wget -q -O /dev/null http://crystalline:7411/health
compose exec -T crystalline crystalline agents add runner --loops reflect,evolve |
  grep -Eo 'cag_[0-9a-f]{64}' >"$TEST_FILES/crystalline-token"
# As in the setup: the container's user reads the files, the folder keeps
# others out.
chmod 644 "$TEST_FILES"/*-token "$TEST_FILES/caddy-root.crt"
compose up --detach reflect evolve
answers() { grep -qx 'Crystalline answers.' <<<"$(compose logs --no-log-prefix "$1")"; }
wait_for 180 'the reflect runner to reach Crystalline' answers reflect
wait_for 180 'the evolve runner to reach Crystalline' answers evolve

# What must work.
status() { runner crystalline reflect status --no-counts >/dev/null && echo ok; }
expect 'the runner asks Crystalline through the proxy' ok status
expect 'tunnel to api.anthropic.com:443, with a checked certificate' ok \
  probe connect api.anthropic.com:443

# Addresses for the checks below. Each one answers from the outer network, else
# a refusal inside would prove nothing.
anthropic="$(outside getent ahostsv4 api.anthropic.com | awk 'NR == 1 { print $1 }')"
caddy="$(outside getent ahostsv4 crystalline.test | awk 'NR == 1 { print $1 }')"
[ -n "$anthropic" ] && [ -n "$caddy" ] || {
  echo 'An address for the checks is missing.' >&2
  exit 1
}
for address in 1.1.1.1 "$anthropic" "$caddy"; do
  outside nc -z -w 10 "$address" 443 || {
    echo "$address does not answer on port 443 from the outer network." >&2
    exit 1
  }
done
outside getent hosts example.com >/dev/null

# What the proxy refuses.
for target in example.com:443 platform.claude.com:443 x.api.anthropic.com:443 1.1.1.1:443 \
  "$anthropic:443" api.anthropic.com:80 crystalline.test:7411; do
  expect "no tunnel to $target" 403 probe connect "$target"
done
expect 'no tunnel to example.com:443 with the host header api.anthropic.com' 403 \
  probe connect example.com:443 api.anthropic.com
# On port 443 only `deny !CONNECT` refuses it. The answer could come from the
# other side too, so the proxy's log has to have it.
for url in http://api.anthropic.com/ http://api.anthropic.com:443/ \
  http://proxy:3128/squid-internal-mgr/info; do
  expect "no plain GET of $url" 403 probe get "$url"
done
denied() { compose logs --no-log-prefix proxy | grep -Eo "TCP_DENIED/403 [0-9]+ $1 "; }
for request in 'CONNECT example.com:443' 'GET http://api.anthropic.com:443/'; do
  expect "the proxy's log has the refused $request" "(TCP_DENIED/403 [0-9]+ $request *)+" \
    denied "$request"
done

# What the network refuses. ECONNREFUSED is not in the list: it would come from
# a host that was reached.
expect 'TCP to the proxy, so the next checks mean something' ok probe direct proxy:3128
unreachable='ENETUNREACH|EHOSTUNREACH|ETIMEDOUT|timeout'
for address in 1.1.1.1 "$anthropic" "$caddy"; do
  expect "no way to $address:443 without the proxy" "$unreachable" probe direct "$address:443"
done
# With an internal network that is not isolated, the Docker host has an address
# in it, and its services answer there. Without one Docker says 'invalid IP' or
# nothing.
gateway() { docker network inspect crystalline-runner-test_inside --format '{{range .IPAM.Config}}{{.Gateway}}{{end}}'; }
expect "the Docker host has no address in the runners' network" '(invalid IP)?' gateway
expect 'no DNS lookup of example.com without the proxy' 'ENOTFOUND|EAI_AGAIN|timeout' \
  probe dns example.com
default_routes() { runner cat /proc/net/route | awk 'NR > 1 && $2 == "00000000"' | wc -l | tr -d ' '; }
expect 'no default route' 0 default_routes

# What a process in a container may do. CapBnd is the set it could ever get: a
# user other than root has an empty CapEff anyway. Only shell builtins, because
# the proxy's image has no `cat`.
rights() {
  # shellcheck disable=SC2016 # the shell in the container expands these
  compose exec -T "$1" /bin/sh -c '
    while read -r key value rest; do
      case "$key" in Uid: | CapEff: | CapBnd: | NoNewPrivs:) echo "$key $value" ;; esac
    done </proc/self/status
    while read -r device folder type options rest; do
      [ "$folder" != / ] || echo "root: ${options%%,*}"
    done </proc/self/mounts'
}
limited='CapEff: 0{16} CapBnd: 0{16} NoNewPrivs: 1 root: ro'
expect 'the runner: its user, no capabilities, no new privileges, a read-only file system' \
  "Uid: 65532 $limited" rights reflect
expect 'the proxy: its user, no capabilities, no new privileges, a read-only file system' \
  "Uid: 584792 $limited" rights proxy
writes() { runner sh -c 'if touch "$1" 2>/dev/null; then echo written; else echo refused; fi' sh "$1"; }
# Every user may write to /var/tmp, so only the read-only file system refuses.
expect 'no write to /var/tmp/x' refused writes /var/tmp/x
expect 'a write to /data/x' written writes /data/x

# The proxy takes one plain host name and nothing else.
refuses_host() {
  local name state log
  name="$(compose run --detach --no-deps -e "CRYSTALLINE_HOST=$1" proxy 2>/dev/null | tail -n 1)"
  for _ in $(seq 1 30); do
    state="$(docker inspect --format '{{.State.Status}} {{.State.ExitCode}}' "$name")"
    [ "${state%% *}" != exited ] || break
    sleep 1
  done
  log="$(docker logs "$name" 2>&1)"
  echo "$state, $(wc -l <<<"$log" | tr -d ' ') line: $log"
  docker rm --force "$name" >/dev/null
}
for host in '' .com 'a b' https://x '*'; do
  expect "the proxy does not start with the host '$host'" \
    'exited 2, 1 line: CRYSTALLINE_HOST .*' refuses_host "$host"
done

# The logs. The runners' lines were seen above, so they are not empty.
compose logs --no-log-prefix >"$TEST_FILES/logs" 2>&1
for name in claude-token crystalline-token; do
  if grep -qFf "$TEST_FILES/$name" "$TEST_FILES/logs"; then
    fail "no log holds the $name" 'one does'
  else
    pass "no log holds the $name"
  fi
done

echo "network.sh: $passed passed, $failed failed"
[ "$failed" -eq 0 ]

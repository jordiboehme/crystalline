#!/bin/sh
# Tests of crystalline-runner.sh with a stand-in claude, crystalline and
# sleep. No network, no login, no waiting.
#
#   sh examples/runner/crystalline-runner-test.sh [shell to run the script with]
set -u

script="$(cd "$(dirname "$0")" && pwd)/crystalline-runner.sh"
shell="$(command -v "${1:-sh}")" || {
  echo "no shell '$1'" >&2
  exit 2
}
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# Every secret holds this mark, and no output may have it.
mark='do-not-print'
token="tok-$mark"
key="key-$mark"
agent="cag_$mark"
url='https://crystalline.example.com'

mkdir "$tmp/bin" "$tmp/state" "$tmp/folder"
cat >"$tmp/bin/claude" <<'STUB'
#!/bin/sh
[ "$*" = --version ] || exit 9
[ ! -e "$STATE/claude-broken" ] || exit 1
echo '2.1.355 (Claude Code)'
STUB
# `status` fails as often as $STATE/failures says. `watch` writes down what
# it got.
cat >"$tmp/bin/crystalline" <<'STUB'
#!/bin/sh
if [ "${2-}" = status ]; then
  echo "$*" >>"$STATE/status"
  echo 'the status table'
  [ ! -e "$STATE/hangs" ] || exec /bin/sleep 60
  [ "$(wc -l <"$STATE/status")" -gt "$(cat "$STATE/failures")" ] && exit 0
  echo 'error: connection refused' >&2
  exit 2
fi
echo "$$" >"$STATE/pid"
echo "$*" >"$STATE/watch"
env >"$STATE/env"
exit 7
STUB
# With $STATE/stop the runner gets SIGTERM while it waits.
cat >"$tmp/bin/sleep" <<'STUB'
#!/bin/sh
echo "$*" >>"$STATE/sleeps"
[ ! -e "$STATE/stop" ] || kill -TERM "$PPID"
STUB
chmod +x "$tmp/bin/claude" "$tmp/bin/crystalline" "$tmp/bin/sleep"

printf '%s\n' "$token" >"$tmp/token"
printf '%s\r\n' "$token" >"$tmp/token-crlf"
printf '\n' >"$tmp/token-empty"
printf '%s\n' "$token" >"$tmp/token-locked"
chmod 000 "$tmp/token-locked"

passed=0
failed=0
name=''

# check <what> <command...>: the command must end with 0.
check() {
  what="$1"
  shift
  if "$@"; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    printf 'FAIL: %s: %s\n' "$name" "$what" >&2
    sed "s/[^ ]*${mark}[^ ]*/[secret]/g; s/^/  | /" "$tmp/out" >&2
  fi
}

# begin <name>: a new case with nothing left from the one before.
begin() {
  name="$1"
  rm -rf "$tmp/state"
  mkdir "$tmp/state"
  echo 0 >"$tmp/state/failures"
}

# run <exit code> <VAR=value...> -- <arguments...>: runs the script with
# these variables only, after a server and its token. The stand-in for `watch`
# ends with 7, so 7 means the runner started.
run() {
  want="$1"
  shift
  vars=0
  for arg in "$@"; do
    [ "$arg" != -- ] || break
    vars=$((vars + 1))
  done
  # Moves the variables behind the arguments, then the words that run the
  # script between them, so every word stays one word.
  i=0
  while [ "$i" -lt "$vars" ]; do
    set -- "$@" "$1"
    shift
    i=$((i + 1))
  done
  shift
  words=$(($# - vars))
  set -- "$@" "$shell" "$script"
  i=0
  while [ "$i" -lt "$words" ]; do
    set -- "$@" "$1"
    shift
    i=$((i + 1))
  done
  env -i PATH="$tmp/bin:/usr/bin:/bin" STATE="$tmp/state" \
    CRYSTALLINE_REMOTE_URL="$url" CRYSTALLINE_REMOTE_TOKEN="$agent" "$@" >"$tmp/out" 2>&1 &
  pid=$!
  code=0
  wait "$pid" || code=$?
  check "exit code $code, wanted $want" [ "$code" -eq "$want" ]
  check 'a secret is in the output' no_secret "$tmp/out"
  if [ "$want" -eq 7 ]; then
    check 'watch did not take the place of the script' is "$tmp/state/pid" "$pid"
    check 'a secret is in the arguments of watch' no_secret "$tmp/state/watch"
  else
    check 'watch started' [ ! -e "$tmp/state/watch" ]
  fi
}

no_secret() { ! grep -q "$mark" "$1"; }
is() { [ "$(cat "$1")" = "$2" ]; }
says() { check "does not say: $1" grep -qxF -- "$1" "$tmp/out"; }
says_part() { check "does not name: $1" grep -qF -- "$1" "$tmp/out"; }
silent_on() { check "says: $1" lacks "$1" "$tmp/out"; }
lacks() { ! grep -qF -- "$1" "$2"; }
got() { check "watch did not get $1" grep -qxF -- "$1" "$tmp/state/env"; }
got_no() { check "watch got $1" lacks "$1=" "$tmp/state/env"; }
lines() { [ "$(wc -l <"$1")" -eq "$2" ]; }

# The loop.
usage='usage: crystalline-runner <reflect|evolve> [watch flags...]'
begin 'loop both'
run 2 CLAUDE_CODE_OAUTH_TOKEN="$token" -- both
says "$usage"
begin 'no loop'
run 2 CLAUDE_CODE_OAUTH_TOKEN="$token" --
says "$usage"

# The token.
begin 'token file'
run 7 CLAUDE_CODE_OAUTH_TOKEN_FILE="$tmp/token" -- reflect --runner docker
check 'wrong arguments' is "$tmp/state/watch" 'reflect watch --runner docker'
got "CLAUDE_CODE_OAUTH_TOKEN=$token"
got_no CLAUDE_CODE_OAUTH_TOKEN_FILE
silent_on Warning
says 'Claude Code: 2.1.355'
says 'Crystalline answers.'
silent_on 'the status table'
check 'wrong status call' is "$tmp/state/status" 'reflect status --no-counts'
begin 'the other loop, and a flag with a space'
run 7 CLAUDE_CODE_OAUTH_TOKEN_FILE="$tmp/token" -- evolve --domain 'a b'
check 'wrong arguments' is "$tmp/state/watch" 'evolve watch --domain a b'
check 'wrong status call' is "$tmp/state/status" 'evolve status --no-counts'
begin 'token file with a Windows line end'
run 7 CLAUDE_CODE_OAUTH_TOKEN_FILE="$tmp/token-crlf" -- reflect
got "CLAUDE_CODE_OAUTH_TOKEN=$token"
begin 'token in the variable, an empty file variable'
run 7 CLAUDE_CODE_OAUTH_TOKEN="$token" CLAUDE_CODE_OAUTH_TOKEN_FILE= -- reflect
got "CLAUDE_CODE_OAUTH_TOKEN=$token"
got_no CLAUDE_CODE_OAUTH_TOKEN_FILE
begin 'token file, an empty variable'
run 7 CLAUDE_CODE_OAUTH_TOKEN= CLAUDE_CODE_OAUTH_TOKEN_FILE="$tmp/token" -- reflect
got "CLAUDE_CODE_OAUTH_TOKEN=$token"
begin 'variable and file'
run 2 CLAUDE_CODE_OAUTH_TOKEN="$token" CLAUDE_CODE_OAUTH_TOKEN_FILE="$tmp/token" -- reflect
says_part 'both set; keep one'
for file in missing folder token-empty token-locked; do
  # Root may read every file.
  if [ "$file" = token-locked ] && [ -r "$tmp/$file" ]; then
    echo 'skipped: a locked token file, because this user may read it'
    continue
  fi
  begin "token file: $file"
  run 2 CLAUDE_CODE_OAUTH_TOKEN_FILE="$tmp/$file" -- reflect
  says_part "$tmp/$file"
done
for value in "sk-ant-oat01-$mark" "\"sk-ant-oat01-$mark\"" " sk-ant-oat01-$mark" "sk-$mark"; do
  begin 'the token itself in the file variable'
  run 2 CLAUDE_CODE_OAUTH_TOKEN_FILE="$value" -- reflect
  says 'CLAUDE_CODE_OAUTH_TOKEN_FILE holds a token. Set it to the path of a file with the token.'
done

# The other logins.
no_login='No login: set CLAUDE_CODE_OAUTH_TOKEN_FILE, see docs/automation.md'
begin 'no login'
run 2 -- reflect
says "$no_login"
begin 'only empty logins'
run 2 CLAUDE_CODE_OAUTH_TOKEN= CLAUDE_CODE_OAUTH_TOKEN_FILE= ANTHROPIC_API_KEY= \
  ANTHROPIC_AUTH_TOKEN= -- reflect
says "$no_login"
for other in ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN; do
  begin "token and $other"
  run 7 CLAUDE_CODE_OAUTH_TOKEN_FILE="$tmp/token" "$other=$key" -- reflect
  says "Warning: $other is set too. Claude Code uses it instead of your subscription, and every call costs money."
  begin "token and an empty $other"
  run 7 CLAUDE_CODE_OAUTH_TOKEN_FILE="$tmp/token" "$other=" -- reflect
  silent_on Warning
  got_no "$other"
done
begin 'only the key'
run 7 ANTHROPIC_API_KEY="$key" -- reflect
says 'Login: an Anthropic API key, paid per call.'
silent_on Warning
got "ANTHROPIC_API_KEY=$key"
got_no CLAUDE_CODE_OAUTH_TOKEN
begin 'only the auth token'
run 7 ANTHROPIC_AUTH_TOKEN="$key" -- reflect
says 'Login: ANTHROPIC_AUTH_TOKEN, paid per call.'
got "ANTHROPIC_AUTH_TOKEN=$key"

# The cloud providers, the same list as in crates/cli/src/automation/usage.rs.
for switch in CLAUDE_CODE_USE_BEDROCK CLAUDE_CODE_USE_VERTEX CLAUDE_CODE_USE_FOUNDRY \
  CLAUDE_CODE_USE_ANTHROPIC_AWS CLAUDE_CODE_USE_MANTLE; do
  begin "only $switch"
  run 7 "$switch=1" -- reflect
  says "Login: $switch, paid per call."
  silent_on Warning
  got "$switch=1"
  begin "token and $switch"
  run 7 CLAUDE_CODE_OAUTH_TOKEN_FILE="$tmp/token" "$switch=true" -- reflect
  says "Warning: $switch is set too. Claude Code uses it instead of your subscription, and every call costs money."
done
for off in '' 0 false FALSE; do
  begin "token and a provider switched off with '$off'"
  run 7 CLAUDE_CODE_OAUTH_TOKEN_FILE="$tmp/token" CLAUDE_CODE_USE_BEDROCK="$off" -- reflect
  silent_on Warning
  begin "only a provider switched off with '$off'"
  run 2 CLAUDE_CODE_USE_BEDROCK="$off" -- reflect
  says "$no_login"
done
begin 'a provider beside both paid logins and the token'
run 7 CLAUDE_CODE_OAUTH_TOKEN="$token" ANTHROPIC_API_KEY="$key" ANTHROPIC_AUTH_TOKEN="$key" \
  CLAUDE_CODE_USE_VERTEX=1 -- reflect
says_part 'Warning: CLAUDE_CODE_USE_VERTEX is set too.'
silent_on 'Warning: ANTHROPIC'

# Claude Code.
begin 'Claude Code does not start'
: >"$tmp/state/claude-broken"
run 2 CLAUDE_CODE_OAUTH_TOKEN="$token" -- reflect
says 'Claude Code does not start in this image.'
begin 'no Claude Code'
mv "$tmp/bin/claude" "$tmp/claude-away"
run 2 CLAUDE_CODE_OAUTH_TOKEN="$token" -- reflect
says 'Claude Code is missing in this image.'
mv "$tmp/claude-away" "$tmp/bin/claude"

# The token for Crystalline. Without one the command line would ask this
# machine instead of the server.
no_token='CRYSTALLINE_REMOTE_URL is set, but the token for Crystalline is missing. Set CRYSTALLINE_REMOTE_TOKEN_FILE to a readable file with the token.'
printf '%s\n' "$agent" >"$tmp/agent"
begin 'no token for Crystalline'
run 2 CLAUDE_CODE_OAUTH_TOKEN="$token" CRYSTALLINE_REMOTE_TOKEN= -- reflect
says "$no_token"
begin 'a blank token for Crystalline'
run 2 CLAUDE_CODE_OAUTH_TOKEN="$token" CRYSTALLINE_REMOTE_TOKEN=' ' -- reflect
says "$no_token"
for file in missing folder token-empty token-locked "$agent"; do
  [ "$file" != token-locked ] || [ ! -r "$tmp/$file" ] || continue
  begin "token file for Crystalline: $file"
  run 2 CLAUDE_CODE_OAUTH_TOKEN="$token" CRYSTALLINE_REMOTE_TOKEN= \
    CRYSTALLINE_REMOTE_TOKEN_FILE="$tmp/$file" -- reflect
  says "$no_token"
done
begin 'token file for Crystalline'
run 7 CLAUDE_CODE_OAUTH_TOKEN="$token" CRYSTALLINE_REMOTE_TOKEN= \
  CRYSTALLINE_REMOTE_TOKEN_FILE="$tmp/agent" -- reflect
got "CRYSTALLINE_REMOTE_TOKEN_FILE=$tmp/agent"
begin 'token and token file for Crystalline'
run 2 CLAUDE_CODE_OAUTH_TOKEN="$token" CRYSTALLINE_REMOTE_TOKEN_FILE="$tmp/agent" -- reflect
says 'CRYSTALLINE_REMOTE_TOKEN and CRYSTALLINE_REMOTE_TOKEN_FILE are both set; keep one'
for address in '' ' '; do
  begin "no server address: '$address'"
  run 7 CLAUDE_CODE_OAUTH_TOKEN="$token" CRYSTALLINE_REMOTE_URL="$address" \
    CRYSTALLINE_REMOTE_TOKEN= -- reflect
done

# The path in the address. Compose puts it right behind the host name, so
# without its slash the address names another host.
slash="CRYSTALLINE_PATH is 'crystalline'. It must start with a slash, for example /crystalline."
begin 'a path without its slash'
run 2 CLAUDE_CODE_OAUTH_TOKEN="$token" CRYSTALLINE_PATH=crystalline -- reflect
says "$slash"
for path in '' /crystalline; do
  begin "a path of '$path'"
  run 7 CLAUDE_CODE_OAUTH_TOKEN="$token" CRYSTALLINE_PATH="$path" -- reflect
done

# Crystalline.
begin 'status fails twice'
echo 2 >"$tmp/state/failures"
run 7 CLAUDE_CODE_OAUTH_TOKEN="$token" -- reflect
says 'Crystalline answers.'
says 'error: connection refused'
check 'not 3 tries' lines "$tmp/state/status" 3
begin 'status always fails'
echo 99 >"$tmp/state/failures"
run 7 CLAUDE_CODE_OAUTH_TOKEN="$token" -- reflect
says "Crystalline cannot be used yet at $url. The reason is above. The runner goes on and asks again."
silent_on 'does not answer'
silent_on 'Crystalline answers.'
check 'not 6 tries' lines "$tmp/state/status" 6
check 'not 5 waits' lines "$tmp/state/sleeps" 5
check 'not 5 seconds' [ "$(sort -u "$tmp/state/sleeps")" = 5 ]
begin 'a status call that hangs'
: >"$tmp/state/hangs"
run 7 CLAUDE_CODE_OAUTH_TOKEN="$token" CRYSTALLINE_RUNNER_TIMEOUT=1 -- reflect
says "Crystalline does not answer yet at $url. The runner goes on and asks again."
check 'not 6 tries' lines "$tmp/state/status" 6
begin 'no timeout program'
run 2 CLAUDE_CODE_OAUTH_TOKEN="$token" PATH="$tmp/bin" -- reflect
says 'The program timeout is missing in this image.'
begin 'another wait'
echo 1 >"$tmp/state/failures"
run 7 CLAUDE_CODE_OAUTH_TOKEN="$token" CRYSTALLINE_RUNNER_WAIT=1 -- reflect
check 'not 1 second' is "$tmp/state/sleeps" 1
for wait in 5x '' -1 1.5; do
  begin "a wait of '$wait'"
  echo 1 >"$tmp/state/failures"
  run 7 CLAUDE_CODE_OAUTH_TOKEN="$token" CRYSTALLINE_RUNNER_WAIT="$wait" -- reflect
  check 'not 5 seconds' is "$tmp/state/sleeps" 5
done
begin 'stopped while it waits'
echo 99 >"$tmp/state/failures"
: >"$tmp/state/stop"
run 143 CLAUDE_CODE_OAUTH_TOKEN="$token" -- reflect
check 'not stopped at once' lines "$tmp/state/status" 1

echo "crystalline-runner under $shell: $passed passed, $failed failed"
[ "$failed" -eq 0 ]

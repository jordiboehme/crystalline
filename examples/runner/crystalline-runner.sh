#!/bin/sh
# crystalline-runner <reflect|evolve> [watch flags...]
#
# Checks the login and the way to Crystalline, says what it found, and then
# becomes `crystalline <loop> watch`. A missing login, a missing Claude Code or
# a missing token for Crystalline ends it with exit code 2, and so does a
# CRYSTALLINE_PATH without its slash. A Crystalline that does not answer or
# refuses the token does not: `watch` goes on asking.
#
# CLAUDE_CODE_OAUTH_TOKEN_FILE names a file with the token from
# `claude setup-token`, for example a Docker secret. Claude Code does not know
# this variable, so the script puts the token into CLAUDE_CODE_OAUTH_TOKEN. It
# never prints a token or a key.
#
# CRYSTALLINE_RUNNER_WAIT is the seconds between two tries to reach
# Crystalline (default 5), CRYSTALLINE_RUNNER_TIMEOUT the seconds one try may
# take (default 10).
set -u

# The shell is the container's first process, which gets no default action
# for a stop signal. After `exec` the signals go to `crystalline` itself.
trap 'exit 143' TERM
trap 'exit 130' INT

die() {
  echo "$1" >&2
  exit 2
}

loop="${1:-}"
case "$loop" in
  reflect | evolve) shift ;;
  *) die 'usage: crystalline-runner <reflect|evolve> [watch flags...]' ;;
esac

# Compose and GitHub Actions pass a variable nobody filled in as an empty
# one. It counts as not set.
[ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ] || unset CLAUDE_CODE_OAUTH_TOKEN
[ -n "${ANTHROPIC_API_KEY:-}" ] || unset ANTHROPIC_API_KEY
[ -n "${ANTHROPIC_AUTH_TOKEN:-}" ] || unset ANTHROPIC_AUTH_TOKEN
file="${CLAUDE_CODE_OAUTH_TOKEN_FILE:-}"
unset CLAUDE_CODE_OAUTH_TOKEN_FILE

if [ -n "$file" ]; then
  [ -z "${CLAUDE_CODE_OAUTH_TOKEN:-}" ] ||
    die 'CLAUDE_CODE_OAUTH_TOKEN and CLAUDE_CODE_OAUTH_TOKEN_FILE are both set; keep one'
  # The messages below print the path, so it must not be the token.
  case "$file" in
    sk-* | *sk-ant-*) die 'CLAUDE_CODE_OAUTH_TOKEN_FILE holds a token. Set it to the path of a file with the token.' ;;
  esac
  [ -e "$file" ] || die "The token file $file does not exist."
  # Docker makes a folder when the file of a bind mount is missing.
  [ ! -d "$file" ] || die "The token file $file is a folder."
  [ -r "$file" ] || die "The token file $file is not readable for user $(id -u)."
  # A token has no white space. This drops the line end of the file.
  CLAUDE_CODE_OAUTH_TOKEN="$(tr -d '[:space:]' <"$file")"
  [ -n "$CLAUDE_CODE_OAUTH_TOKEN" ] || die "The token file $file is empty."
  export CLAUDE_CODE_OAUTH_TOKEN
fi

# The login Claude Code takes before the subscription, the first one first.
# A cloud provider comes before every other login. 0, false and empty count as
# off. The list is the one in crates/cli/src/automation/usage.rs.
paid=''
value=''
for name in CLAUDE_CODE_USE_BEDROCK CLAUDE_CODE_USE_VERTEX CLAUDE_CODE_USE_FOUNDRY \
  CLAUDE_CODE_USE_ANTHROPIC_AWS CLAUDE_CODE_USE_MANTLE; do
  eval "value=\${$name:-}"
  case "$value" in
    '' | 0 | [Ff][Aa][Ll][Ss][Ee]) ;;
    *)
      paid="$name"
      break
      ;;
  esac
done
if [ -n "$paid" ]; then
  :
elif [ -n "${ANTHROPIC_AUTH_TOKEN:-}" ]; then
  paid=ANTHROPIC_AUTH_TOKEN
elif [ -n "${ANTHROPIC_API_KEY:-}" ]; then
  paid=ANTHROPIC_API_KEY
fi
if [ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ]; then
  [ -z "$paid" ] ||
    echo "Warning: $paid is set too. Claude Code uses it instead of your subscription, and every call costs money." >&2
elif [ "$paid" = ANTHROPIC_API_KEY ]; then
  echo 'Login: an Anthropic API key, paid per call.'
elif [ -n "$paid" ]; then
  echo "Login: $paid, paid per call."
else
  die 'No login: set CLAUDE_CODE_OAUTH_TOKEN_FILE, see docs/automation.md'
fi

command -v claude >/dev/null || die 'Claude Code is missing in this image.'
version="$(claude --version)" || die 'Claude Code does not start in this image.'
# It prints "2.1.355 (Claude Code)".
echo "Claude Code: ${version%% *}"

# The compose files put CRYSTALLINE_PATH right behind the host name, so without
# its slash the address names another host. Nothing else reads the variable.
case "${CRYSTALLINE_PATH:-}" in
  '' | /*) unset CRYSTALLINE_PATH ;;
  *) die "CRYSTALLINE_PATH is '$CRYSTALLINE_PATH'. It must start with a slash, for example /crystalline." ;;
esac

# With an address and no token, `crystalline` asks the daemon on this machine
# instead of the server. An empty or unreadable token file is no token.
case "${CRYSTALLINE_REMOTE_URL:-}" in
  *[![:space:]]*)
    token="${CRYSTALLINE_REMOTE_TOKEN:-}"
    file="${CRYSTALLINE_REMOTE_TOKEN_FILE:-}"
    if [ -n "$token" ] && [ -n "$file" ]; then
      die 'CRYSTALLINE_REMOTE_TOKEN and CRYSTALLINE_REMOTE_TOKEN_FILE are both set; keep one'
    fi
    [ -z "$file" ] || token="$(tr -d '[:space:]' 2>/dev/null <"$file")"
    case "$token" in
      *[![:space:]]*) ;;
      *) die 'CRYSTALLINE_REMOTE_URL is set, but the token for Crystalline is missing. Set CRYSTALLINE_REMOTE_TOKEN_FILE to a readable file with the token.' ;;
    esac
    ;;
esac

command -v timeout >/dev/null || die 'The program timeout is missing in this image.'
# Only whole numbers. For `timeout`, 0 would mean no limit.
wait="${CRYSTALLINE_RUNNER_WAIT:-}"
case "$wait" in '' | *[!0-9]*) wait=5 ;; esac
limit="${CRYSTALLINE_RUNNER_TIMEOUT:-}"
case "$limit" in '' | 0* | *[!0-9]*) limit=10 ;; esac

# One call that needs the address, the proxy, the certificate and the token
# to be right. Its error goes to the log. The limit is there because the shell
# notices a stop signal only after the call.
answers=yes
tries=1
until timeout -k 5 "$limit" crystalline "$loop" status --no-counts >/dev/null; do
  code=$?
  if [ "$tries" -eq 6 ]; then
    where="${CRYSTALLINE_REMOTE_URL:-this machine}"
    # `timeout` ends with 124, or 137 when it had to kill the call. That call
    # wrote no reason. Every other one did, for example a refused token.
    case "$code" in
      124 | 137) echo "Crystalline does not answer yet at $where. The runner goes on and asks again." >&2 ;;
      *) echo "Crystalline cannot be used yet at $where. The reason is above. The runner goes on and asks again." >&2 ;;
    esac
    answers=no
    break
  fi
  tries=$((tries + 1))
  sleep "$wait"
done
[ "$answers" = no ] || echo 'Crystalline answers.'

exec crystalline "$loop" watch "$@"

#!/usr/bin/env bash
#
# Tests of rerun-outages.sh. No network: `decide` reads the fixtures, and
# `sweep` and `run` meet a fake `gh` that stands first in PATH, serves files
# and writes down every request that is not a GET.
#
#   bash scripts/ci/rerun-outages-test.sh
#
# A fixture named after a run (...-<run id>-<attempt>.json) is that attempt as
# GitHub reported it, reduced to the fields `decide` reads. The hand-*.json
# ones are made up.
set -uo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/rerun-outages.sh"
fixtures="$here/fixtures/outages"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

failed=0
passed=0
ok() { passed=$((passed + 1)); }
bad() {
  failed=$((failed + 1))
  echo "FAIL: $1" >&2
  [ -z "${2:-}" ] || printf '      %s\n' "$2" >&2
}

# --- decide ---------------------------------------------------------------

# decides <fixture> <the whole answer, or the start of a `keep: `>
decides() {
  local out rc=0
  out="$(bash "$script" decide "$fixtures/$1.json" 2>&1)" || rc=$?
  if [ "$rc" -ne 0 ]; then
    bad "decide $1 exits $rc" "$out"
  elif [ "$2" = rerun ] && [ "$out" = rerun ]; then
    ok
  elif [ "$2" != rerun ] && [[ "$out" == "$2"* ]] && [ "$(wc -l <<<"$out")" -eq 1 ]; then
    ok
  else
    bad "decide $1: wanted '$2'" "$out"
  fi
}

decides lost-runner-pull-request-51062523424-1 rerun
decides lost-runner-release-45432558540-1 rerun
decides api-outage-release-51085910811-2 rerun
decides failed-tests-49695682283-1 'keep: test (ubuntu-latest)'
decides failed-attest-48771792321-1 'keep: release / publish release'
decides hand-lost-runner-and-failed-test 'keep: test (ubuntu-latest)'
decides hand-lost-runner-and-cancelled-job 'keep: test (ubuntu-latest)'
decides hand-lost-runner-and-another-failure-annotation 'keep: test (macos-latest)'
decides hand-cancelled-by-a-person 'keep: test (macos-latest)'
decides hand-cancelled-before-a-runner 'keep: test (macos-latest)'
decides hand-lost-message-on-a-job-with-a-runner 'keep: test (macos-latest)'
decides hand-outage-message-on-a-cancelled-job 'keep: release / publish the Fluid image'
decides hand-api-outage-and-another-failure-annotation 'keep: release / publish the Fluid image'
decides hand-failed-test-quotes-the-outage 'keep: test (ubuntu-latest)'
decides hand-cancelled-leg-beside-another-jobs-outage 'keep: release / build the Reverie image (amd64)'
decides hand-cancelled-leg-beside-a-failed-leg 'keep: release / build the Reverie image (arm64)'
decides hand-cancelled-leg-that-a-person-stopped 'keep: release / build the Reverie image (amd64)'
decides hand-cancelled-leg-that-also-failed 'keep: release / build the Reverie image (amd64)'
decides hand-failed-leg-with-the-strategy-annotation 'keep: release / build the Reverie image (amd64)'
decides hand-only-ci-passed-failed 'keep: no job'
decides hand-failure-without-annotations 'keep: test (ubuntu-latest)'
decides hand-timed-out-beside-a-lost-runner 'keep: test (ubuntu-latest)'
decides hand-still-running-beside-a-lost-runner 'keep: test (ubuntu-latest)'
decides hand-nothing-failed 'keep: no job'
decides hand-empty 'keep: '

# Every fixture is asserted above, so a new one cannot lie there unused.
for f in "$fixtures"/*.json; do
  name="$(basename "$f" .json)"
  if grep -q "^decides $name " "$0"; then ok; else bad "no assertion for the fixture $name"; fi
done

# What is no list of jobs is an error, never an answer.
for text in '' 'not json' '{"message": "Server Error"}' 'null'; do
  printf '%s' "$text" >"$tmp/broken.json"
  if out="$(bash "$script" decide "$tmp/broken.json" 2>&1)"; then
    bad "decide accepts '$text'" "$out"
  else
    ok
  fi
done

# --- sweep and run, with a fake gh ----------------------------------------

mkdir -p "$tmp/bin"
cat >"$tmp/bin/gh" <<'GH'
#!/usr/bin/env bash
# gh api [flags] <path>: answers with the file $FAKE/<path, with / as _ and
# without the query>. No file is a 404, a file named .error is a 503, or what gh
# says when the file holds a text. Several files (.2) are the pages of a
# --paginate call.
[ "$1" = api ] || exit 64
shift
method=GET path='' pages=''
while [ "$#" -gt 0 ]; do
  case "$1" in
    --method | -X) method="$2"; shift ;;
    --paginate) pages=1 ;;
    --silent) ;;
    -*) echo "fake gh: unknown flag $1" >&2; exit 64 ;;
    *) path="$1" ;;
  esac
  shift
done
file="$FAKE/$(sed 's/?.*//; s|/|_|g' <<<"$path")"
if [ "$method" != GET ]; then echo "$method $path" >>"$FAKE/requests"; fi
if [ -s "$file.error" ]; then
  cat "$file.error" >&2
  exit 1
fi
if [ -e "$file.error" ]; then
  echo '{"message":"No server is currently available to service your request."}'
  echo 'gh: No server is currently available to service your request. (HTTP 503)' >&2
  exit 1
fi
if [ "$method" != GET ]; then exit 0; fi
if [ ! -e "$file" ]; then
  echo '{"message":"Not Found","status":"404"}'
  echo 'gh: Not Found (HTTP 404)' >&2
  exit 1
fi
cat "$file"
if [ -n "$pages" ] && [ -e "$file.2" ]; then cat "$file.2"; fi
GH
chmod +x "$tmp/bin/gh"

export GITHUB_REPOSITORY=owner/repo
export FAKE="$tmp/fake"
api="$FAKE/repos_owner_repo"

reset() {
  rm -rf "$FAKE"
  mkdir -p "$FAKE"
  : >"$FAKE/requests"
  echo '{"total_count":0,"workflow_runs":[]}' >"${api}_actions_workflows_ci.yml_runs"
}

# add_run <id> <attempt> <branch> <head sha> <sha of the branch> <head repository> <fixture>
# An empty sha of the branch means the branch is gone.
add_run() {
  local list="${api}_actions_workflows_ci.yml_runs"
  jq --argjson id "$1" --argjson attempt "$2" --arg branch "$3" --arg sha "$4" --arg from "$6" \
    '.workflow_runs += [{id: $id, run_attempt: $attempt, conclusion: "failure", head_branch: $branch,
       head_sha: $sha, head_repository: (if $from == "" then null else {full_name: $from} end)}]
     | .total_count += 1' "$list" >"$list.new" && mv "$list.new" "$list"
  if [ -n "$5" ]; then
    printf '{"object":{"sha":"%s"}}\n' "$5" >"${api}_git_ref_heads_${3//\//_}"
  fi
  add_jobs "$1" "$2" "$7"
}

# The jobs and the annotations of one attempt, in the shape of the API. A
# notice stands beside the failure annotations, as GitHub sends it.
add_jobs() {
  local n i
  jq --argjson run "$1" '{total_count: length, jobs: [to_entries[] | .value + {id: ($run * 1000 + .key)}
       | del(.annotations) | .steps = [range(.steps) | {name: "step"}]]}' \
    "$fixtures/$3.json" >"${api}_actions_runs_$1_attempts_$2_jobs"
  n="$(jq length "$fixtures/$3.json")"
  for ((i = 0; i < n; i++)); do
    jq --argjson i "$i" '[{annotation_level: "notice", message: "Longer queue times."}]
      + [.[$i].annotations[] | {annotation_level: "failure", message: .}]' \
      "$fixtures/$3.json" >"${api}_check-runs_$(($1 * 1000 + i))_annotations"
  done
}

# check <what> <wanted exit: 0 or 1> <wanted requests, one per line> <text in the output> <arguments...>
check() {
  local what="$1" want_rc="$2" want_requests="$3" want_text="$4" out rc=0 got
  shift 4
  out="$(PATH="$tmp/bin:$PATH" bash "$script" "$@" 2>&1)" || rc=$?
  got="$(cat "$FAKE/requests")"
  if [ "$rc" -ne "$want_rc" ]; then
    bad "$what: exit $rc, wanted $want_rc" "$out"
  elif [ "$got" != "$want_requests" ]; then
    bad "$what: wanted the requests '$want_requests', got '$got'" "$out"
  elif ! grep -qF -- "$want_text" <<<"$out"; then
    bad "$what: the output lacks '$want_text'" "$out"
  else
    ok
  fi
}

lost='lost-runner-pull-request-51062523424-1'
rerun_7='POST repos/owner/repo/actions/runs/7/rerun-failed-jobs'
rerun_8='POST repos/owner/repo/actions/runs/8/rerun-failed-jobs'

reset
check 'nothing failed' 0 '' 'no failed run' sweep

reset
add_run 7 1 fix/a aaa aaa owner/repo "$lost"
check 'a lost runner is restarted' 0 "$rerun_7" 'run 7' sweep
reset
add_run 7 1 fix/a aaa aaa owner/repo "$lost"
check 'a dry run restarts nothing' 0 '' 'would restart' sweep --dry-run

reset
add_run 7 1 main aaa aaa owner/repo api-outage-release-51085910811-2
check 'an API outage is restarted' 0 "$rerun_7" 'run 7' sweep

reset
add_run 7 1 fix/a aaa aaa owner/repo failed-tests-49695682283-1
check 'a real failure is kept' 0 '' 'keep: test (ubuntu-latest)' sweep

reset
add_run 7 1 fix/a aaa bbb owner/repo "$lost"
check 'an old commit is skipped' 0 '' 'not the newest commit' sweep

reset
add_run 7 1 fix/a aaa '' owner/repo "$lost"
check 'a deleted branch is skipped' 0 '' 'gone' sweep

reset
add_run 7 1 fix/a aaa aaa someone/repo "$lost"
check 'a fork is skipped' 0 '' 'another repository' sweep
reset
add_run 7 1 fix/a aaa aaa '' "$lost"
check 'a deleted fork is skipped' 0 '' 'another repository' sweep

reset
add_run 7 11 fix/a aaa aaa owner/repo "$lost"
check 'attempt 11 is restarted' 0 "$rerun_7" 'run 7' sweep
reset
add_run 7 12 fix/a aaa aaa owner/repo "$lost"
check 'attempt 12 is the last' 0 '' '::warning::' sweep
check 'the warning names the address' 0 '' 'https://github.com/owner/repo/actions/runs/7' sweep
reset
add_run 7 12 fix/a aaa aaa owner/repo failed-tests-49695682283-1
check 'attempt 12 with a real failure is only kept' 0 '' 'keep: test (ubuntu-latest)' sweep

# An error of the API never restarts the run it hit and does not hold up the
# other runs. An outage of the API is a warning, because the next sweep looks
# again. Every other error fails the sweep.
forbidden='gh: Resource not accessible by integration (HTTP 403)'
for broken in git_ref_heads_fix_a actions_runs_7_attempts_1_jobs; do
  reset
  add_run 7 1 fix/a aaa aaa owner/repo "$lost"
  add_run 8 1 fix/b ccc ccc owner/repo "$lost"
  : >"${api}_$broken.error"
  check "an outage of the API ($broken)" 0 "$rerun_8" '::warning::' sweep
  reset
  add_run 7 1 fix/a aaa aaa owner/repo "$lost"
  add_run 8 1 fix/b ccc ccc owner/repo "$lost"
  echo "$forbidden" >"${api}_$broken.error"
  check "an API error ($broken)" 1 "$rerun_8" '::error::' sweep
done
reset
add_run 7 1 fix/a aaa aaa owner/repo "$lost"
for f in "${api}"_check-runs_7*_annotations; do : >"$f.error"; done
check 'an outage of the API (annotations)' 0 '' '::warning::' sweep
for f in "${api}"_check-runs_7*_annotations; do echo "$forbidden" >"$f.error"; done
check 'an API error (annotations)' 1 '' '::error::' sweep
reset
add_run 7 1 fix/a aaa aaa owner/repo "$lost"
: >"${api}_actions_runs_7_rerun-failed-jobs.error"
check 'an outage of the API (restart)' 0 "$rerun_7" '::warning::' sweep
echo "$forbidden" >"${api}_actions_runs_7_rerun-failed-jobs.error"
: >"$FAKE/requests"
check 'a restart GitHub refuses' 1 "$rerun_7" '::error::' sweep

# One real error is enough, in whatever order the runs come.
for broken in 'fix_a fix_b' 'fix_b fix_a'; do
  reset
  add_run 7 1 fix/a aaa aaa owner/repo "$lost"
  add_run 8 1 fix/b ccc ccc owner/repo "$lost"
  : >"${api}_git_ref_heads_${broken% *}.error"
  echo "$forbidden" >"${api}_git_ref_heads_${broken#* }.error"
  check "an outage and an error ($broken)" 1 '' '::error::' sweep
done

# What gh says about an outage, and about anything else.
runs="${api}_actions_workflows_ci.yml_runs"
while IFS= read -r says; do
  reset
  printf '%b\n' "$says" >"$runs.error"
  check "the list of runs: $says" 0 '' '::warning::' sweep
done <<'SAYS'
gh: Server Error (HTTP 500)
gh: HTTP 502
gh: No server is currently available to service your request. (HTTP 503)
error connecting to api.github.com\ncheck your internet connection or https://githubstatus.com
Get "https://api.github.com/repos/owner/repo": dial tcp 140.82.121.6:443: i/o timeout
Post "https://api.github.com/repos/owner/repo": EOF
unexpected EOF
SAYS
while IFS= read -r says; do
  reset
  printf '%s\n' "$says" >"$runs.error"
  check "the list of runs: $says" 1 '' '::error::' sweep
done <<'SAYS'
gh: Bad credentials (HTTP 401)
gh: API rate limit exceeded for installation. (HTTP 403)
gh: HTTP 404
gh: Validation Failed: HTTP 500 is no value (HTTP 422)
gh: To use GitHub CLI in a GitHub Actions workflow, set the GH_TOKEN environment variable.
SAYS
reset
echo '{"message":"odd"}' >"$runs"
check 'an answer without a list of runs' 1 '' '::error::' sweep
reset
echo '{"workflow_runs": [' >"$runs"
check 'a list of runs that breaks off' 1 '' '::error::' sweep

reset
add_run 7 1 fix/a aaa aaa owner/repo hand-empty
check 'an empty list of jobs' 1 '' '::error::' sweep

# The jobs come in pages, and a short answer is an error.
reset
add_run 7 1 fix/a aaa aaa owner/repo hand-lost-runner-and-failed-test
jobs="${api}_actions_runs_7_attempts_1_jobs"
cp "$jobs" "$tmp/all"
jq '.jobs |= .[:2]' "$tmp/all" >"$jobs"
check 'a list of jobs that is too short' 1 '' 'found 2, expected 4' sweep
jq '.jobs |= .[2:]' "$tmp/all" >"$jobs.2"
check 'the second page counts' 0 '' 'keep: test (ubuntu-latest)' sweep

# An answer jq cannot read is named with its run.
reset
add_run 7 1 fix/a aaa aaa owner/repo "$lost"
echo 'not json' >"${api}_git_ref_heads_fix_a"
check 'a branch answer that is no JSON' 1 '' 'newest commit of the branch of run 7' sweep
reset
add_run 7 1 fix/a aaa aaa owner/repo "$lost"
for f in "${api}"_check-runs_7*_annotations; do echo 'not json' >"$f"; done
check 'an annotations answer that is no JSON' 1 '' 'in run 7' sweep

# run: one past attempt, never a restart.
reset
add_jobs 7 3 "$lost"
check 'run says rerun' 0 '' 'rerun' run 7 3 --dry-run
check 'run without --dry-run is refused' 2 '' 'usage' run 7 3
check 'run wants numbers' 2 '' 'usage' run 7 x --dry-run
check 'run of an unknown attempt' 1 '' '::error::' run 7 4 --dry-run
reset
: >"${api}_actions_runs_7_attempts_3_jobs.error"
check 'run fails also on an outage' 1 '' '::error::' run 7 3 --dry-run
check 'an unknown command' 2 '' 'usage' restart
check 'an unknown flag' 2 '' 'usage' sweep --dryrun

echo "rerun-outages: $passed passed, $failed failed"
[ "$failed" -eq 0 ]

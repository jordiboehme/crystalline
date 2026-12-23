#!/usr/bin/env bash
#
# Restarts CI runs that failed only because of an outage at GitHub.
#
#   bash scripts/ci/rerun-outages.sh sweep [--dry-run]
#
# goes over the runs of ci.yml from the last 24 hours that ended as a
# failure, and restarts the failed jobs of each run that `decide` clears. It
# skips a run of a fork, a run of a deleted branch, and a run whose commit is
# no longer the newest one of its branch. Attempt 12 is the last: such a run
# gets a ::warning:: with its address instead. With --dry-run it restarts
# nothing. An error of the API never reads as a restart: the run it hit is
# left alone, and the other runs are still looked at. When GitHub answered with
# a 5xx or did not answer at all, that is one more outage: it gets a
# ::warning::, and the next sweep looks again. Any other error is an ::error::
# and makes the exit status 1.
#
#   bash scripts/ci/rerun-outages.sh run <run-id> <attempt> --dry-run
#
# prints the decision for one past attempt. It never restarts.
#
#   bash scripts/ci/rerun-outages.sh decide <jobs.json>
#
# is the decision itself, without the network. The file holds every job of
# one attempt as [{name, conclusion, runner_id, steps, annotations}], where
# steps is their number and annotations are the messages of the job's failure
# annotations. It prints `rerun` or `keep: <reason>`. A list without jobs is
# kept; a file that is no such list is an error.
#
# A run is restarted when at least one job shows one of the reasons below and
# every other job that did not pass follows from it:
#
# - `ci-passed`, which fails whenever a job it waits for did not pass
# - a leg of a matrix job that GitHub cancelled because another leg of the
#   same job failed, and that other leg shows a reason
#
# Anything else keeps the run as it is: a real failure is never retried.
#
# `sweep` and `run` need gh with a token (GH_TOKEN on GitHub Actions, `gh auth
# login` locally). The repository is $GITHUB_REPOSITORY, else
# jordiboehme/crystalline.
#
set -euo pipefail

# The outages that allow a restart, each with all of its marks. `runner` says
# whether the job got a runner: without one it has runner_id 0 and no steps.
# Every failure annotation of the job, and there is at least one, starts with
# `says`. A second annotation of another kind, such as "Process completed with
# exit code 1.", means the job failed by itself too.
reasons='[
  {
    "reason": "lost runner",
    "conclusion": "cancelled",
    "runner": false,
    "says": "The job was not acquired by Runner of type hosted"
  },
  {
    "reason": "API outage",
    "conclusion": "failure",
    "runner": true,
    "says": "No server is currently available to service your request."
  }
]'

# GitHub allows 50 restarts of a run. Twelve attempts at two an hour are
# about six hours of outage; after that somebody should look.
last_attempt=12

repo="${GITHUB_REPOSITORY:-jordiboehme/crystalline}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

usage() {
  echo "usage: rerun-outages.sh decide <jobs.json> | sweep [--dry-run] | run <run-id> <attempt> --dry-run" >&2
  exit 2
}

# shellcheck disable=SC2016 # the $ are jq's
decision='
  def says($start): (.annotations | length) > 0 and all(.annotations[]; startswith($start));

  def shows($r):
    .conclusion == $r.conclusion
    and (if $r.runner then .runner_id > 0 and .steps > 0 else .runner_id == 0 and .steps == 0 end)
    and says($r.says);

  def outage: . as $job | any($reasons[]; . as $r | $job | shows($r));

  # "build (arm64)" is a leg of "build"; a job without brackets has no legs.
  def matrix: (capture("^(?<job>.+) \\([^()]*\\)$") | .job) // null;

  def cancelled_with($matrices):
    # The brackets are needed: jq 1.8 binds `A and B as $m` as `(A and B) as $m`.
    .conclusion == "cancelled"
    and ((.name | matrix) as $m | $m != null and any($matrices[]; . == $m))
    and any(.annotations[]; startswith("The strategy configuration was canceled because "))
    and all(.annotations[]; startswith("The strategy configuration was canceled because ")
                            or . == "The operation was canceled.");

  if length != 1 or (.[0] | type) != "array" then error("no list of jobs") else .[0] end
  | if length == 0 then "keep: the run has no jobs" else
      map(select(.conclusion != "success" and .conclusion != "skipped"))
      | map(select(outage)) as $out
      | [$out[].name | matrix | select(. != null)] as $matrices
      | map(select((outage
                    or (.name == "ci-passed" and .conclusion == "failure")
                    or cancelled_with($matrices)) | not)) as $others
      | if ($others | length) > 0 then
          $others[0]
          | "keep: \(.name) ended as \(.conclusion // "not finished") and shows no outage"
          | gsub("[\\r\\n]"; " ")
        elif ($out | length) == 0 then "keep: no job shows an outage"
        else "rerun" end
    end'

decide() {
  local answer
  if ! answer="$(jq -rs --argjson reasons "$reasons" "$decision" "$1")" || [ -z "$answer" ]; then
    echo "::error::$1 is not a list of jobs" >&2
    return 1
  fi
  printf '%s\n' "$answer"
}

# get <file> <path> [flags]: one GET, all of its pages, into the file. The
# message of a failure stays in $tmp/err.
get() {
  local file="$1" path="$2"
  shift 2
  if ! gh api "$@" "$path" >"$file" 2>"$tmp/err"; then
    return 1
  fi
}

# Whether $tmp/err is what gh says about a 5xx, or about a request that got no
# answer or only a part of one.
no_answer() {
  grep -qE '(^gh: |\()HTTP 5[0-9][0-9]\)?$' "$tmp/err" \
    || grep -qE '^(error connecting to |(Get|Post) "?https?://|unexpected EOF|read tcp |stream error: |http2: )' "$tmp/err"
}

# The status of `api_error` for an outage in a sweep. Its callers pass the
# status on with a plain `return`.
outage=3
sweeping=false

api_error() {
  local kind=error status=1
  if [ "$sweeping" = true ] && no_answer; then
    kind=warning status=$outage
  fi
  echo "::$kind::$1: $(tr '\r\n' '  ' <"$tmp/err")" >&2
  return "$status"
}

# Writes the jobs of one attempt in the form `decide` reads. Fails when any
# part of it is missing, because a job that is not in the list could be the
# one that really failed.
collect() {
  local run="$1" attempt="$2" out="$3" id counts found expected
  : >"$tmp/err"
  get "$tmp/jobs" "repos/$repo/actions/runs/$run/attempts/$attempt/jobs?per_page=100" --paginate \
    || api_error "could not read the jobs of run $run attempt $attempt" || return
  counts="$(jq -rs '"\(map(.jobs[]) | length) \(.[0].total_count)"' "$tmp/jobs" 2>"$tmp/err")" \
    || api_error "could not count the jobs of run $run attempt $attempt" || return
  read -r found expected <<<"$counts"
  if [ "$found" = 0 ] || [ "$found" != "$expected" ]; then
    echo "found $found, expected $expected" >"$tmp/err"
    api_error "the list of jobs of run $run attempt $attempt is empty or not complete" || return 1
  fi

  # Only a job that did not pass is asked for its annotations. A job's id is
  # the id of its check run.
  jq -r '.jobs[] | select(.conclusion != "success" and .conclusion != "skipped") | .id' \
    "$tmp/jobs" >"$tmp/ids" 2>"$tmp/err" \
    || api_error "could not read the job ids of run $run attempt $attempt" || return
  : >"$tmp/annotations"
  while read -r id; do
    get "$tmp/page" "repos/$repo/check-runs/$id/annotations?per_page=100" --paginate \
      || api_error "could not read the annotations of job $id in run $run" || return
    jq -cs --arg id "$id" \
      '{id: $id, says: [.[][] | select(.annotation_level == "failure") | .message // ""]}' \
      "$tmp/page" >>"$tmp/annotations" 2>"$tmp/err" \
      || api_error "could not read the annotations of job $id in run $run" || return
  done <"$tmp/ids"

  jq -s --slurpfile annotations "$tmp/annotations" '
    ($annotations | map({key: .id, value: .says}) | from_entries) as $says
    | [.[].jobs[] | {name, conclusion, runner_id, steps: (.steps | length),
                     annotations: ($says[.id | tostring] // [])}]' \
    "$tmp/jobs" >"$out" 2>"$tmp/err" \
    || api_error "could not put the jobs of run $run attempt $attempt together" || return
}

# Looks at one failed run and restarts it when it may. Fails on an error, with
# the status of `api_error`.
visit() {
  local run="$1" attempt="$2" sha="$3" branch="$4" dry_run="$5" tip answer
  # The lookup by name takes a / in a branch as it is, but not a # or a %.
  local ref
  ref="$(jq -rn --arg b "$branch" '$b | split("/") | map(@uri) | join("/")' 2>"$tmp/err")" \
    || api_error "could not encode the branch of run $run" || return
  if ! get "$tmp/ref" "repos/$repo/git/ref/heads/$ref"; then
    if grep -q 'HTTP 404' "$tmp/err"; then
      echo "run $run: skipped, its branch $branch is gone"
      return 0
    fi
    api_error "could not look up the branch of run $run" || return
  fi
  : >"$tmp/err"
  tip="$(jq -er '.object.sha' "$tmp/ref" 2>"$tmp/err")" \
    || api_error "could not read the newest commit of the branch of run $run" || return
  if [ "$tip" != "$sha" ]; then
    echo "run $run: skipped, its commit is not the newest commit of $branch"
    return 0
  fi

  collect "$run" "$attempt" "$tmp/collected" || return
  answer="$(decide "$tmp/collected")" || return 1
  if [ "$answer" != rerun ]; then
    echo "run $run attempt $attempt: $answer"
  elif [ "$attempt" -ge "$last_attempt" ]; then
    echo "::warning::GitHub still has an outage at attempt $attempt, so this run is not restarted any more: https://github.com/$repo/actions/runs/$run"
  elif [ "$dry_run" = true ]; then
    echo "run $run attempt $attempt: would restart its failed jobs"
  else
    gh api --method POST --silent "repos/$repo/actions/runs/$run/rerun-failed-jobs" 2>"$tmp/err" \
      || api_error "could not restart run $run" || return
    echo "run $run attempt $attempt: restarted its failed jobs"
  fi
}

sweep() {
  local dry_run="$1" since run attempt sha own branch status failed=0
  sweeping=true
  # jq has the same clock on macOS and Linux; `date` takes other flags.
  since="$(jq -rn 'now - 86400 | floor | todate')"
  : >"$tmp/err"
  get "$tmp/runs" \
    "repos/$repo/actions/workflows/ci.yml/runs?status=failure&created=%3E%3D$since&per_page=100" --paginate \
    || api_error "could not list the failed runs" || return "$(($? == outage ? 0 : 1))"
  # The branch comes last, so `read` takes whatever it holds.
  jq -r --arg repo "$repo" '
    .workflow_runs[] | select(.conclusion == "failure")
    | "\(.id) \(.run_attempt) \(.head_sha) \(.head_repository.full_name == $repo) \(.head_branch)"' \
    "$tmp/runs" >"$tmp/list" 2>"$tmp/err" \
    || api_error "the answer holds no list of runs" || return 1

  if [ ! -s "$tmp/list" ]; then
    echo "rerun-outages: no failed run since $since"
    return 0
  fi
  while read -r run attempt sha own branch; do
    if [ "$own" != true ]; then
      echo "run $run: skipped, it comes from another repository"
    else
      status=0
      visit "$run" "$attempt" "$sha" "$branch" "$dry_run" </dev/null || status=$?
      if [ "$status" -ne 0 ] && [ "$status" -ne "$outage" ]; then failed=1; fi
    fi
  done <"$tmp/list"
  return "$failed"
}

is_number() {
  case "$1" in '' | *[!0-9]*) return 1 ;; esac
}

case "${1:-}" in
  decide)
    [ "$#" -eq 2 ] || usage
    decide "$2"
    ;;
  sweep)
    case "$#:${2:-}" in
      1:) sweep false ;;
      2:--dry-run) sweep true ;;
      *) usage ;;
    esac
    ;;
  run)
    # --dry-run is required, so nobody takes this for a way to restart.
    if [ "$#" -ne 4 ] || [ "$4" != --dry-run ] || ! is_number "$2" || ! is_number "$3"; then
      usage
    fi
    collect "$2" "$3" "$tmp/collected"
    decide "$tmp/collected"
    ;;
  *) usage ;;
esac

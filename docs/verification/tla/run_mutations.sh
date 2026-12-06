#!/usr/bin/env bash
# Mutation checks: each mutation removes one guard from Start/Claim.
# Every mutation MUST produce a TLC counterexample for its expected
# invariant. If a mutation passes, the model or invariant is too weak
# (vacuous truth risk).
#
# A nonzero TLC exit alone is NOT a kill: TLC also exits nonzero on
# parse, config, and environment errors. A kill counts only when the
# TLC output contains the invariant-violation line for the expected
# invariant. Any other nonzero exit fails this script as a harness
# error, so a broken setup can never masquerade as four kills.
#
# Usage: TLA2TOOLS=/path/to/tla2tools.jar ./run_mutations.sh
set -u
cd "$(dirname "$0")"
JAR="${TLA2TOOLS:-tla2tools.jar}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

if ! command -v java >/dev/null 2>&1; then
  echo "ERROR: java not found on PATH; cannot run TLC." >&2
  exit 2
fi
if [ ! -f "$JAR" ]; then
  echo "ERROR: TLA2TOOLS jar not found: $JAR" >&2
  echo "Set TLA2TOOLS=/path/to/tla2tools.jar and retry." >&2
  exit 2
fi

# run_mutation <name> <expected-invariant> <mutator...>
run_mutation() {
  name="$1"; expected="$2"; shift 2
  cp AgentDockApproval.tla "$WORK/$name.tla"
  sed -i "s/MODULE AgentDockApproval/MODULE $name/" "$WORK/$name.tla"
  "$@" "$WORK/$name.tla"
  cp AgentDockApproval.cfg "$WORK/$name.cfg"
  java -jar "$JAR" -workers 2 -config "$WORK/$name.cfg" "$WORK/$name.tla" >"$WORK/$name.log" 2>&1
  status=$?
  if grep -q "Invariant $expected is violated" "$WORK/$name.log"; then
    echo "mutation killed (counterexample found): $name"
    grep -m1 "Invariant $expected is violated" "$WORK/$name.log"
    return 0
  fi
  if [ "$status" -eq 0 ]; then
    echo "MUTATION SURVIVED (bad): $name produced no counterexample" >&2
    return 1
  fi
  echo "ERROR: TLC failed for $name without violating $expected (exit $status)." >&2
  echo "This is a harness/model error, not a mutation kill. Last log lines:" >&2
  tail -n 20 "$WORK/$name.log" >&2
  return 1
}

fail=0

# 1. Stale approval: accept any granted approval, not just current head.
run_mutation MutStaleApproval NoStaleApprovalStart \
  sed -i 's|/\\ approvedHead\[t\] = head\[t\]|/\\ approvedHead[t] /= None|' || fail=1

# 2. Two owners: drop the empty-claims guard and make Claim add to the
#    existing claim set instead of replacing it.
mut_two_owners() {
  sed -i 's|/\\ claims\[t\] = {}|/\\ TRUE|' "$1"
  sed -i 's|claims'"'"' = \[claims EXCEPT !\[t\] = {i}\]|claims'"'"' = [claims EXCEPT ![t] = claims[t] \\cup {i}]|' "$1"
}
run_mutation MutTwoOwners AtMostOneOwner mut_two_owners || fail=1

# 3. Replay: drop the completed-head guard in Start.
run_mutation MutReplay NoCompletedReplay \
  sed -i 's|/\\ head\[t\] \\notin completedHeads\[t\]|/\\ TRUE|' || fail=1

# 4. Start from unknown without reconciliation.
run_mutation MutUnknownStart NoStartFromUnknown \
  sed -i 's|/\\ effect\[t\] = "none"|/\\ effect[t] \\in {"none", "unknown"}|' || fail=1

exit $fail

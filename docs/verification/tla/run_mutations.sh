#!/usr/bin/env bash
# Mutation checks: each mutation removes one guard from Start/Claim.
# Every mutation MUST produce a TLC counterexample. If a mutation passes,
# the model or invariant is too weak (vacuous truth risk).
#
# Usage: TLA2TOOLS=/path/to/tla2tools.jar ./run_mutations.sh
set -u
cd "$(dirname "$0")"
JAR="${TLA2TOOLS:-tla2tools.jar}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

run_mutation() {
  name="$1"; shift
  cp AgentDockApproval.tla "$WORK/$name.tla"
  sed -i "s/MODULE AgentDockApproval/MODULE $name/" "$WORK/$name.tla"
  "$@" "$WORK/$name.tla"
  cp AgentDockApproval.cfg "$WORK/$name.cfg"
  if java -jar "$JAR" -workers 2 -config "$WORK/$name.cfg" "$WORK/$name.tla" >"$WORK/$name.log" 2>&1; then
    echo "MUTATION SURVIVED (bad): $name"
    return 1
  else
    echo "mutation killed (counterexample found): $name"
    grep -m1 "Invariant .* is violated" "$WORK/$name.log" || true
    return 0
  fi
}

fail=0

# 1. Stale approval: accept any granted approval, not just current head.
run_mutation MutStaleApproval \
  sed -i 's|/\\ approvedHead\[t\] = head\[t\]|/\\ approvedHead[t] /= None|' || fail=1

# 2. Two owners: drop the empty-claims guard and make Claim add to the
#    existing claim set instead of replacing it.
mut_two_owners() {
  sed -i 's|/\\ claims\[t\] = {}|/\\ TRUE|' "$1"
  sed -i 's|claims'"'"' = \[claims EXCEPT !\[t\] = {i}\]|claims'"'"' = [claims EXCEPT ![t] = claims[t] \\cup {i}]|' "$1"
}
run_mutation MutTwoOwners mut_two_owners || fail=1

# 3. Replay: drop the completed-head guard in Start.
run_mutation MutReplay \
  sed -i 's|/\\ head\[t\] \\notin completedHeads\[t\]|/\\ TRUE|' || fail=1

# 4. Start from unknown without reconciliation.
run_mutation MutUnknownStart \
  sed -i 's|/\\ effect\[t\] = "none"|/\\ effect[t] \\in {"none", "unknown"}|' || fail=1

exit $fail

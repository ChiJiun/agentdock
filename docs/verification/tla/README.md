# TLA+ pilot: approval, integration ownership, no-replay

Status: pilot model for the verification workflow in Issue #66. This model
checks safety invariants for a bounded approval/integration system. It does
not prove patch correctness, GitHub settings, provider behavior, or full
liveness.

## Files

- `AgentDockApproval.tla` — the model.
- `AgentDockApproval.cfg` — proof config (safety invariants; must pass).
- `AgentDockApprovalWitness.cfg` — witness config (every invariant must
  FAIL with a counterexample trace, proving the scenario is reachable).
- `run_mutations.sh` — mutation checks; each guard removal must produce a
  counterexample.

## Bounds

| Constant | Bound | Reason |
| --- | ---: | --- |
| `Tasks` | 2 | Catches cross-task approval/evidence confusion |
| `Heads` | 3 | Old head, new head, one later head |
| `Integrators` | 2 | Minimum shape that can violate at-most-one ownership |
| `MaxAttempts` | 2 | Crash plus one retry; verified bound (see Run results) |

The witness checks run at `MaxAttempts = 3` (set in
`AgentDockApprovalWitness.cfg`); the mutation checks copy the proof
config and run at `MaxAttempts = 2`, which is enough to reach each
counterexample. Raising the proof bound to 3 is a longer optional run;
the state space grows sharply (a 3-attempt run passed depth 33 / 7M
distinct states without completing inside the pilot session).

## Invariants checked

- `AtMostOneOwner` — at most one live integration claim per task.
- `NoStaleApprovalStart` — a started/completed/unknown effect was started
  under an approval bound to exactly the started head.
- `NoStartWithoutCurrentEvidence` — the evidence used at start binds the
  started head.
- `NoCompletedReplay` — a completed head is never started again.
- `NoStartFromUnknown` — no start bypasses reconciliation of an unknown
  effect (history variable `startedFromUnknown`).
- `UnknownOnlyFromStarted` — `unknown` is reachable only from `started`.
- `CompletedRecorded` — a completed effect's head is recorded as completed.

## Run

Requires Java and `tla2tools.jar` (TLA+ tools). From this directory:

```bash
java -jar /path/to/tla2tools.jar -config AgentDockApproval.cfg AgentDockApproval.tla
java -jar /path/to/tla2tools.jar -config AgentDockApprovalWitness.cfg AgentDockApproval.tla
TLA2TOOLS=/path/to/tla2tools.jar ./run_mutations.sh
```

Expected results:

- Proof config: no invariant violation.
- Witness config: violations for `WitnessNoUnknown`,
  `WitnessNoCompletion`, and `WitnessNoHeadChangeAfterApproval` (TLC stops
  at the first; run with one invariant at a time to see each trace).
- Mutations: every mutation killed (counterexample found).

## Run results (2026-12-06, local)

Toolchain: Temurin JRE 17.0.21.1+2, TLC 2026.12.03.193208, `-workers 4`.

- Proof (`MaxAttempts = 2`): **passed**. 68,001,709 states generated,
  4,904,540 distinct states, depth 39, 9m34s. No invariant violation.
- Witnesses (`MaxAttempts = 3`, one invariant per run): all three
  violated as expected — head change after approval (27 distinct states),
  unknown effect reached (622), completion reached (557).
- Mutations (`MaxAttempts = 2`, proof config copied by
  `run_mutations.sh`): all four killed —
  `MutStaleApproval` → `NoStaleApprovalStart`,
  `MutTwoOwners` → `AtMostOneOwner`,
  `MutReplay` → `NoCompletedReplay`,
  `MutUnknownStart` → `NoStartFromUnknown`.

## Avoiding vacuous truth

A green proof run is evidence only if the dangerous states were reached:

- Witness traces must show: head change after approval, crash during a
  started effect (`unknown`), completion, and owner contention.
- Mutation checks remove one guard at a time (stale approval, two owners,
  replay, start-from-unknown). A surviving mutation means the model or an
  invariant is too weak.
- Record TLC coverage from each run: states generated, distinct states,
  depth. If `ChangeHead`, `Crash`, or `Reconcile` never fires, the run is
  vacuous.
- No fairness is assumed for approval/evidence/head-change actions; forcing
  the environment to refresh approval after every head change would hide
  the stale-approval race.

## Model-to-runtime mapping

| Model element | AgentDock runtime counterpart | Mapping risk |
| --- | --- | --- |
| `head[t]` | Host-observed task/worktree/integration-tree head | UI may show a stale head; host observation is authoritative |
| `GrantApproval` | Host/user approval decision with fingerprint | An agent message must never create approval *Note 2026-12-18: also covers the mode-driven policy approval of P4-8 (ADR-0007); the model does not separate actor, class or mode and does not cover mode switching.* |
| `RecordEvidence` | Runner-observed check/review/CI evidence | Agent self-report is not evidence |
| `Claim` | Durable integration-owner claim | Claim expiry/restart recovery must be explicit |
| `Start` | Guarded execution start after policy approval | Must consume approval atomically with start intent |
| `Complete` | Integration finished, evidence persisted | Completion must bind the started head |
| `Crash`/`Restart` | Host crash and recovery | Unknown effects need reconciliation, not replay |
| `Reconcile` | Recovery decision for an unknown effect | Must be durable before any new start |
| `ExpireApproval` | Timeout, duplicate delivery, stale UI | Expired/consumed approvals must be unusable |

Mapping rule: every model action that changes authority must correspond to
a durable runtime transition or an explicit external observation. If the
runtime cannot observe a precondition atomically, the runtime needs a
guardrail: compare-and-swap on head/owner, approval-nonce consumption, or
evidence binding at start time.

## What this does not prove

- That a patch is semantically correct.
- That GitHub branch protection is configured correctly.
- That the runtime implements these transitions faithfully — that needs
  runtime conformance tests (stale approval rejected, stale evidence
  rejected, second owner rejected, completed effect not replayed).
- Liveness. Safety invariants are the merge gate; progress properties need
  fairness assumptions and are out of scope for v0.

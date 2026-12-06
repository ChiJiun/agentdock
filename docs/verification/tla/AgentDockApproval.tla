------------------------- MODULE AgentDockApproval -------------------------
(*
  AgentDock TLA+ pilot v0: stale approval after head change, at-most-one
  integration owner, and no-replay of completed side effects.

  Scope: one bounded model of the approval -> guarded-start -> completion
  path. It does not model patch correctness, Git internals, provider
  behavior, UI rendering, or full liveness.

  Runtime mapping (see README.md for the full table):
    head[t]           host-observed task/worktree/integration-tree head
    GrantApproval     host/user approval decision bound to (task, head)
    RecordEvidence    runner-observed check/review evidence bound to head
    Claim             durable integration-owner claim
    Start             guarded execution start; consumes the approval
    Complete          integration finished; evidence persisted
    Crash / Restart   host crash and recovery; no automatic replay
    Reconcile         unknown effect resolved before any new start
*)
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS Tasks, Heads, Integrators, MaxAttempts

None == "none"

VARIABLES
  head,              \* [Tasks -> Heads]
  approvedHead,      \* [Tasks -> Heads \cup {None}]  granted, unconsumed
  evidenceHead,      \* [Tasks -> Heads \cup {None}]  latest valid evidence
  claims,            \* [Tasks -> SUBSET Integrators] live owner claims
  effect,            \* [Tasks -> {"none","started","completed","unknown"}]
  startedHead,       \* [Tasks -> Heads \cup {None}]
  approvalHeadUsed,  \* [Tasks -> Heads \cup {None}]
  evidenceHeadUsed,  \* [Tasks -> Heads \cup {None}]
  completedHeads,    \* [Tasks -> SUBSET Heads]
  attempts,          \* [Tasks -> 0..MaxAttempts]
  crashed,           \* SUBSET Integrators
  startedFromUnknown \* [Tasks -> BOOLEAN] history: a Start bypassed reconcile

vars == <<head, approvedHead, evidenceHead, claims, effect, startedHead,
          approvalHeadUsed, evidenceHeadUsed, completedHeads, attempts,
          crashed, startedFromUnknown>>

TypeOK ==
  /\ head \in [Tasks -> Heads]
  /\ approvedHead \in [Tasks -> Heads \cup {None}]
  /\ evidenceHead \in [Tasks -> Heads \cup {None}]
  /\ claims \in [Tasks -> SUBSET Integrators]
  /\ effect \in [Tasks -> {"none", "started", "completed", "unknown"}]
  /\ startedHead \in [Tasks -> Heads \cup {None}]
  /\ approvalHeadUsed \in [Tasks -> Heads \cup {None}]
  /\ evidenceHeadUsed \in [Tasks -> Heads \cup {None}]
  /\ completedHeads \in [Tasks -> SUBSET Heads]
  /\ attempts \in [Tasks -> 0..MaxAttempts]
  /\ crashed \subseteq Integrators
  /\ startedFromUnknown \in [Tasks -> BOOLEAN]

Init ==
  /\ head \in [Tasks -> Heads]
  /\ approvedHead = [t \in Tasks |-> None]
  /\ evidenceHead = [t \in Tasks |-> None]
  /\ claims = [t \in Tasks |-> {}]
  /\ effect = [t \in Tasks |-> "none"]
  /\ startedHead = [t \in Tasks |-> None]
  /\ approvalHeadUsed = [t \in Tasks |-> None]
  /\ evidenceHeadUsed = [t \in Tasks |-> None]
  /\ completedHeads = [t \in Tasks |-> {}]
  /\ attempts = [t \in Tasks |-> 0]
  /\ crashed = {}
  /\ startedFromUnknown = [t \in Tasks |-> FALSE]

\* Head moves (new commit, rebase, branch update). Approvals/evidence for the
\* old head stay recorded but become stale: Start requires equality with the
\* current head. A completed cycle resets so a new head can start a new cycle;
\* completedHeads still forbids replaying the old head.
ChangeHead(t, h) ==
  /\ h /= head[t]
  /\ head' = [head EXCEPT ![t] = h]
  /\ IF effect[t] = "completed"
       THEN /\ effect' = [effect EXCEPT ![t] = "none"]
            /\ startedHead' = [startedHead EXCEPT ![t] = None]
       ELSE UNCHANGED <<effect, startedHead, startedFromUnknown>>
  /\ UNCHANGED <<approvedHead, evidenceHead, claims, approvalHeadUsed,
                 evidenceHeadUsed, completedHeads, attempts, crashed, startedFromUnknown>>

GrantApproval(t) ==
  /\ approvedHead' = [approvedHead EXCEPT ![t] = head[t]]
  /\ UNCHANGED <<head, evidenceHead, claims, effect, startedHead,
                 approvalHeadUsed, evidenceHeadUsed, completedHeads,
                 attempts, crashed, startedFromUnknown>>

RecordEvidence(t) ==
  /\ evidenceHead' = [evidenceHead EXCEPT ![t] = head[t]]
  /\ UNCHANGED <<head, approvedHead, claims, effect, startedHead,
                 approvalHeadUsed, evidenceHeadUsed, completedHeads,
                 attempts, crashed, startedFromUnknown>>

ExpireApproval(t) ==
  /\ approvedHead[t] /= None
  /\ approvedHead' = [approvedHead EXCEPT ![t] = None]
  /\ UNCHANGED <<head, evidenceHead, claims, effect, startedHead,
                 approvalHeadUsed, evidenceHeadUsed, completedHeads,
                 attempts, crashed, startedFromUnknown>>

Claim(t, i) ==
  /\ i \notin crashed
  /\ claims[t] = {}
  /\ claims' = [claims EXCEPT ![t] = {i}]
  /\ UNCHANGED <<head, approvedHead, evidenceHead, effect, startedHead,
                 approvalHeadUsed, evidenceHeadUsed, completedHeads,
                 attempts, crashed, startedFromUnknown>>

ReleaseClaim(t, i) ==
  /\ i \in claims[t]
  /\ effect[t] \notin {"started", "unknown"}
  /\ claims' = [claims EXCEPT ![t] = claims[t] \ {i}]
  /\ UNCHANGED <<head, approvedHead, evidenceHead, effect, startedHead,
                 approvalHeadUsed, evidenceHeadUsed, completedHeads,
                 attempts, crashed, startedFromUnknown>>

\* Guarded start: approval and evidence must bind the *current* head, the
\* head must not already be completed, and an unknown effect must be
\* reconciled first (effect must be "none"). Consumes the approval.
Start(t, i) ==
  /\ i \in claims[t]
  /\ i \notin crashed
  /\ approvedHead[t] = head[t]
  /\ evidenceHead[t] = head[t]
  /\ effect[t] = "none"
  /\ head[t] \notin completedHeads[t]
  /\ attempts[t] < MaxAttempts
  /\ effect' = [effect EXCEPT ![t] = "started"]
  /\ startedHead' = [startedHead EXCEPT ![t] = head[t]]
  /\ approvalHeadUsed' = [approvalHeadUsed EXCEPT ![t] = approvedHead[t]]
  /\ evidenceHeadUsed' = [evidenceHeadUsed EXCEPT ![t] = evidenceHead[t]]
  /\ approvedHead' = [approvedHead EXCEPT ![t] = None]
  /\ attempts' = [attempts EXCEPT ![t] = attempts[t] + 1]
  /\ startedFromUnknown' = [startedFromUnknown EXCEPT
                               ![t] = (effect[t] = "unknown")]
  /\ UNCHANGED <<head, evidenceHead, claims, completedHeads, crashed>>

Complete(t, i) ==
  /\ i \in claims[t]
  /\ i \notin crashed
  /\ effect[t] = "started"
  /\ effect' = [effect EXCEPT ![t] = "completed"]
  /\ completedHeads' = [completedHeads EXCEPT ![t] =
                          completedHeads[t] \cup {startedHead[t]}]
  /\ claims' = [claims EXCEPT ![t] = {}]
  /\ UNCHANGED <<head, approvedHead, evidenceHead, startedHead,
                 approvalHeadUsed, evidenceHeadUsed, attempts, crashed, startedFromUnknown>>

Crash(i) ==
  /\ i \notin crashed
  /\ crashed' = crashed \cup {i}
  /\ effect' = [t \in Tasks |->
                  IF i \in claims[t] /\ effect[t] = "started"
                    THEN "unknown" ELSE effect[t]]
  /\ UNCHANGED <<head, approvedHead, evidenceHead, claims, startedHead,
                 approvalHeadUsed, evidenceHeadUsed, completedHeads,
                 attempts, startedFromUnknown>>

Restart(i) ==
  /\ i \in crashed
  /\ crashed' = crashed \ {i}
  /\ UNCHANGED <<head, approvedHead, evidenceHead, claims, effect,
                 startedHead, approvalHeadUsed, evidenceHeadUsed,
                 completedHeads, attempts, startedFromUnknown>>

\* An unknown effect is resolved explicitly: either it did complete (record
\* the head as completed) or it did not (clear the attempt). Either way the
\* claim is released and no start may bypass this step.
Reconcile(t, i) ==
  /\ effect[t] = "unknown"
  /\ i \notin crashed
  /\ \/ /\ effect' = [effect EXCEPT ![t] = "completed"]
        /\ completedHeads' = [completedHeads EXCEPT ![t] =
                                completedHeads[t] \cup {startedHead[t]}]
        /\ startedHead' = startedHead
     \/ /\ effect' = [effect EXCEPT ![t] = "none"]
        /\ completedHeads' = completedHeads
        /\ startedHead' = [startedHead EXCEPT ![t] = None]
  /\ claims' = [claims EXCEPT ![t] = {}]
  /\ UNCHANGED <<head, approvedHead, evidenceHead, approvalHeadUsed,
                 evidenceHeadUsed, attempts, crashed, startedFromUnknown>>

Next ==
  \/ \E t \in Tasks, h \in Heads: ChangeHead(t, h)
  \/ \E t \in Tasks: GrantApproval(t)
  \/ \E t \in Tasks: RecordEvidence(t)
  \/ \E t \in Tasks: ExpireApproval(t)
  \/ \E t \in Tasks, i \in Integrators: Claim(t, i)
  \/ \E t \in Tasks, i \in Integrators: ReleaseClaim(t, i)
  \/ \E t \in Tasks, i \in Integrators: Start(t, i)
  \/ \E t \in Tasks, i \in Integrators: Complete(t, i)
  \/ \E i \in Integrators: Crash(i)
  \/ \E i \in Integrators: Restart(i)
  \/ \E t \in Tasks, i \in Integrators: Reconcile(t, i)

Spec == Init /\ [][Next]_vars

\* Tasks, heads, and integrators are symmetric (only equality is used).
Symmetry == Permutations(Tasks) \cup Permutations(Heads)
              \cup Permutations(Integrators)

\* ---------------- Invariants ----------------

AtMostOneOwner ==
  \A t \in Tasks: Cardinality(claims[t]) <= 1

\* A started/completed/unknown effect was started under an approval bound to
\* exactly the head that started.
NoStaleApprovalStart ==
  \A t \in Tasks:
    effect[t] \in {"started", "completed", "unknown"} =>
      /\ startedHead[t] /= None
      /\ startedHead[t] = approvalHeadUsed[t]

NoStartWithoutCurrentEvidence ==
  \A t \in Tasks:
    effect[t] \in {"started", "completed", "unknown"} =>
      evidenceHeadUsed[t] = startedHead[t]

\* A head that already completed must never be started again.
NoCompletedReplay ==
  \A t \in Tasks:
    effect[t] = "started" => startedHead[t] \notin completedHeads[t]

\* Unknown is reachable only from a started effect.
\* No start may bypass reconciliation of an unknown effect.
NoStartFromUnknown ==
  \A t \in Tasks: ~startedFromUnknown[t]

UnknownOnlyFromStarted ==
  \A t \in Tasks:
    effect[t] = "unknown" => startedHead[t] /= None

\* Completed heads are exactly heads whose effect completed at some point;
\* a completed effect's started head is recorded.
CompletedRecorded ==
  \A t \in Tasks:
    effect[t] = "completed" => startedHead[t] \in completedHeads[t]

\* ---------------- Witnesses (expected to FAIL) ----------------
\* Used only by AgentDockApprovalWitness.cfg. Each counterexample trace
\* proves the scenario is reachable, guarding against vacuous truth.

WitnessNoUnknown ==
  \A t \in Tasks: effect[t] /= "unknown"

WitnessNoCompletion ==
  \A t \in Tasks: completedHeads[t] = {}

WitnessNoHeadChangeAfterApproval ==
  \A t \in Tasks: approvedHead[t] = None \/ approvedHead[t] = head[t]

=============================================================================

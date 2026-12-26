# Dogfood log

> **繁中摘要**：說明 #51 試用期怎麼進行、什麼算「真實開發任務」、「人工介入」如何計算，以及 gate 8 清單。數字由 app 從事件紀錄算出（設定 → 試用紀錄），不另外儲存，也沒有任何額度或成本估算。事件紀錄看不出來的事（是不是真實任務、有沒有遺失資料或意外覆寫）由你手動記在 `log-template.md` 的副本。開始試用前，先照 [real-agent-walkthrough.md](real-agent-walkthrough.md) 走一遍。

Issue: [#51](https://github.com/ChiJiun/agentdock/issues/51) (release gate 8 and the self-hosting gate). Packet: [P9-2](../tasks/P9-2-alpha-dogfood-log.md). Definitions in code: `crates/agentdock-core/src/metrics.rs`.

## Before the dogfood period

Walk through [real-agent-walkthrough.md](real-agent-walkthrough.md) (P9-2b) with Claude Code and with Codex. Its test tasks are not real tasks. Only the owner fills in its results.

## How to run the dogfood period

1. Use AgentDock for real work, one task per objective. Keep your previous tools installed as a fallback.
2. Copy [log-template.md](log-template.md) to a folder outside every repository and add one line per task while you still remember it.
3. Settings → Dogfood shows the current numbers. **Export** writes one row per task as Markdown or CSV. The proposed file is in your Documents folder; a path inside a Git repository or a project folder asks once more, because the file holds task objectives. An existing file is never overwritten.
4. Read the exported file before you share it. Known secret formats are masked, but an objective can hold private text that no rule knows. Where a line break or an invisible character may split or hide a secret, the objective ends with `[REDACTED]`. In a CSV, a `'` in front of a formula character (also after `;` or a comma) keeps a spreadsheet from running it.
5. Gate 8 needs 10 tasks with the mix below. The self-hosting gate needs 20 to 30 tasks with completion time, human intervention, failure rate and recovery success rate.

## What counts as a real development task

A change you wanted anyway, in a repository you use, with a result you accepted or rejected on its merits. A task made up to try a button, a throw-away "say hello" prompt and a repeated copy of an earlier task do not count. The event log cannot tell the difference, so the app counts every task of the data folder. Mark the ones that are not real in your log and subtract them.

## Human intervention

Each of these counts as 1:

- a prompt you sent after the first prompt AgentDock sent for the task (a hand-over summary for a new session is such a prompt too);
- an approval or question of the agent you answered (approved, denied, answered or withdrawn);
- a state change you caused: pause, resume, retry, cancel, "Done — run checks".

Special cases:

- An approval you answer also moves the task on (T17, T18 or T19). It was one click, so it counts once.
- Sending the work back from review (T27) or CI (T38) counts as 1 when you ask for it. The log records the move and the prompt as AgentDock's in both cases; the app recognizes yours by the note you wrote, which is stored right before the move. When a blocking review or a failed CI sends the work back by itself, nothing is counted.
- Cancelling a task while an approval is waiting is recorded as two actions, the withdrawn approval and the cancel, and counts as 2.
- Creating the task (T1) does not count. The expected acceptance clicks (T28, T29, T39) are counted separately as acceptances.
- A pause while the task is still preparing is recorded by the orchestrator, not by you, so it is not counted.
- Decisions made by the policy and repair prompts written by AgentDock never count.

## The other numbers

| Number | Meaning |
|---|---|
| Wall clock | From creation to the final state. Median and 90th percentile (nearest rank) are over completed tasks. |
| Active | Time in preparing, running, verifying, review, PR and CI. Waiting for an approval, queued and interrupted time is left out. After an app crash or exit, the active time ends at the last event before it, not at the next start of the app, so the time AgentDock was closed does not count. Work after that last event is missing. |
| Failure rate | Failed ÷ (completed + failed + cancelled). |
| Recovery success rate | Tasks that completed after AgentDock itself was interrupted ÷ tasks that had such an interruption. |
| Checks failed, then passed | A local check failed, and a later round of checks passed. Running the same check again inside one round is not a repair. |
| Reported cost | Only amounts the agent's provider reported, added per unit. A running total counts once per session, at its last value. Nothing is estimated and no quota is shown. If an agent restarts its running total when a session is resumed, the part before the restart is missing. |

Durations use the time an event happened, not the time it was stored. An agent's text saying that tests passed is never counted.

## Gate 8

| Item | From the log | You check |
|---|---|---|
| At least 10 completed tasks | yes | that they are real tasks |
| At least 2 tasks active at the same time | yes | – |
| At least 2 tasks whose checks failed and later passed | yes | that the repair was real |
| At least 1 task completed after an app interruption | yes | – |
| No integrity error in the event log | yes: every stored event can be read and every state change follows the one before it | – |
| No data loss and no unexpected overwrite | no | the last column of your log |

The app ticks the boxes; the owner confirms the gate.

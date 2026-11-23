# Schedule proposals (DEV-ESC-114)

## Decision and execution

Use the existing scheduler's fresh-session model. Each occurrence gets a
deterministic task ID and a new session with its own journal and budget.
This avoids injecting instructions into a live conversation or carrying a
previous run's permissions into the next one. A run and its workers can
share that run's budget. After downtime, the scheduler considers only the
latest eligible occurrence, without a burst of catch-up sessions. A still
active run, including one waiting for the human, blocks overlap.

A coordinator proposes a schedule for its current project through
`propose_schedule(rule, instruction, mode)`. The host validates the rule
and caps the effective mode at the narrowest of the coordinator's current
mode, its system ceiling and Auto. The card shows the project, recurrence,
machine time zone, next execution, instruction and effective mode. A
package's `schedules.json` supplies drafts to that same approval path. It
uses `{"schedules":{"draft-id":{"rule":{"times":["09:00"]},"instruction":"Inspect the project","mode":"ask"}}}`.
The coordinator sees the draft IDs after project trust and proposes one
with `propose_schedule({draft: "draft-id"})`.

```
propose_schedule --> Validate --> Human decision --> Persist schedule
                        |                |
                        +--> Refuse      +--> Deny / expire --> Stop
```

## Durability and failure paths

`schedule.proposed` holds the request ID and exact settings shown in the
card. `schedule.proposal_decided` holds the human decision. The request ID
is the persistent schedule's idempotency key. Approval is journaled
before publication. Recovery reconciles an approved request against
that ID without replacing an existing edited entry or recreating a
schedule deleted by the human after publication.

The approved schedule retains the exact project identity and any system
digest. Each occurrence revalidates both and checks the corresponding
project trust before starting. Loss of trust, a revoked digest, a missing
or replaced project, or a disabled feature suspends the schedule and
exposes the reason. Resuming a suspended schedule requires an explicit
human decision. Scheduled launches use the regular session startup and
permission gates. Bound configuration reads before parsing so malformed
or oversized input has the same whole-file refusal behavior.

The schedule view retains an unresolved occurrence even if its entry was
edited and the scheduler has not yet read the new digest. It exposes the
pending task and uncertainty reason without carrying old failure counters or
the old disabled status into the edited entry.
Deleting a schedule does not discard an unresolved occurrence: its retained
state blocks a newly created schedule with the same identifier until the
original outcome is reconciled. Once settled, a deleted entry's state is
removed without recreating the schedule.

Enable both `schedules` and `orchestration.schedule-proposals` on the host
and start a coordinator with workers enabled. The Planifications screen
opens the latest occurrence and can suspend or delete a saved schedule.

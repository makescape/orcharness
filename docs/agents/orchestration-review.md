# Two-voice worker review (DEV-ESC-111)

The `review.loop` machine flag defaults to off and requires
`orchestration.mail`. A human submits a note with
`harness_review_remark { taskId, anchor, text }`. An anchor identifies a
worker journal message or a checkpoint-relative file and line. The host
validates the task, the anchor and the input bounds.
`review.remark { id, by: "human", anchor, text }` belongs to the worker.

The coordinator reads unaddressed remarks through `result`, together with
the report and diff, covered by the worker's existing masking and taint.
It can send its synthesis using `send_task(task, message, remarks)`.
The IDs must all belong to that worker and remain unaddressed. The mailbox
recipient record includes the round and remark IDs, with the coordinator as
the author of its synthesis. That record is the authoritative admission
and cannot be counted twice on retry. The resulting `review.sent` trace
is rebuilt from admitted messages whenever needed.

The default ceiling is three rounds. A system can set a lower limit.
At the limit, a further revision request records `review.blocked` and
queues no turn. The human can review, apply or abandon the existing result.
Ordinary messages cannot bypass a required review or a blocked revision.

// Append this export-only test to revision.rs in the historical checkout.
#[test]
fn export_durable_revision_receipt_fixture() {
    use crate::{harness::NullSink, permissions::StaticApprover, HarnessConfig};
    use std::sync::Arc;
    let dir = tempfile::tempdir().unwrap();
    let mut config = HarnessConfig::new(dir.path());
    config.flags = crate::flags::Flags::load(
        &config.data_dir,
        Some("plan.auto-advance,plan.revision"),
        &[],
    )
    .unwrap();
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap();
    let task = "co";
    let first: PlanNode =
        serde_json::from_value(json!({"id":"a","title":"A","prompt":"First"})).unwrap();
    let a = harness.record(task, Some(1), "plan.declared", json!({
        "plan":"p1","nodes":[first],"automatic":{"base":"b0","mode":"auto","authority":"x","routes":{"a":"codex"}}
    })).unwrap();
    let intent = harness
        .record(
            task,
            Some(1),
            "plan.attempt_intent",
            json!({"plan":"p1","node":"a","attempt":1}),
        )
        .unwrap();
    harness
        .record(
            task,
            Some(1),
            "worker.spawned",
            json!({
                "plan":"p1","node":"a","task":"w-a","attempt":1,"intentSeq":intent.seq
            }),
        )
        .unwrap();
    harness
        .record(
            task,
            Some(1),
            "plan.node",
            json!({
                "plan":"p1","node":"a","task":"w-a","state":"done",
                "accepted":{"attempt":1,"intentSeq":intent.seq,"turn":1,"base":"b0","commit":"c1"}
            }),
        )
        .unwrap();
    let proposal: Proposal = serde_json::from_value(json!({
        "declarationSeq":a.seq,"project":"/r","route":"codex",
        "revision":{"plan":"p1","evidence":{"node":"a","checkpoint":"c1","intentSeq":intent.seq},
        "task":{"id":"fix","title":"Fix","prompt":"Fix the missed case","after":["a"]},
        "reason":"a missed a case","scope":"fix it","expectedEvidence":"tests pass"}
    }))
    .unwrap();
    let id = proposal.id();
    let card = revision_card(task, 2, &proposal, &id);
    let mut payload = proposal.card_input(&id);
    payload["card"] = json!(card);
    harness
        .record(task, Some(2), "plan.revision_proposed", payload)
        .unwrap();
    harness
        .answer_plan_revision_card(&card.id, &Decision::Allow.into())
        .unwrap();
    harness
        .record(
            task,
            Some(2),
            "plan.revised",
            json!({"plan":"p1","proposalId":id,"cardId":card.id}),
        )
        .unwrap();
    let events = harness.journal().task_events(task).unwrap();
    let old_replay = replay_with_evidence(&events);
    assert!(old_replay[0]
        .view
        .nodes
        .iter()
        .any(|entry| entry.node.id == "fix"));
    let intent = harness
        .record(
            task,
            Some(2),
            "plan.attempt_intent",
            json!({"plan":"p1","node":"fix","attempt":1}),
        )
        .unwrap();
    harness
        .record(
            task,
            Some(2),
            "worker.spawned",
            json!({
                "plan":"p1","node":"fix","task":"w-fix","attempt":1,"intentSeq":intent.seq
            }),
        )
        .unwrap();
    let events = harness.journal().task_events(task).unwrap();
    std::fs::write(
        std::env::var("ORCHARNESS_REVISION_FIXTURE_OUTPUT").unwrap(),
        serde_json::to_string_pretty(&events).unwrap() + "\n",
    )
    .unwrap();
}

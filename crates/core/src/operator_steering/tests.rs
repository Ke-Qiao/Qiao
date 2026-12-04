use super::*;
use crate::{
    retry::{NativeLineage, ProcessCheck, ProcessInstance},
    state_machine::GuidanceEffectMode::*,
};
use std::path::Path;

fn target() -> TakeoverTarget<'static> {
    TakeoverTarget {
        agent: "claude",
        model: None,
        effort: None,
        reason: Some("operator handoff"),
    }
}
fn quiet(_: &NativeLineage) -> Result<ProcessCheck> {
    Ok(ProcessCheck {
        observed: vec![],
        refusal: None,
    })
}

#[test]
fn intervention_cas_and_process_checks_precede_capture() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut db = Inbox::open(&temp.path().join("db"))?;
    let id = db.enqueue("codex", "implement")?.id;
    db.select_model(id, 1, Some("old-model"))?;
    let claim = db.claim("codex")?.unwrap();
    let token = claim.token.unwrap();
    let missing = db.operator_attempt(id, 1)?;
    assert!(
        db.operator_human_patch(&missing, quiet, || panic!("unverified capture"))
            .is_err()
    );
    assert!(
        db.operator_takeover(&missing, &target(), quiet, || panic!("unverified handoff"))
            .is_err()
    );
    let root = ProcessInstance {
        pid: 41,
        generation: 17,
    };
    let child = ProcessInstance {
        pid: 77,
        generation: 18,
    };
    let lineage = NativeLineage {
        root,
        host: "test".into(),
        boot: "boot".into(),
        observer: "observer".into(),
        descendants: vec![],
    };
    db.record_tracked_launch(id, &token, Path::new("/tmp/work"), lineage)?;
    let current = db.operator_attempt(id, 1)?;
    let busy = |_: &NativeLineage| {
        Ok(ProcessCheck {
            observed: vec![root, child],
            refusal: Some("group is live".into()),
        })
    };
    assert!(
        db.operator_takeover(&current, &target(), busy, || panic!("live group"))
            .is_err()
    );
    assert_eq!(db.native_lineage(id, 1)?.unwrap().descendants, vec![child]);
    let state = db.operator_attempt(id, 1)?;
    assert!(
        db.operator_human_patch(&state, busy, || panic!("live group"))
            .is_err()
    );
    db.request_takeover_stop(&state, &target(), busy)?;
    assert!(db.claim_should_stop(id, &token)?);
    assert!(db.finish(id, &token, "stale result").is_err());
    assert!(
        db.operator_takeover(&state, &target(), quiet, || panic!("stale task revision"))
            .is_err()
    );
    let state = db.operator_attempt(id, 1)?;
    let dst = TakeoverTarget {
        model: Some("new-model"),
        effort: Some("high"),
        ..target()
    };
    db.operator_takeover(&state, &dst, quiet, || Ok(None))?;
    assert_eq!(db.attempt_number(id)?, 2);
    assert_eq!(db.get(id)?.agent, "claude");
    let history = db.attempts(id)?;
    assert_eq!(history[0].status, "abandoned");
    assert_eq!(history[0].requested_model.as_deref(), Some("old-model"));
    assert_eq!(history[1].requested_model.as_deref(), Some("new-model"));
    assert_eq!(
        history[1].requested_reasoning_effort.as_deref(),
        Some("high")
    );
    assert!(db.operator_attempt(id, 1).is_err());
    assert!(db.fail(id, &token, "late failure").is_err());
    assert!(
        db.claim("claude")?
            .unwrap()
            .instruction
            .contains("operator handoff")
    );
    Ok(())
}

#[test]
fn reads_are_additive_and_cancelled_attempts_reject_steering() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("db");
    let mut db = Inbox::open(&path)?;
    let id = db.enqueue("codex", "do work")?.id;
    let ro = Inbox::open_read_only(&path)?;
    assert!(ro.list_guidance(id)?.is_empty());
    assert!(ro.list_guidance(9999).is_err());
    assert!(ro.radar_inputs()?.tasks.is_empty());
    assert!(!has_table(&ro.conn, "qiao_operator_takeovers")?);
    assert!(
        db.operator_inject_guidance(id, Some(4), "late", NextAttempt, false)
            .is_err()
    );
    assert!(
        db.operator_inject_guidance(9999, None, "missing", NextAttempt, false)
            .is_err()
    );
    assert!(
        db.operator_inject_guidance(id, None, " ", NextAttempt, false)
            .is_err()
    );
    db.claim("codex")?.unwrap();
    db.request_task_cancellation(id, 1)?;
    assert!(
        db.operator_inject_guidance(id, None, "cancelled", SupplementInFlight, false)
            .is_err()
    );
    db.complete_task_cancellation(id, 1)?;
    db.cancel_run()?;
    assert!(db.operator_attempt(id, 1).is_err());
    assert!(
        db.operator_inject_guidance(id, None, "cancelled", NextAttempt, false)
            .is_err()
    );
    assert!(db.list_guidance(id)?.is_empty());
    assert!(!has_table(&ro.conn, "qiao_operator_takeovers")?);
    assert_eq!(
        ro.conn
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
        5
    );
    Ok(())
}

#[test]
fn an_inflight_message_racing_prompt_setup_is_delivered_once_in_that_prompt() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut db = Inbox::open(&temp.path().join("db"))?;
    let id = db.enqueue("codex", "edit")?.id;
    db.operator_inject_guidance(id, None, "in the snapshot", NextAttempt, false)?;
    let claim = db.claim("codex")?.unwrap();
    let token = claim.token.unwrap();
    let receipt =
        db.operator_inject_guidance(id, Some(1), "after the claim", SupplementInFlight, false)?;
    assert_eq!(receipt.outcome, GuidanceDeliveryOutcome::DeliveredInFlight);
    let events = db.events(0, 100)?;
    let states: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "guidance_injected" && event.task_id == Some(id))
        .map(|event| event.status.as_str())
        .collect();
    assert_eq!(states, ["queued", "claimed"]);
    let mut prompt = claim.instruction;
    let ids = db.operator_prompt(id, &token, &mut prompt)?;
    assert_eq!(ids.len(), 2);
    assert_eq!(prompt.matches("in the snapshot").count(), 1);
    assert_eq!(prompt.matches("after the claim").count(), 1);
    assert!(
        db.record_operator_delivery(id, "wrong", &ids, true)
            .is_err()
    );
    db.record_operator_delivery(id, &token, &ids, true)?;
    let rows = db.list_guidance(id)?;
    assert!(
        rows.iter()
            .all(|r| r.status == "acked" && r.delivery_attempt == Some(1))
    );
    db.operator_inject_guidance(id, Some(1), "next only", NextAttempt, false)?;
    assert!(db.poll_operator_guidance(id, &token, &[])?.is_empty());
    db.fail(id, &token, "stopped")?;
    db.retry(id, false)?;
    let next = db.claim("codex")?.unwrap();
    assert!(next.instruction.contains("next only"));
    assert!(!next.instruction.contains("after the claim"));
    Ok(())
}

#[test]
fn invalidation_at_native_completion_releases_the_attempt_for_retry() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut db = Inbox::open(&temp.path().join("db"))?;
    let id = db.enqueue("codex", "edit")?.id;
    let token = db.claim("codex")?.unwrap().token.unwrap();
    db.operator_inject_guidance(id, Some(1), "use the corrected input", NextAttempt, true)?;
    let task = db.finish_local_worker(id, &token, "stale candidate")?;
    assert_eq!(task.status, "failed");
    assert!(!task.result.unwrap().contains("stale candidate"));
    db.retry(id, false)?;
    let next = db.claim("codex")?.unwrap();
    assert!(next.instruction.contains("use the corrected input"));
    assert!(db.finish_local_worker(id, &token, "late result").is_err());
    assert_eq!(db.get(id)?.status, "claimed");
    Ok(())
}

#[test]
fn a_concurrent_operator_update_fences_git_capture_without_blocking_other_writers() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("db");
    let mut db = Inbox::open(&path)?;
    let mut other = Inbox::open_existing(&path)?;
    let id = db.enqueue("codex", "edit")?.id;
    let state = db.operator_attempt(id, 1)?;
    let result = db.operator_takeover(&state, &target(), quiet, || {
        other.operator_inject_guidance(
            id,
            Some(1),
            "new input during capture",
            NextAttempt,
            false,
        )?;
        Ok(None)
    });
    assert!(result.err().unwrap().to_string().contains("cas_conflict"));
    assert_eq!(db.attempt_number(id)?, 1);
    assert_eq!(db.get(id)?.agent, "codex");
    assert_eq!(db.list_guidance(id)?.len(), 1);
    assert!(!has_table(&db.conn, "qiao_operator_takeovers")?);
    Ok(())
}

#[test]
fn changing_an_executor_alone_does_not_grant_a_managed_worktree() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut db = Inbox::open(&temp.path().join("db"))?;
    let project = crate::pipeline::Project {
        workspace_kind: Default::default(),
        shadow_repo: None,
        root: temp.path().to_owned(),
        base: "0".repeat(40),
        branch: None,
    };
    let flow = serde_json::from_value(serde_json::json!({"nodes":[
        {"id":"first","agent":"codex","instruction":"edit"},
        {"id":"second","agent":"peer","role":"code","instruction":"edit"},
        {"id":"third","agent":"codex","instruction":"edit"}
    ]}))?;
    let ids = db.submit_pipeline(&flow, "request", Some(&project))?;
    let id = ids["first"];
    db.conn
        .execute("UPDATE inbox_tasks SET agent='peer' WHERE id=?1", [id])?;
    assert!(db.ready_external_code_attempt_for("peer", id)?.is_none());
    let state = db.operator_attempt(ids["third"], 1)?;
    let peer = TakeoverTarget {
        agent: "peer",
        ..target()
    };
    db.operator_takeover(&state, &peer, quiet, || Ok(None))?;
    assert!(db.ready_external_code_attempt_for("peer", id)?.is_none());
    assert_eq!(
        db.ready_external_code_attempt_for("peer", ids["third"])?,
        Some(2)
    );
    Ok(())
}

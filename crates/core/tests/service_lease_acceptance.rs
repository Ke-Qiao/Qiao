//! Service protocol acceptance against a real run database. Only the observer uses raw SQL.
use anyhow::{Context, Result};
use qiao_core::Inbox;
use qiao_core::contracts::{ModelSelectionStatus, OutputFormat};
use qiao_core::pipeline::Pipeline;
use qiao_core::state_machine::{
    ClaimedLeaseView, GuidanceDeliveryOutcome, GuidanceEffectMode, GuidanceScope, HeartbeatReply,
    MaterializedCandidate, SubmissionResult, TakeoverBaseMode,
};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::thread;
use tempfile::TempDir;

const START: i64 = 1_000_000;
const TTL: i64 = 2_000;
const WALL: i64 = 5_000;

fn web_node(id: &str) -> Value {
    json!({"id":id, "agent":"chatgpt-web", "instruction":"review the change", "allow_takeover":true})
}

struct Run {
    db: Inbox,
    observer: Connection,
    ids: BTreeMap<String, i64>,
    web_id: i64,
    web: String,
    dot: String,
    path: PathBuf,
    _dir: TempDir,
}

impl Run {
    fn new(nodes: Vec<Value>) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("run.sqlite");
        let mut db = Inbox::open(&path)?;
        let flow: Pipeline = serde_json::from_value(json!({
            "services": {
                "chatgpt-web": {"lease_ttl_secs":TTL/1000, "max_wall_time_secs":WALL/1000},
                "dot": {"heartbeat_owner":"session_supervisor", "lease_ttl_secs":TTL/1000,
                        "max_wall_time_secs":WALL/1000}
            },
            "attachments": [{"service":"dot", "modes":["takeover","inject_context"],
                "takeover_targets":{"scope":"all_allowing"},
                "intervention_budget":{"max_takeovers":1,"cooldown_secs":15}}],
            "nodes": nodes
        }))?;
        let ids = db.submit_pipeline(&flow, "audit request", None)?;
        let (web_id, web) = db.issue_service_credential("chatgpt-web", START)?;
        let (_, dot) = db.issue_service_credential("dot", START)?;
        let observer = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(Self {
            db,
            observer,
            ids,
            web_id,
            web,
            dot,
            path,
            _dir: dir,
        })
    }

    fn count(&self, table: &str) -> Result<i64> {
        Ok(self
            .observer
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?)
    }

    fn lease_times(&self, seq: i64) -> Result<(bool, i64, Option<i64>, Option<i64>)> {
        Ok(self.observer.query_row(
            "SELECT active, heartbeat_at_ms, expires_at_ms, deadline_at_ms
             FROM qiao_claim_leases WHERE claim_seq=?1",
            [seq],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?)
    }
}

fn claim(db: &mut Inbox, actor: &str, request: &str, now: i64) -> Result<ClaimedLeaseView> {
    db.claim_service_task_at(actor, request, None, || now, || Ok(()))?
        .context("no claim returned")
}

fn takeover(
    db: &mut Inbox,
    actor: &str,
    request: &str,
    task: i64,
    attempt: u32,
    rev: i64,
    now: i64,
) -> Result<ClaimedLeaseView> {
    db.takeover_task_at(
        actor,
        request,
        task,
        attempt,
        rev,
        TakeoverBaseMode::CleanBaseline,
        "restore service",
        || now,
        |_| panic!("not a native worker"),
    )
}

fn heartbeat(
    db: &mut Inbox,
    actor: &str,
    l: &ClaimedLeaseView,
    now: i64,
) -> Result<HeartbeatReply> {
    db.heartbeat_claim_at(actor, l.task_id, l.claim_seq, &l.token, None, None, || now)
}

type Materialization = Result<std::result::Result<MaterializedCandidate, String>>;

fn accept(bytes: &[u8]) -> Materialization {
    Ok(Ok(MaterializedCandidate {
        result_text: std::str::from_utf8(bytes)?.to_owned(),
        candidate_commit_oid: None,
    }))
}

fn must_not_materialize(_: &[u8]) -> Materialization {
    panic!("request should have stopped before materialization")
}

#[allow(clippy::too_many_arguments)]
fn submit(
    db: &mut Inbox,
    path: &Path,
    actor: &str,
    l: &ClaimedLeaseView,
    id: &str,
    bytes: &[u8],
    now: i64,
    materialize: impl FnOnce(&[u8]) -> Materialization,
) -> Result<SubmissionResult> {
    db.submit_with_recovery(
        path,
        actor,
        l.task_id,
        l.claim_seq,
        &l.token,
        id,
        OutputFormat::Text,
        bytes,
        || now,
        |_, _, bytes| materialize(bytes),
    )
}

fn assert_denied<T>(result: Result<T>, reason: &str) {
    let err = result.err().expect("request unexpectedly succeeded");
    assert!(
        format!("{err:#}").contains(reason),
        "expected {reason:?}, got {err:#}"
    );
}

fn assert_replay(
    original: &ClaimedLeaseView,
    replay: ClaimedLeaseView,
    active: bool,
) -> Result<()> {
    let mut expected = serde_json::to_value(original)?;
    expected["lease_active"] = json!(active);
    assert_eq!(serde_json::to_value(replay)?, expected);
    Ok(())
}

#[test]
fn f1_claim_and_takeover_replay_original_receipts_but_check_liveness_now() -> Result<()> {
    let mut r = Run::new(vec![web_node("first"), web_node("spare")])?;
    let task = r.ids["first"];
    let rev = r.db.task_contract(task)?.task_rev;
    let lease = claim(&mut r.db, &r.web, "claim", START)?;
    assert_eq!(lease.task_id, task);
    assert!(lease.lease_active);
    let original_end = START + TTL;
    assert_eq!(lease.expires_at_ms, Some(original_end));
    let renewed = heartbeat(&mut r.db, &r.web, &lease, START + TTL / 2)?;
    let end = original_end + TTL / 2;
    assert_eq!(renewed.expires_at_ms, Some(end));
    // The cached expiry is historical; after a heartbeat it cannot determine lease_active.
    let mut retry = Inbox::open(&r.path)?;
    for (t, active) in [
        (original_end, true),
        (end - 1, true),
        (end, false),
        (end + 1, false),
    ] {
        assert_replay(&lease, claim(&mut retry, &r.web, "claim", t)?, active)?;
    }
    assert_denied(
        retry.claim_service_task_at(&r.web, "claim", Some("new-session"), || end + 1, || Ok(())),
        "idempotency_conflict",
    );
    assert!(
        r.lease_times(lease.claim_seq)?.0,
        "there was no expiry sweep"
    );

    let at = end + 2;
    let (first, duplicate) = concurrent(
        || takeover(&mut r.db, &r.dot, "take", task, 1, rev, at),
        || takeover(&mut retry, &r.dot, "take", task, 1, rev, at),
    );
    let next = first?;
    assert_replay(&next, duplicate?, true)?;
    assert!(next.claim_seq > lease.claim_seq && next.snapshot_id != lease.snapshot_id);
    assert_ne!(next.token, lease.token);
    assert_eq!(next.attempt, 2);
    assert!(next.lease_active);
    for (t, active) in [
        (at + TTL - 1, true),
        (at + TTL, false),
        (at + TTL + 1, false),
    ] {
        assert_replay(
            &next,
            takeover(&mut retry, &r.dot, "take", task, 1, rev, t)?,
            active,
        )?;
    }
    assert_denied(
        takeover(&mut retry, &r.dot, "take", task, 1, rev + 1, at + TTL + 1),
        "idempotency_conflict",
    );
    assert!(!r.lease_times(lease.claim_seq)?.0);
    assert!(r.lease_times(next.claim_seq)?.0);
    assert_eq!(r.db.attempts(task)?[0].status, "lease_expired");
    assert_eq!(r.db.task_contract(task)?.task_rev, rev + 1);
    assert_eq!(r.db.get(r.ids["spare"])?.status, "queued");
    assert_eq!(r.count("qiao_claim_leases")?, 2);
    assert_eq!(r.count("qiao_input_snapshots")?, 2);
    assert_eq!(r.count("qiao_idempotency_keys")?, 2);
    assert_eq!(r.count("qiao_interventions")?, 1);
    Ok(())
}

#[test]
fn f1_duplicate_claim_during_snapshot_build_returns_the_winning_receipt() -> Result<()> {
    let mut r = Run::new(vec![web_node("first"), web_node("spare")])?;
    let mut other = Inbox::open(&r.path)?;
    let mut winner = None;
    let time = std::cell::Cell::new(START);
    let retry =
        r.db.claim_service_task_at(
            &r.web,
            "same-id",
            None,
            || time.get(),
            || {
                assert!(
                    winner.is_none(),
                    "duplicate request started building another snapshot"
                );
                winner = Some(claim(&mut other, &r.web, "same-id", START)?);
                time.set(START + TTL); // The winning lease expired before this binder obtained the writer.
                Ok(())
            },
        )?
        .context("winning receipt was lost")?;
    assert_replay(&winner.unwrap(), retry, false)?;
    assert_eq!(r.db.get(r.ids["spare"])?.status, "queued");
    assert_eq!(r.count("qiao_claim_leases")?, 1);
    assert_eq!(r.count("qiao_input_snapshots")?, 1);
    assert_eq!(r.count("qiao_idempotency_keys")?, 1);
    Ok(())
}

#[test]
fn f2_expiry_and_claim_identity_reject_heartbeat_and_new_submissions_without_a_sweep() -> Result<()>
{
    let mut r = Run::new(vec![web_node("a"), web_node("b")])?;
    assert_denied(r.db.claim("chatgpt-web"), "authenticated service claim");
    assert_eq!(r.count("qiao_claim_leases")?, 0);
    let a = claim(&mut r.db, &r.web, "a", START)?;
    let b = claim(&mut r.db, &r.web, "b", START)?;
    assert_ne!(a.task_id, b.task_id);
    let cursor = r.db.latest_event_seq()?;
    // Two real claims for the same service: changing only the task or token must fail.
    let wrong_task = ClaimedLeaseView {
        task_id: b.task_id,
        ..a.clone()
    };
    let wrong_token = ClaimedLeaseView {
        token: b.token.clone(),
        ..a.clone()
    };
    for (id, actor, presented, at, why) in [
        (
            "wrong-task",
            &r.web,
            &wrong_task,
            START + 1,
            "mismatched claim lease",
        ),
        (
            "wrong-token",
            &r.web,
            &wrong_token,
            START + 1,
            "token does not match",
        ),
        (
            "wrong-service",
            &r.dot,
            &a,
            START + 1,
            "not currently claimed by",
        ),
        ("at-expiry", &r.web, &a, START + TTL, "expired"),
        ("after-expiry", &r.web, &a, START + TTL + 1, "expired"),
    ] {
        assert_denied(heartbeat(&mut r.db, actor, presented, at), why);
        assert_denied(
            submit(
                &mut r.db,
                &r.path,
                actor,
                presented,
                id,
                b"late",
                at,
                must_not_materialize,
            ),
            why,
        );
    }
    // A service receipt alone cannot sidestep those checks using the legacy direct-worker API.
    assert_denied(
        r.db.finish(a.task_id, &a.token, "late result"),
        "authenticated submission",
    );
    assert_denied(
        r.db.fail(b.task_id, &b.token, "late failure"),
        "authenticated submission",
    );
    for l in [&a, &b] {
        assert_eq!(
            r.lease_times(l.claim_seq)?,
            (true, START, Some(START + TTL), Some(START + WALL))
        );
        let task = r.db.get(l.task_id)?;
        assert_eq!(task.status, "claimed");
        assert!(task.result.is_none());
    }
    assert_eq!(r.db.latest_event_seq()?, cursor);
    assert_eq!(r.count("qiao_submissions")?, 0);
    assert_eq!(r.count("qiao_attempts")?, 0);
    assert_eq!(r.count("qiao_interventions")?, 0);
    Ok(())
}

#[test]
fn f2_heartbeats_extend_the_ttl_but_never_the_original_deadline() -> Result<()> {
    let mut r = Run::new(vec![
        web_node("a"),
        json!({"id":"wall-only", "agent":"grok-bot",
        "instruction":"report without a renewable TTL"}),
    ])?;
    let l = claim(&mut r.db, &r.web, "a", START)?;
    let (_, grok) = r.db.issue_service_credential("grok-bot", START)?;
    let untimed = claim(&mut r.db, &grok, "wall-only", START)?;
    let deadline = START + WALL;
    for (offset, expiry) in [
        (1_500, START + 3_500),
        (3_100, deadline),
        (WALL - 1, deadline),
    ] {
        let beat = heartbeat(&mut r.db, &r.web, &l, START + offset)?;
        assert_eq!(
            (beat.expires_at_ms, beat.deadline_at_ms),
            (Some(expiry), Some(deadline))
        );
        assert_eq!(
            r.lease_times(l.claim_seq)?,
            (true, START + offset, Some(expiry), Some(deadline))
        );
    }
    assert_denied(heartbeat(&mut r.db, &r.web, &l, deadline), "expired");
    assert_denied(
        submit(
            &mut r.db,
            &r.path,
            &r.web,
            &l,
            "too-late",
            b"late",
            deadline,
            must_not_materialize,
        ),
        "expired",
    );

    // A wall limit is independently binding even if there is no TTL to expire.
    let wall = untimed
        .deadline_at_ms
        .context("test service must have a wall limit")?;
    let last = heartbeat(&mut r.db, &grok, &untimed, wall - 1)?;
    assert_eq!(
        (last.expires_at_ms, last.deadline_at_ms),
        (None, Some(wall))
    );
    assert_denied(heartbeat(&mut r.db, &grok, &untimed, wall), "deadline");
    assert_denied(
        submit(
            &mut r.db,
            &r.path,
            &grok,
            &untimed,
            "at-wall",
            b"late",
            wall,
            must_not_materialize,
        ),
        "deadline",
    );
    assert_eq!(
        r.lease_times(untimed.claim_seq)?,
        (true, wall - 1, None, Some(wall))
    );
    assert_eq!(r.count("qiao_submissions")?, 0);
    Ok(())
}

// Both connections are opened before the rendezvous; no sleeps or synthetic lock errors.
fn concurrent<T: Send>(
    left: impl FnOnce() -> Result<T> + Send,
    right: impl FnOnce() -> Result<T>,
) -> (Result<T>, Result<T>) {
    let gate = Barrier::new(2);
    thread::scope(|s| {
        let a = s.spawn(|| {
            gate.wait();
            left()
        });
        gate.wait();
        let b = right();
        (a.join().unwrap(), b)
    })
}

fn race<T: Send>(
    left: impl FnOnce() -> Result<T> + Send,
    right: impl FnOnce() -> Result<T>,
    losing_reason: &str,
) -> T {
    match concurrent(left, right) {
        (Ok(winner), Err(err)) | (Err(err), Ok(winner)) => {
            assert!(
                err.to_string().contains(losing_reason),
                "expected {losing_reason:?}, got {err:#}"
            );
            winner
        }
        (Err(a), Err(b)) => panic!("neither writer won: {a:#}; {b:#}"),
        (Ok(_), Ok(_)) => panic!("both writers won"),
    }
}

#[test]
fn f3_concurrent_model_choices_on_the_same_attempt_require_the_observed_task_rev() -> Result<()> {
    let r = Run::new(vec![web_node("a")])?;
    let (mut a, mut b) = (Inbox::open(&r.path)?, Inbox::open(&r.path)?);
    let task = r.ids["a"];
    let rev = a.task_contract(task)?.task_rev;
    assert_eq!(b.task_contract(task)?.task_rev, rev);
    let cursor = r.db.latest_event_seq()?;
    let winner = race(
        || {
            a.select_model_cas(task, 1, Some(rev), Some("thinking"))
                .map(|_| "thinking")
        },
        || {
            b.select_model_cas(task, 1, Some(rev), Some("standard"))
                .map(|_| "standard")
        },
        "cas_conflict",
    );
    let attempts = r.db.attempts(task)?;
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].requested_model.as_deref(), Some(winner));
    assert_eq!(r.db.task_contract(task)?.task_rev, rev + 1);
    let events = r.db.events(cursor, 100)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "model_selected");
    Ok(())
}

#[test]
fn f3_model_change_racing_takeover_charges_only_a_winning_takeover() -> Result<()> {
    let r = Run::new(vec![web_node("a")])?;
    let (mut a, mut b) = (Inbox::open(&r.path)?, Inbox::open(&r.path)?);
    let task = r.ids["a"];
    let rev = a.task_contract(task)?.task_rev;
    let taken = race(
        || {
            a.select_model_cas(task, 1, Some(rev), Some("thinking"))
                .map(|_| false)
        },
        || takeover(&mut b, &r.dot, "take", task, 1, rev, START).map(|_| true),
        "cas_conflict",
    );
    assert_eq!(r.db.task_contract(task)?.task_rev, rev + 1);
    assert_eq!(r.count("qiao_interventions")?, i64::from(taken));
    assert_eq!(r.count("qiao_claim_leases")?, i64::from(taken));
    assert_eq!(
        r.db.get(task)?.status,
        if taken { "claimed" } else { "queued" }
    );
    Ok(())
}

#[test]
fn f3_concurrent_takeovers_on_different_tasks_cannot_spend_the_last_unit_twice() -> Result<()> {
    let r = Run::new(vec![web_node("a"), web_node("b")])?;
    let (mut a, mut b) = (Inbox::open(&r.path)?, Inbox::open(&r.path)?);
    let (ta, tb) = (r.ids["a"], r.ids["b"]);
    let (ra, rb) = (a.task_contract(ta)?.task_rev, b.task_contract(tb)?.task_rev);
    let winner = race(
        || takeover(&mut a, &r.dot, "take-a", ta, 1, ra, START),
        || takeover(&mut b, &r.dot, "take-b", tb, 1, rb, START),
        "intervention_budget exhausted",
    );
    let (loser, orig_win_rev, orig_lose_rev) = if winner.task_id == ta {
        (tb, ra, rb)
    } else {
        (ta, rb, ra)
    };
    assert_eq!(
        r.db.task_contract(winner.task_id)?.task_rev,
        orig_win_rev + 1
    );
    assert_eq!(r.db.task_contract(loser)?.task_rev, orig_lose_rev);
    assert_eq!(r.db.get(loser)?.status, "queued");
    assert_eq!(r.db.get(loser)?.agent, "chatgpt-web");
    assert_eq!(r.db.get(winner.task_id)?.status, "claimed");
    assert_eq!(r.count("qiao_interventions")?, 1);
    assert_eq!(r.count("qiao_claim_leases")?, 1);
    assert_eq!(r.count("qiao_input_snapshots")?, 1);
    assert_eq!(r.count("qiao_idempotency_keys")?, 1);
    let charged: i64 = r.observer.query_row(
        "SELECT claim_seq_issued FROM qiao_interventions WHERE kind='takeover' AND actor_service='dot'
         AND task_id=?1 AND task_rev_after=?2", params![winner.task_id, orig_win_rev + 1], |row| row.get(0))?;
    assert_eq!(charged, winner.claim_seq);
    Ok(())
}

#[test]
fn f4_completed_task_replays_its_terminal_receipts_only_with_an_active_owner_credential()
-> Result<()> {
    let mut r = Run::new(vec![web_node("a")])?;
    let l = claim(&mut r.db, &r.web, "a", START)?;
    let first = submit(
        &mut r.db,
        &r.path,
        &r.web,
        &l,
        "bad",
        b"draft",
        START + 1,
        |_| Ok(Err("incomplete".into())),
    )?;
    assert!(matches!(&first, SubmissionResult::Rejected { reason, .. } if reason == "incomplete"));
    let done = submit(
        &mut r.db,
        &r.path,
        &r.web,
        &l,
        "good",
        b"accepted",
        START + 2,
        accept,
    )?;
    assert!(
        matches!(&done, SubmissionResult::Committed { task_id, attempt: 1, result, .. }
        if *task_id == l.task_id && result == "accepted")
    );
    assert_eq!(r.db.get(l.task_id)?.status, "completed");
    assert!(!r.lease_times(l.claim_seq)?.0);
    let read_receipts =
        || -> rusqlite::Result<Vec<(String, String, i64, i64)>> {
            r.observer.prepare(
            "SELECT state, outcome_json, active_exec_gen, updated_at_ms FROM qiao_submissions
             ORDER BY submission_seq",
        )?.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?.collect()
        };
    let before = read_receipts()?;
    assert_eq!(before.len(), 2);
    let cursor = r.db.latest_event_seq()?;
    let mut retry = Inbox::open(&r.path)?;
    let now = START + WALL + 1; // both completed and past the deadline
    for (id, bytes, receipt) in [
        ("bad", b"draft".as_slice(), first),
        ("good", b"accepted".as_slice(), done),
    ] {
        assert_eq!(
            submit(
                &mut retry,
                &r.path,
                &r.web,
                &l,
                id,
                bytes,
                now,
                must_not_materialize
            )?,
            receipt
        );
    }
    assert_denied(
        submit(
            &mut retry,
            &r.path,
            &r.web,
            &l,
            "good",
            b"changed",
            now,
            must_not_materialize,
        ),
        "idempotency_conflict",
    );
    assert_denied(
        submit(
            &mut retry,
            &r.path,
            &r.dot,
            &l,
            "good",
            b"accepted",
            now,
            must_not_materialize,
        ),
        "different claim or service",
    );
    let wrong = ClaimedLeaseView {
        token: qiao_core::crypto::new_v5_claim_token()?,
        ..l.clone()
    };
    assert_denied(
        submit(
            &mut retry,
            &r.path,
            &r.web,
            &wrong,
            "good",
            b"accepted",
            now,
            must_not_materialize,
        ),
        "different claim or service",
    );
    assert_denied(
        submit(
            &mut retry,
            &r.path,
            &r.web,
            &l,
            "new",
            b"accepted",
            now,
            must_not_materialize,
        ),
        "not currently claimed",
    );
    assert!(r.db.revoke_service_credential(r.web_id, now)?);
    for (id, bytes) in [
        ("good", b"accepted".as_slice()),
        ("bad", b"draft".as_slice()),
    ] {
        assert_denied(
            submit(
                &mut retry,
                &r.path,
                &r.web,
                &l,
                id,
                bytes,
                now + 1,
                must_not_materialize,
            ),
            "revoked",
        );
    }
    assert_eq!(r.db.latest_event_seq()?, cursor);
    assert_eq!(r.db.get(l.task_id)?.result.as_deref(), Some("accepted"));
    assert_eq!(read_receipts()?, before);
    Ok(())
}

#[test]
fn f7_downstream_cannot_be_dispatched_until_the_taken_over_parent_commits() -> Result<()> {
    let mut r = Run::new(vec![
        web_node("parent"),
        json!({"id":"child", "agent":"agy",
        "instruction":"summarize", "needs":["parent"], "allow_takeover":true}),
    ])?;
    let (_, child_service) = r.db.issue_service_credential("agy", START)?;
    let child = r.ids["child"];
    let original = claim(&mut r.db, &r.web, "parent", START)?;
    let child_rev = r.db.task_contract(child)?.task_rev;
    assert_denied(
        takeover(&mut r.db, &r.dot, "early-child", child, 1, child_rev, START),
        "dependencies are incomplete",
    );
    assert_eq!(
        r.count("qiao_interventions")?,
        0,
        "refused action spent the takeover budget"
    );
    assert_denied(
        r.db.heartbeat_claim_at(
            &r.web,
            original.task_id,
            original.claim_seq,
            &original.token,
            None,
            Some(ModelSelectionStatus::Unavailable),
            || START + 1,
        ),
        "unavailable",
    );
    assert_eq!(r.db.get(child)?.status, "blocked");
    let rev = r.db.task_contract(original.task_id)?.task_rev;
    let next = takeover(
        &mut r.db,
        &r.dot,
        "rescue",
        original.task_id,
        1,
        rev,
        START + 2,
    )?;
    assert_eq!(next.attempt, 2);
    let mut scheduler = Inbox::open(&r.path)?;
    assert_eq!(scheduler.get(next.task_id)?.status, "claimed");
    assert!(!scheduler.has_ready_task("agy")?);
    assert!(scheduler.ready_attempt("agy")?.is_none());
    assert!(scheduler.claim_attempt("agy", child, 1)?.is_none());
    assert!(
        scheduler
            .claim_service_task_at(&child_service, "early", None, || START + 3, || Ok(()))?
            .is_none()
    );
    let child_leases: i64 = r.observer.query_row(
        "SELECT COUNT(*) FROM qiao_claim_leases WHERE task_id=?1",
        [child],
        |row| row.get(0),
    )?;
    assert_eq!(child_leases, 0);

    submit(
        &mut r.db,
        &r.path,
        &r.dot,
        &next,
        "finish",
        b"replacement result",
        START + 4,
        accept,
    )?;
    assert_eq!(scheduler.ready_attempt("agy")?, Some((child, 1)));
    let released = claim(&mut scheduler, &child_service, "after", START + 5)?;
    assert_eq!(released.task_id, child);
    let upstream: String = r.observer.query_row(
        "SELECT upstream_json FROM qiao_input_snapshots WHERE snapshot_id=?1",
        [released.snapshot_id],
        |row| row.get(0),
    )?;
    assert_eq!(
        serde_json::from_str::<Value>(&upstream)?,
        json!([{
            "task_id":next.task_id, "attempt":2, "agent":"dot", "result":"replacement result"
        }])
    );
    Ok(())
}

#[test]
fn f1_revoking_stage_permission_during_snapshot_build_prevents_a_fresh_claim() -> Result<()> {
    let mut r = Run::new(vec![web_node("a")])?;
    let mut other = Inbox::open(&r.path)?;
    let mut svc = qiao_core::contracts::builtin_services()
        .remove("chatgpt-web")
        .unwrap();
    svc.adapter.lease_ttl_secs = Some((TTL / 1000) as u32);
    svc.adapter.max_wall_time_secs = Some((WALL / 1000) as u32);
    let mut narrowed = svc.default_grant.clone();
    narrowed.allowed_stage_roles.clear();
    let result = r.db.claim_service_task_at(
        &r.web,
        "bind",
        None,
        || START,
        || {
            other.register_run_service(&svc, &narrowed)?;
            Ok(())
        },
    );
    assert_denied(result, "lacks stage permission");
    assert_eq!(r.db.get(r.ids["a"])?.status, "queued");
    for table in [
        "qiao_claim_leases",
        "qiao_input_snapshots",
        "qiao_idempotency_keys",
    ] {
        assert_eq!(r.count(table)?, 0);
    }
    Ok(())
}

#[test]
fn f2_publication_rechecks_time_after_materialization_both_on_submit_and_recovery() -> Result<()> {
    for recover in [false, true] {
        let mut r = Run::new(vec![web_node("a")])?;
        let lease = claim(&mut r.db, &r.web, "claim", START)?;
        let end = lease.expires_at_ms.unwrap();
        let time = std::cell::Cell::new(end - 1);
        let clock = || time.get();
        let work = |_: i64, _: i64, bytes: &[u8]| {
            time.set(end); // Grant was live at A (or recovery CAS), not at C.
            accept(bytes)
        };
        let result = if recover {
            assert_denied(
                submit(
                    &mut r.db,
                    &r.path,
                    &r.web,
                    &lease,
                    "result",
                    b"ok",
                    end - 1,
                    |_| anyhow::bail!("interrupted Phase B"),
                ),
                "interrupted Phase B",
            );
            r.db.recover_submission(
                &r.path,
                &r.web,
                "result",
                &lease.token,
                clock,
                |_| panic!("no marker"),
                work,
            )
        } else {
            r.db.submit_with_recovery(
                &r.path,
                &r.web,
                lease.task_id,
                lease.claim_seq,
                &lease.token,
                "result",
                OutputFormat::Text,
                b"ok",
                clock,
                work,
            )
        };
        assert_denied(result, "expired");
        let state: String =
            r.observer
                .query_row("SELECT state FROM qiao_submissions", [], |row| row.get(0))?;
        assert_eq!(state, "orphaned_stale");
        let task = r.db.get(lease.task_id)?;
        assert_eq!(task.status, "claimed");
        assert!(task.result.is_none());
    }
    Ok(())
}

#[test]
fn f2_heartbeat_samples_expiry_under_the_writer_not_before_waiting_for_it() -> Result<()> {
    let mut r = Run::new(vec![web_node("a")])?;
    let lease = claim(&mut r.db, &r.web, "claim", START)?;
    let probe = Connection::open(&r.path)?;
    probe.busy_timeout(std::time::Duration::ZERO)?;
    let baseline = r.lease_times(lease.claim_seq)?;
    let result = r.db.heartbeat_claim_at(
        &r.web,
        lease.task_id,
        lease.claim_seq,
        &lease.token,
        None,
        None,
        || {
            let err = probe
                .execute_batch("BEGIN IMMEDIATE")
                .expect_err("time was sampled outside the write transaction");
            assert_eq!(
                err.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy)
            );
            lease.expires_at_ms.unwrap()
        },
    );
    assert_denied(result, "expired");
    assert_eq!(r.lease_times(lease.claim_seq)?, baseline);
    Ok(())
}

fn delivery(
    conn: &Connection,
    guidance: i64,
    claim: i64,
) -> Result<(String, Option<i64>, Option<i64>)> {
    Ok(conn.query_row(
        "SELECT status, delivered_at_ms, acked_at_ms FROM qiao_guidance_deliveries
                       WHERE guidance_id=?1 AND claim_seq=?2",
        params![guidance, claim],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?)
}

#[test]
fn f8_delivery_and_ack_are_recorded_for_the_receiving_claim_not_just_the_guidance() -> Result<()> {
    let mut r = Run::new(vec![web_node("a"), web_node("b")])?;
    let a = claim(&mut r.db, &r.web, "a", START)?;
    let b = claim(&mut r.db, &r.web, "b", START)?;
    let g = r.db.inject_guidance_at(
        &r.dot,
        "guide",
        a.task_id,
        GuidanceScope::Persistent,
        GuidanceEffectMode::SupplementInFlight,
        None,
        None,
        false,
        "include the caveat",
        || START + 1,
    )?;
    assert_eq!(
        g.input_version, a.input_version,
        "a supplement must not stale the claim"
    );
    let id = g.guidance_id;
    let other = r.db.inject_guidance_at(
        &r.dot,
        "other",
        a.task_id,
        GuidanceScope::SingleAttempt,
        GuidanceEffectMode::SupplementInFlight,
        Some(a.attempt),
        None,
        false,
        "first attempt only",
        || START + 1,
    )?;
    let other_id = other.guidance_id;
    assert_ne!(id, other_id);
    assert_eq!(
        delivery(&r.observer, id, a.claim_seq)?,
        ("pending".into(), None, None)
    );
    assert!(!r.db.ack_guidance_delivery_at(
        &r.web,
        a.task_id,
        a.claim_seq,
        &a.token,
        id,
        || START + 2
    )?);
    assert_denied(
        r.db.inject_guidance_at(
            &r.dot,
            "foreign",
            b.task_id,
            GuidanceScope::Persistent,
            GuidanceEffectMode::SupplementInFlight,
            None,
            Some(id),
            false,
            "other task",
            || START + 2,
        ),
        "same task",
    );
    assert_eq!(r.count("qiao_guidance")?, 2);
    assert!(
        heartbeat(&mut r.db, &r.web, &b, START + 2)?
            .pending_guidance
            .is_empty()
    );
    assert!(!r.db.ack_guidance_delivery_at(
        &r.web,
        b.task_id,
        b.claim_seq,
        &b.token,
        id,
        || START + 2
    )?);
    assert!(r.db.guidance_delivery_status(id, b.claim_seq)?.is_none());
    for at in [START + 3, START + 4] {
        // unacked items are offered again after a lost response
        let beat = heartbeat(&mut r.db, &r.web, &a, at)?;
        let items: Vec<_> = beat
            .pending_guidance
            .iter()
            .map(|g| (g.guidance_id, g.content.as_str()))
            .collect();
        assert_eq!(
            items,
            [(id, "include the caveat"), (other_id, "first attempt only")]
        );
        assert_eq!(
            delivery(&r.observer, id, a.claim_seq)?,
            ("delivered".into(), Some(START + 3), None)
        );
    }
    assert!(r.db.ack_guidance_delivery_at(
        &r.web,
        a.task_id,
        a.claim_seq,
        &a.token,
        id,
        || START + 5
    )?);
    r.db.ack_guidance_delivery_at(&r.web, a.task_id, a.claim_seq, &a.token, id, || START + 6)?;
    let remaining = heartbeat(&mut r.db, &r.web, &a, START + 7)?.pending_guidance;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].guidance_id, other_id);
    let acked = ("acked".into(), Some(START + 3), Some(START + 5));
    assert_eq!(delivery(&r.observer, id, a.claim_seq)?, acked);

    // Future-attempt or post-expiry guidance goes into the replacement snapshot, not the old outbox.
    let now = START + TTL + 8;
    for (key, scope, target, at) in [
        (
            "future guidance",
            GuidanceScope::SingleAttempt,
            Some(2),
            START + 8,
        ),
        ("late guidance", GuidanceScope::Persistent, None, now),
    ] {
        let queued = r.db.inject_guidance_at(
            &r.dot,
            key,
            a.task_id,
            scope,
            GuidanceEffectMode::SupplementInFlight,
            target,
            None,
            false,
            key,
            || at,
        )?;
        assert_eq!(
            queued.outcome,
            GuidanceDeliveryOutcome::QueuedForNextAttempt
        );
        assert!(
            r.db.guidance_delivery_status(queued.guidance_id, a.claim_seq)?
                .is_none()
        );
    }
    let rev = r.db.task_contract(a.task_id)?.task_rev;
    let next = takeover(
        &mut r.db,
        &r.dot,
        "take",
        a.task_id,
        a.attempt,
        rev,
        now + 1,
    )?;
    for item in ["include the caveat", "future guidance", "late guidance"] {
        assert!(next.instruction.contains(item));
    }
    assert!(!next.instruction.contains("first attempt only"));
    assert_eq!(
        delivery(&r.observer, id, next.claim_seq)?,
        ("delivered".into(), Some(now + 1), None)
    );
    assert!(r.db.ack_guidance_delivery_at(
        &r.dot,
        next.task_id,
        next.claim_seq,
        &next.token,
        id,
        || now + 2
    )?);
    assert_eq!(
        delivery(&r.observer, id, next.claim_seq)?,
        ("acked".into(), Some(now + 1), Some(now + 2))
    );
    assert_denied(
        r.db.ack_guidance_delivery_at(&r.web, a.task_id, a.claim_seq, &a.token, other_id, || {
            now + 2
        }),
        "not currently claimed",
    );
    assert!(!r.db.ack_guidance_delivery_at(
        &r.dot,
        next.task_id,
        next.claim_seq,
        &next.token,
        other_id,
        || now + 2
    )?);
    assert!(
        r.db.guidance_delivery_status(other_id, next.claim_seq)?
            .is_none()
    );
    assert_eq!(delivery(&r.observer, id, a.claim_seq)?, acked);
    assert_eq!(
        delivery(&r.observer, other_id, a.claim_seq)?,
        ("delivered".into(), Some(START + 3), None)
    );
    let key = r
        .observer
        .prepare(
            "SELECT name FROM pragma_table_info('qiao_guidance_deliveries')
                                  WHERE pk>0 ORDER BY pk",
        )?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(key, ["guidance_id", "claim_seq"]);
    Ok(())
}

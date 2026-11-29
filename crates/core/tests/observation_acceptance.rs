//! Service-facing event pagination and follow-up receipts against a real temporary run database.
use anyhow::{Context, Result};
use qiao_core::{
    Inbox,
    contracts::{AsyncMode, VisibleScope, builtin_services},
    observation::FollowUpRecord,
};
use rusqlite::{Connection, params};
use serde_json::json;
use std::{collections::BTreeSet, path::PathBuf, sync::Barrier, thread};

struct Run {
    _dir: tempfile::TempDir,
    path: PathBuf,
    db: Inbox,
    token: String,
    credential: i64,
    plan: i64,
    backend: i64,
    mine: i64,
}

impl Run {
    fn new(events: &[&str]) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("run.db");
        let mut db = Inbox::open(&path)?;
        let flow = serde_json::from_value(json!({
            "attachments":[{"service":"dot", "modes":["follow_up"], "events":events,
                          "visible_scope":{"scope":"node_slugs","targets":["plan"]}}],
            "nodes":[{"id":"plan","agent":"agy","instruction":"private plan"},
                     {"id":"backend","agent":"writer","instruction":"hidden work"},
                     {"id":"mine","agent":"dot","role":"report","instruction":"private report"}]
        }))?;
        let ids = db.submit_pipeline(&flow, "private request", None)?;
        let (credential, token) = db.issue_service_credential("dot", 100)?;
        Ok(Self {
            _dir: dir,
            path,
            db,
            token,
            credential,
            plan: ids["plan"],
            backend: ids["backend"],
            mine: ids["mine"],
        })
    }

    fn grant(&mut self, follow_up: bool, scope: VisibleScope) -> Result<()> {
        let svc = builtin_services().remove("dot").unwrap();
        let mut grant = svc.default_grant.clone();
        if follow_up {
            grant.allowed_async_modes.insert(AsyncMode::FollowUp);
        }
        grant.visible_scope = scope;
        self.db.register_run_service(&svc, &grant)?;
        Ok(())
    }
}

#[test]
fn f9_5_observer_filters_by_subscription_visibility_and_current_assignment() -> Result<()> {
    let mut r = Run::new(&["task_created", "model_policy_changed"])?;
    r.db.set_model_policy(true)?; // global, no task_id
    let direct = r.db.claim("agy")?.context("plan task not available")?;
    let ro = Inbox::open_read_only(&r.path)?;
    let page = ro.poll_service_events(&r.token, None, 100)?;
    assert_eq!(page.acked_seq, 0);
    assert_eq!(page.next_seq, r.db.latest_event_seq()?); // includes the final unsubscribed claim event
    assert_eq!(
        page.events
            .iter()
            .map(|e| (e.task_id, e.kind.as_str()))
            .collect::<Vec<_>>(),
        [
            (Some(r.plan), "task_created"),
            (Some(r.mine), "task_created"),
            (None, "model_policy_changed")
        ]
    );
    let json = serde_json::to_string(&page)?;
    for private in [
        &r.token[..],
        direct.token.as_deref().unwrap(),
        "private",
        "hidden work",
    ] {
        assert!(!json.contains(private));
    }
    assert_eq!(
        ro.poll_service_events(&r.token, None, 100)?,
        page,
        "poll is read-only"
    );
    r.grant(true, VisibleScope::AssignedOnly)?;
    let all = ro.poll_service_events(&r.token, Some(0), 100)?;
    assert!(
        all.events
            .iter()
            .all(|e| e.task_id.is_none_or(|id| id == r.mine))
    );
    assert!(all.events.iter().any(|e| e.task_id.is_none()));
    assert!(
        r.db.post_follow_up(&r.token, "denied", Some(r.backend), "info", "x", None)
            .is_err()
    );
    Ok(())
}

#[test]
fn observer_cursor_is_bounded_monotone_and_makes_progress_even_on_an_empty_page() -> Result<()> {
    let mut r = Run::new(&["review_ready"])?;
    let conn = Connection::open(&r.path)?;
    let initial = r.db.latest_event_seq()?;
    conn.execute("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<1010)
                  INSERT INTO qiao_events(task_id,kind,status) SELECT ?1,'review_ready','r1' FROM n",[r.backend])?;
    conn.execute(
        "INSERT INTO qiao_events(task_id,kind,status) VALUES (?1,'review_ready','r2')",
        [r.plan],
    )?;
    let hidden = r.db.poll_service_events(&r.token, Some(initial), 10)?;
    assert!(hidden.events.is_empty());
    assert_eq!(hidden.next_seq, initial + 1000);
    let end = r.db.latest_event_seq()?;
    assert_eq!(
        r.db.ack_service_events(&r.token, hidden.next_seq)?
            .acked_seq,
        hidden.next_seq
    );
    let next = r.db.poll_service_events(&r.token, None, 1)?;
    assert_eq!(next.acked_seq, hidden.next_seq);
    assert_eq!(next.next_seq, end);
    assert_eq!(next.events[0].status.as_deref(), Some("r2"));
    assert_eq!(r.db.ack_service_events(&r.token, i64::MAX)?.acked_seq, end);
    assert_eq!(r.db.ack_service_events(&r.token, 0)?.acked_seq, end);
    assert_eq!(r.db.ack_service_events(&r.token, end)?.acked_seq, end);
    assert!(
        r.db.poll_service_events(&r.token, None, 1)?
            .events
            .is_empty()
    );
    assert_eq!(
        r.db.poll_service_events(&r.token, Some(hidden.next_seq), 1)?
            .events,
        next.events
    );
    assert!(r.db.ack_service_events(&r.token, -1).is_err());
    assert!(r.db.poll_service_events(&r.token, Some(-1), 1).is_err());
    assert!(r.db.poll_service_events(&r.token, None, 0).is_err());
    assert!(r.db.poll_service_events(&r.token, None, 1001).is_err());
    Ok(())
}

#[test]
fn unknown_or_freeform_journal_fields_never_escape_on_the_service_channel() -> Result<()> {
    let r = Run::new(&[])?;
    let prev = r.db.latest_event_seq()?;
    let conn = Connection::open(&r.path)?;
    let claim = qiao_core::crypto::new_v5_claim_token()?;
    conn.execute("INSERT INTO qiao_events(task_id,kind,status,timestamp) VALUES (?1,'task_status',?2,?3),(?1,?3,?2,?2)",
                 params![r.plan,claim,r.token])?;
    let page = r.db.poll_service_events(&r.token, Some(prev), 2)?;
    assert_eq!(page.events.len(), 2);
    assert_eq!(page.events[0].status, None);
    assert_eq!(page.events[0].timestamp, None);
    assert_eq!(page.events[1].kind, "other");
    let json = serde_json::to_string(&page)?;
    assert!(!json.contains(&r.token) && !json.contains(&claim));
    Ok(())
}

#[test]
fn concurrent_follow_ups_share_one_scrubbed_card_event_and_receipt_across_reopens() -> Result<()> {
    let mut r = Run::new(&[])?;
    let prev = r.db.latest_event_seq()?;
    let mut a = Inbox::open(&r.path)?;
    let mut b = Inbox::open(&r.path)?;
    let gate = Barrier::new(2);
    let claim = qiao_core::crypto::new_v5_claim_token()?;
    let msg = format!(
        "Review the plan. Bearer secret_live_tok_999\nservice: {}",
        r.token
    );
    let reference = format!("ref/{claim}");
    let call = |db: &mut Inbox| -> Result<FollowUpRecord> {
        gate.wait();
        db.post_follow_up(
            &r.token,
            "same-event",
            Some(r.plan),
            "warning",
            &msg,
            Some(&reference),
        )
    };
    let (one, two) = thread::scope(|s| {
        let first = s.spawn(|| call(&mut a));
        let second = call(&mut b);
        (first.join().unwrap(), second)
    });
    let card = one?;
    assert_eq!(card, two?);
    assert_eq!(card.task_id, Some(r.plan));
    assert_eq!(card.service_id, "dot");
    assert_eq!(card.severity, "warning");
    assert!(card.summary.contains("Review the plan") && card.summary.contains("[REDACTED:"));
    let db = Connection::open(&r.path)?;
    let stored: (String,String,String) = db.query_row(
        "SELECT f.summary,f.external_ref,k.response_json FROM qiao_follow_ups f, qiao_idempotency_keys k
         WHERE f.service_id=k.actor_service AND k.request_id='same-event'",[],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
    for value in [&stored.0, &stored.1, &stored.2] {
        for private in [&r.token[..], &claim, "secret_live_tok_999"] {
            assert!(!value.contains(private));
        }
    }
    let replay = r.db.post_follow_up(
        &r.token,
        "same-event",
        Some(r.plan),
        "warning",
        &msg,
        Some(&reference),
    )?;
    assert_eq!(replay, card);
    let other_secret = msg.replace("secret_live_tok_999", "secret_live_tok_000");
    let conflict =
        r.db.post_follow_up(
            &r.token,
            "same-event",
            Some(r.plan),
            "warning",
            &other_secret,
            Some(&reference),
        )
        .unwrap_err();
    assert_eq!(conflict.to_string(), "idempotency_conflict");
    assert_eq!(r.db.latest_event_seq()?, prev + 1);
    let posted = r.db.poll_service_events(&r.token, Some(prev), 10)?;
    assert_eq!(posted.events.len(), 1);
    assert_eq!(posted.events[0].kind, "follow_up_posted");
    assert_eq!(posted.events[0].task_id, Some(r.plan));
    let global =
        r.db.post_follow_up(&r.token, "global", None, "action_needed", "run note", None)?;
    let ro = Inbox::open_read_only(&r.path)?;
    let first = ro.list_follow_ups(0, 1)?;
    assert_eq!(first.next_id, card.id);
    assert_eq!(first.follow_ups, [card]);
    let second = ro.list_follow_ups(first.next_id, 10)?;
    assert_eq!(second.next_id, global.id);
    assert_eq!(second.follow_ups, [global]);
    assert!(ro.list_follow_ups(second.next_id, 1)?.follow_ups.is_empty());
    Ok(())
}

#[test]
fn f9_5_follow_up_replay_requires_current_scope_grant_and_nonrevoked_credentials() -> Result<()> {
    let mut r = Run::new(&[])?;
    let card =
        r.db.post_follow_up(&r.token, "key", Some(r.plan), "info", "message", None)?;
    let before = r.db.latest_event_seq()?;
    r.grant(true, VisibleScope::AssignedOnly)?;
    let post =
        |db: &mut Inbox| db.post_follow_up(&r.token, "key", Some(r.plan), "info", "message", None);
    assert!(
        post(&mut r.db)
            .unwrap_err()
            .to_string()
            .contains("visible scope")
    );
    r.grant(false, VisibleScope::All)?;
    assert!(r.db.poll_service_events(&r.token, None, 5).is_err());
    assert!(r.db.ack_service_events(&r.token, 10).is_err());
    assert!(
        r.db.post_follow_up(&r.token, "key", Some(r.plan), "info", "message", None)
            .is_err()
    );
    r.grant(
        true,
        VisibleScope::NodeSlugs(BTreeSet::from(["plan".into()])),
    )?;
    assert_eq!(
        r.db.post_follow_up(&r.token, "key", Some(r.plan), "info", "message", None)?,
        card
    );
    assert!(r.db.revoke_service_credential(r.credential, 200)?);
    let mut other = Inbox::open(&r.path)?;
    for err in [
        other.poll_service_events(&r.token, None, 5).unwrap_err(),
        other.ack_service_events(&r.token, 0).unwrap_err(),
        other
            .post_follow_up(&r.token, "key", Some(r.plan), "info", "message", None)
            .unwrap_err(),
        other
            .post_follow_up(&r.token, "fresh", None, "info", "message", None)
            .unwrap_err(),
    ] {
        assert!(err.to_string().contains("revoked"));
    }
    assert_eq!(r.db.latest_event_seq()?, before);
    assert_eq!(r.db.list_follow_ups(0, 10)?.follow_ups, [card]);
    Ok(())
}

#[test]
fn service_cursors_and_request_ids_are_separate_per_service_but_survive_credential_rotation()
-> Result<()> {
    let mut r = Run::new(&[])?;
    let agy = builtin_services().remove("agy").unwrap();
    let mut grant = agy.default_grant.clone();
    grant.allowed_async_modes.insert(AsyncMode::FollowUp);
    r.db.register_run_service(&agy, &grant)?;
    let (_, agy_token) = r.db.issue_service_credential("agy", 150)?;
    let dot_card = r.db.post_follow_up(
        &r.token,
        "event-42",
        Some(r.plan),
        "info",
        "from observer",
        None,
    )?;
    let agy_card = r.db.post_follow_up(
        &agy_token,
        "event-42",
        Some(r.plan),
        "info",
        "from executor",
        None,
    )?;
    assert_ne!(dot_card.id, agy_card.id);
    let last = r.db.latest_event_seq()?;
    r.db.ack_service_events(&r.token, last)?;
    assert_eq!(r.db.poll_service_events(&agy_token, None, 10)?.acked_seq, 0);
    let (_, replacement) = r.db.issue_service_credential("dot", 175)?;
    r.db.revoke_service_credential(r.credential, 176)?;
    assert_eq!(
        r.db.poll_service_events(&replacement, None, 10)?.acked_seq,
        last
    );
    assert_eq!(
        r.db.post_follow_up(
            &replacement,
            "event-42",
            Some(r.plan),
            "info",
            "from observer",
            None
        )?,
        dot_card
    );
    assert_eq!(r.db.latest_event_seq()?, last);
    Ok(())
}

#[test]
fn follow_up_rejects_bad_input_and_rolls_back_every_write_if_journaling_fails() -> Result<()> {
    let mut r = Run::new(&[])?;
    let before = r.db.latest_event_seq()?;
    for (id, task, severity, summary, reference) in [
        ("missing", Some(i64::MAX), "info", "note", None),
        ("hidden", Some(r.backend), "info", "note", None),
        ("severity", Some(r.plan), "fatal", "note", None),
        ("summary", Some(r.plan), "info", "   ", None),
        ("ref", None, "info", "note", Some("  ")),
    ] {
        assert!(
            r.db.post_follow_up(&r.token, id, task, severity, summary, reference)
                .is_err()
        );
    }
    assert!(
        r.db.post_follow_up(
            &r.token,
            "oversize",
            None,
            "info",
            &"x".repeat(20 * 1024),
            None
        )
        .is_err()
    );
    assert!(r.db.list_follow_ups(-1, 1).is_err() && r.db.list_follow_ups(0, 1001).is_err());
    let sql = Connection::open(&r.path)?;
    sql.execute_batch("CREATE TRIGGER abort_receipt BEFORE INSERT ON qiao_idempotency_keys
                       WHEN NEW.op_kind='follow_up' BEGIN SELECT RAISE(ABORT,'simulated receipt failure'); END;")?;
    let err =
        r.db.post_follow_up(&r.token, "rollback", None, "info", "try again", None)
            .unwrap_err();
    assert!(err.to_string().contains("simulated receipt failure"));
    assert_eq!(r.db.latest_event_seq()?, before);
    assert!(r.db.list_follow_ups(0, 10)?.follow_ups.is_empty());
    assert_eq!(
        sql.query_row("SELECT COUNT(*) FROM qiao_idempotency_keys", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    sql.execute_batch("DROP TRIGGER abort_receipt")?;
    assert!(
        r.db.post_follow_up(&r.token, "rollback", None, "info", "try again", None)
            .is_ok()
    );
    Ok(())
}

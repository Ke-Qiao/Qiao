use super::*;
use crate::pipeline::Pipeline;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Barrier},
    thread,
};

fn input() -> QuestionPromptInput {
    serde_json::from_value(json!({"title":"Choose a format","questions":[{
        "id":"format","question":"Which format?",
        "options":[{"label":"Text","description":"Plain text","recommended":true},{"label":"HTML"}]
    }]}))
    .unwrap()
}

fn answer(id: &str, labels: &[&str], written: Option<&str>) -> QuestionAnswer {
    QuestionAnswer {
        question_id: id.into(),
        selected_labels: labels.iter().map(|s| (*s).into()).collect(),
        custom_text: written.map(str::to_owned),
    }
}

fn claim(inbox: &mut Inbox) -> Result<(i64, String)> {
    let id = inbox.enqueue("writer", "Write the document")?.id;
    let task = inbox.claim("writer")?.unwrap();
    assert_eq!(task.id, id);
    Ok((id, task.token.unwrap()))
}

#[test]
fn asking_and_answering_preserve_graph_and_continue_the_same_claim() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("run.sqlite");
    let mut db = Inbox::open(&path)?;
    let flow: Pipeline = serde_json::from_value(json!({"nodes":[
        {"id":"write","agent":"writer","instruction":"Write the document"},
        {"id":"publish","agent":"publisher","instruction":"Publish it","needs":["write"]}
    ]}))?;
    db.submit_pipeline(&flow, "create a document", None)?;
    let task = db.claim("writer")?.unwrap();
    let token = task.token.unwrap();
    let reader = Inbox::open_read_only(&path)?;
    let card = db.ask_task_question(task.id, 1, &token, input())?;
    let snapshot = reader.snapshot()?;
    assert_eq!(snapshot.pending_questions, [card.clone()]);
    assert_eq!(snapshot.tasks[0].status, "claimed");
    assert!(db.claim("publisher")?.is_none());
    let answers = vec![answer("format", &["Text"], Some("UTF-8"))];
    let updated = db.answer_question(card.id, answers.clone(), false)?;
    assert_eq!(updated.status, "answered");
    assert_eq!(updated.answers, Some(answers));
    assert!(updated.answered_at_ms.unwrap() >= updated.asked_at_ms);
    assert!(reader.snapshot()?.pending_questions.is_empty());
    assert_eq!(reader.list_questions(Some(task.id))?, [updated.clone()]);
    assert!(reader.list_questions(Some(task.id + 1))?.is_empty());
    assert!(db.claim("publisher")?.is_none());
    db.finish(task.id, &token, "Text document is ready")?;
    assert!(db.claim("publisher")?.is_some());
    let question_events: Vec<_> = db
        .events(0, 100)?
        .into_iter()
        .filter(|e| e.kind.starts_with("question_"))
        .collect();
    assert_eq!(
        question_events[0].payload,
        Some(json!({"question_id":card.id,"task_id":task.id,
        "attempt":1,"title":"Choose a format","question_count":1}))
    );
    assert_eq!(
        question_events[1].payload,
        Some(json!({"question_id":card.id,"task_id":task.id,
        "attempt":1,"skipped":false}))
    );
    let events: Vec<_> = question_events
        .into_iter()
        .map(|e| (e.task_id, e.kind, e.status))
        .collect();
    assert_eq!(
        events,
        [
            (Some(task.id), "question_asked".into(), "pending".into()),
            (Some(task.id), "question_answered".into(), "answered".into())
        ]
    );
    assert_eq!(Inbox::open_existing(&path)?.get_question(card.id)?, updated);
    Ok(())
}

#[test]
fn question_defaults_and_schema_bounds_include_exact_payload_limit() -> Result<()> {
    let prompt = input();
    assert!(prompt.allow_skip);
    assert!(!prompt.questions[0].multi_select && !prompt.questions[0].options[1].recommended);
    let base = serde_json::to_value(prompt.clone())?;
    for (pointer, value) in [
        ("/title", json!("  ")),
        ("/title", json!("汉".repeat(201))),
        ("/questions", json!([])),
        ("/questions", json!(vec![&base["questions"][0]; 6])),
        (
            "/questions",
            json!([base["questions"][0], base["questions"][0]]),
        ),
        ("/questions/0/id", json!(" ")),
        ("/questions/0/question", json!("")),
        ("/questions/0/options", json!([{"label":"Only"}])),
        (
            "/questions/0/options",
            json!(
                (0..7)
                    .map(|n| json!({"label":n.to_string()}))
                    .collect::<Vec<Value>>()
            ),
        ),
        ("/questions/0/options/0/label", json!(" ")),
        ("/questions/0/options/1/label", json!(" Text ")),
    ] {
        let mut bad = base.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(
            validate_input(&serde_json::from_value(bad)?).is_err(),
            "{pointer}"
        );
    }
    let mut exact = prompt;
    exact.title = "汉".repeat(200);
    let extra = MAX_QUESTION_PAYLOAD_BYTES
        - exact.title.len()
        - serde_json::to_vec(&exact.questions)?.len();
    exact.questions[0].question.push_str(&"x".repeat(extra));
    validate_input(&exact)?;
    exact.questions[0].question.push('x');
    assert!(validate_input(&exact).is_err());
    Ok(())
}

#[test]
fn invalid_answers_never_consume_a_card_and_custom_only_and_multi_select_work() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut db = Inbox::open(&tmp.path().join("run"))?;
    let (id, token) = claim(&mut db)?;
    let mut prompt = input();
    prompt.allow_skip = false;
    let mut extra = prompt.questions[0].clone();
    extra.id = "copies".into();
    extra.multi_select = true;
    prompt.questions.push(extra);
    let card = db.ask_task_question(id, 1, &token, prompt)?;
    assert!(db.answer_question(card.id, vec![], true).is_err());
    let valid = answer("format", &[], Some("PDF"));
    for invalid in [
        vec![],
        vec![valid.clone(), valid.clone()],
        vec![valid.clone(), answer("missing", &["Text"], None)],
        vec![valid.clone(), answer("copies", &["unsupported"], None)],
        vec![valid.clone(), answer("copies", &["Text", "Text"], None)],
        vec![
            answer("format", &["Text", "HTML"], None),
            answer("copies", &["Text"], None),
        ],
        vec![valid.clone(), answer("copies", &[], Some("  "))],
    ] {
        assert!(db.answer_question(card.id, invalid, false).is_err());
    }
    assert!(db.has_pending_question(id, 1)?);
    let answers = vec![valid, answer("copies", &["HTML", "Text"], None)];
    assert_eq!(
        db.answer_question(card.id, answers.clone(), false)?.answers,
        Some(answers)
    );
    Ok(())
}

#[test]
fn two_connections_accept_exactly_one_concurrent_reply_and_two_rounds_per_attempt() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("run");
    let mut db = Inbox::open(&path)?;
    let (id, token) = claim(&mut db)?;
    assert!(db.ask_task_question(id, 2, &token, input()).is_err());
    assert!(db.ask_task_question(id, 1, "wrong", input()).is_err());
    let cancelled = db.ask_task_question(id, 1, &token, input())?;
    assert_eq!(db.cancel_pending_question(cancelled.id)?, 1);
    let card = db.ask_task_question(id, 1, &token, input())?;
    assert!(db.ask_task_question(id, 1, &token, input()).is_err());
    let start = Arc::new(Barrier::new(2));
    let mut writers = Vec::new();
    for _ in 0..2 {
        let db = Inbox::open_existing(&path)?;
        let start = start.clone();
        writers.push(thread::spawn(move || {
            start.wait();
            db.answer_question(card.id, vec![answer("format", &["Text"], None)], false)
        }));
    }
    let outcomes: Vec<_> = writers.into_iter().map(|w| w.join().unwrap()).collect();
    assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
    assert!(
        outcomes
            .iter()
            .find_map(|r| r.as_ref().err())
            .unwrap()
            .to_string()
            .contains("already answered")
    );
    let second = db.ask_task_question(id, 1, &token, input())?;
    assert_eq!(db.cancel_pending_question(card.id)?, 0);
    let skipped = db.answer_question(second.id, vec![answer("format", &["Text"], None)], true)?;
    assert_eq!(skipped.status, "skipped");
    assert_eq!(skipped.answers, Some(vec![]));
    assert!(db.ask_task_question(id, 1, &token, input()).is_err());
    db.fail(id, &token, "failed on a later step")?;
    db.retry(id, false)?;
    let new_token = db.claim("writer")?.unwrap().token.unwrap();
    assert!(db.ask_task_question(id, 2, &token, input()).is_err());
    assert_eq!(db.ask_task_question(id, 2, &new_token, input())?.attempt, 2);
    assert_eq!(db.list_questions(Some(id))?.len(), 4);
    Ok(())
}

#[test]
fn cancellation_and_terminal_paths_retire_only_the_affected_pending_cards() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut db = Inbox::open(&tmp.path().join("run"))?;
    let (first, token) = claim(&mut db)?;
    let (other, other_token) = claim(&mut db)?;
    let card = db.ask_task_question(first, 1, &token, input())?;
    let independent = db.ask_task_question(other, 1, &other_token, input())?;
    db.request_task_cancellation(first, 1)?;
    assert_eq!(db.get_question(card.id)?.status, "cancelled");
    assert!(db.ask_task_question(first, 1, &token, input()).is_err());
    db.complete_task_cancellation(first, 1)?;
    assert!(db.has_pending_question(other, 1)?);
    assert_eq!(db.cancel_pending_questions_for_task(other, 2)?, 0);
    db.cancel_run()?;
    assert_eq!(db.get_question(independent.id)?.status, "cancelled");
    assert!(db.answer_question(independent.id, vec![], true).is_err());
    assert!(db.pending_questions()?.is_empty());
    assert_eq!(db.cancel_all_pending_questions()?, 0);
    Ok(())
}

#[test]
fn completion_failure_lease_retirement_and_superseded_inputs_remove_pending_cards() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut db = Inbox::open(&tmp.path().join("run"))?;
    for change in ["finish", "fail", "retire", "invalidate", "expire"] {
        let (id, token) = claim(&mut db)?;
        let card = db.ask_task_question(id, 1, &token, input())?;
        match change {
            "finish" => {
                db.finish(id, &token, "done")?;
            }
            "fail" => {
                db.fail(id, &token, "failed")?;
            }
            "retire" => {
                db.conn.execute(
                    "UPDATE qiao_claim_leases SET active=0 WHERE task_id=?1",
                    [id],
                )?;
            }
            "invalidate" => {
                db.conn.execute("UPDATE qiao_task_contracts SET current_input_version=current_input_version+1 WHERE task_id=?1",[id])?;
            }
            "expire" => {
                db.conn.execute(
                    "UPDATE qiao_claim_leases SET expires_at_ms=1 WHERE task_id=?1",
                    [id],
                )?;
            }
            _ => unreachable!(),
        }
        assert!(!db.has_pending_question(id, 1)?, "{change}");
        assert_eq!(db.get_question(card.id)?.status, "cancelled", "{change}");
        assert!(
            db.answer_question(card.id, vec![], true).is_err(),
            "{change}"
        );
        assert!(
            db.ask_task_question(id, 1, &token, input()).is_err(),
            "{change}"
        );
    }
    Ok(())
}

#[test]
fn historical_readers_do_not_migrate_and_the_next_writer_installs_questions_once() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("run");
    let mut db = Inbox::open(&path)?;
    let (id, token) = claim(&mut db)?;
    db.conn.execute_batch(
        "DROP VIEW qiao_task_question_history; DROP TABLE qiao_question_paused_leases;
       DROP TRIGGER qiao_questions_lease_ended; DROP TRIGGER qiao_questions_task_ended;
       DROP TRIGGER qiao_questions_input_changed; DROP TABLE qiao_task_questions;
       ALTER TABLE qiao_events DROP COLUMN payload_json;",
    )?;
    let cursor = db.latest_event_seq()?;
    drop(db);
    let reader = Inbox::open_read_only(&path)?;
    assert!(reader.snapshot()?.pending_questions.is_empty());
    assert!(reader.list_questions(None)?.is_empty());
    assert!(!reader.has_pending_question(id, 1)?);
    assert!(
        reader
            .events(0, 100)?
            .iter()
            .all(|event| event.payload.is_none())
    );
    assert!(!inbox::has_table(&reader.conn, "qiao_task_questions")?);
    let db = Inbox::open_existing(&path)?;
    assert_eq!(db.latest_event_seq()?, cursor);
    let card = db.ask_task_question(id, 1, &token, input())?;
    assert_eq!(reader.pending_questions()?, [card.clone()]);
    assert_eq!(Inbox::open_existing(&path)?.list_questions(None)?, [card]);
    Ok(())
}

#[test]
fn waiting_suspends_and_restores_only_the_asking_workers_direct_lease_budget() -> Result<()> {
    use std::time::Duration;
    let tmp = tempfile::tempdir()?;
    let mut db = Inbox::open(&tmp.path().join("run"))?;
    let (id, token) = claim(&mut db)?;
    let (independent, _) = claim(&mut db)?;
    let deadline = state_machine::now_epoch_ms() + 250;
    db.conn
        .execute("UPDATE qiao_claim_leases SET deadline_at_ms=?1", [deadline])?;
    let card = db.ask_task_question(id, 1, &token, input())?;
    let wall = |task: i64| -> Result<Option<i64>> {
        Ok(db.conn.query_row(
            "SELECT deadline_at_ms FROM qiao_claim_leases WHERE task_id=?1 AND active=1",
            [task],
            |r| r.get(0),
        )?)
    };
    assert_eq!(wall(id)?, None);
    assert_eq!(wall(independent)?, Some(deadline));
    thread::sleep(Duration::from_millis(300));
    assert!(db.has_pending_question(id, 1)?);
    let answered = db.answer_question(card.id, vec![], true)?;
    assert_eq!(answered.status, "skipped");
    let remaining = deadline - card.asked_at_ms;
    let before = answered.answered_at_ms.unwrap() + remaining;
    let after = state_machine::now_epoch_ms() + remaining;
    assert!((before..=after).contains(&wall(id)?.unwrap()));
    assert_eq!(wall(independent)?, Some(deadline));
    Ok(())
}

#[test]
fn authenticated_service_questions_preserve_heartbeat_and_takeover_deadlines() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut db = Inbox::open(&tmp.path().join("run"))?;
    let now = state_machine::now_epoch_ms();
    let flow: Pipeline = serde_json::from_value(json!({
        "services":{"chatgpt-web":{"lease_ttl_secs":60,"max_wall_time_secs":90}},
        "nodes":[{"id":"review","agent":"chatgpt-web","instruction":"Review the plan"}]
    }))?;
    db.submit_pipeline(&flow, "Review the plan", None)?;
    let (_, credential) = db.issue_service_credential("chatgpt-web", now)?;
    let lease = db
        .claim_service_task_at(&credential, "claim-review", None, || now, || Ok(()))?
        .unwrap();
    let card = db.ask_task_question(lease.task_id, lease.attempt, &lease.token, input())?;
    let (expires, wall): (i64, i64) = db.conn.query_row(
        "SELECT expires_at_ms,deadline_at_ms FROM qiao_claim_leases WHERE claim_seq=?1",
        [lease.claim_seq],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!((expires, wall), (now + 60_000, now + 90_000));
    assert!(db.has_pending_question(lease.task_id, lease.attempt)?);
    db.conn.execute(
        "UPDATE qiao_claim_leases SET expires_at_ms=?1 WHERE claim_seq=?2",
        params![now - 1, lease.claim_seq],
    )?;
    assert_eq!(db.get_question(card.id)?.status, "cancelled");
    assert!(db.pending_questions()?.is_empty());
    assert!(db.answer_question(card.id, vec![], true).is_err());
    Ok(())
}

#[test]
fn read_only_views_hide_a_missing_mcp_owner_and_answer_retires_only_that_card() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("run.sqlite");
    let mut db = Inbox::open(&path)?;
    let (task, token) = claim(&mut db)?;
    let (other, other_token) = claim(&mut db)?;
    db.conn.execute(
        "UPDATE qiao_claim_leases SET deadline_at_ms=?1 WHERE task_id=?2",
        params![state_machine::now_epoch_ms() + 60_000, task],
    )?;
    let (card, guard) = db.ask_task_question_with_owner(task, 1, &token, input())?;
    let (sibling, _sibling_guard) =
        db.ask_task_question_with_owner(other, 1, &other_token, input())?;
    let reader = Inbox::open_read_only(&path)?;
    assert_eq!(Inbox::open_existing(&path)?.pending_questions()?.len(), 2);
    let cursor = reader.latest_event_seq()?;
    drop(guard);
    assert!(!reader.has_pending_question(task, 1)?);
    assert_eq!(reader.get_question(card.id)?.status, "cancelled");
    assert_eq!(reader.list_questions(Some(task))?[0].status, "cancelled");
    assert_eq!(reader.snapshot()?.pending_questions, [sibling.clone()]);
    assert_eq!(reader.latest_event_seq()?, cursor);
    assert!(db.answer_question(card.id, vec![], true).is_err());
    assert_eq!(reader.events(cursor, 10)?[0].kind, "question_cancelled");
    let restored: i64 = db.conn.query_row(
        "SELECT deadline_at_ms FROM qiao_claim_leases WHERE task_id=?1",
        [task],
        |r| r.get(0),
    )?;
    assert!(restored > state_machine::now_epoch_ms());
    assert_eq!(reader.get_question(sibling.id)?.status, "pending");
    Ok(())
}

#[test]
fn abandoned_files_are_reconciled_on_open_or_reask_without_consuming_a_round() -> Result<()> {
    use std::{fs, os::unix::fs::OpenOptionsExt};
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("run.sqlite");
    let dir = tmp.path().join("run.sqlite.question-locks");
    let mut db = Inbox::open(&path)?;
    let (task, token) = claim(&mut db)?;
    let (first, guard) = db.ask_task_question_with_owner(task, 1, &token, input())?;
    let marker = dir.join(first.id.to_string());
    assert!(marker.is_file());
    drop(guard);
    assert!(!marker.exists());
    // A force-killed process leaves the same empty file, without its lock.
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&marker)?;
    let (second, guard) = db.ask_task_question_with_owner(task, 1, &token, input())?;
    assert!(!marker.exists());
    assert_eq!(db.get_question(first.id)?.status, "cancelled");
    assert_eq!(db.get_question(second.id)?.status, "pending");
    drop(guard);
    let next_marker = dir.join((second.id + 1).to_string());
    // Uncommitted owner creation can also leave an unlocked marker.
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&next_marker)?;
    let reopened = Inbox::open_existing(&path)?;
    assert!(reopened.pending_questions()?.is_empty());
    assert_eq!(reopened.get_question(second.id)?.status, "cancelled");
    assert_eq!(fs::read_dir(dir)?.count(), 0);
    let (live, _guard) = reopened.ask_task_question_with_owner(task, 1, &token, input())?;
    assert_eq!(
        reopened.answer_question(live.id, vec![], true)?.status,
        "skipped"
    );
    Ok(())
}

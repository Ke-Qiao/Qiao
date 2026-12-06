//! A question belongs to a single live task attempt. Asking and answering leave
//! the task claimed, so its dependents continue to wait for the actual result.

pub use qiao_protocol::questions::*;

use crate::{Inbox, inbox, state_machine};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use std::collections::HashSet;

mod owner;
pub use owner::QuestionOwner;
pub(crate) use owner::reconcile_on_open;

pub(crate) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    if !crate::events::has_event_payload(tx)? {
        tx.execute("ALTER TABLE qiao_events ADD COLUMN payload_json TEXT", [])?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS qiao_task_questions (
            id INTEGER PRIMARY KEY,
            task_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
            attempt INTEGER NOT NULL CHECK(attempt > 0),
            status TEXT NOT NULL CHECK(status IN ('pending','answered','skipped','cancelled')),
            title TEXT NOT NULL,
            allow_skip INTEGER NOT NULL DEFAULT 1,
            questions_json TEXT NOT NULL,
            answers_json TEXT,
            asked_at_ms INTEGER NOT NULL,
            answered_at_ms INTEGER
         );
         CREATE INDEX IF NOT EXISTS qiao_questions_by_attempt ON qiao_task_questions(task_id,attempt,status);
         CREATE UNIQUE INDEX IF NOT EXISTS qiao_one_pending_question
            ON qiao_task_questions(task_id,attempt) WHERE status='pending';
         CREATE TABLE IF NOT EXISTS qiao_task_question_owners (
            question_id INTEGER PRIMARY KEY REFERENCES qiao_task_questions(id)
         );
         CREATE TRIGGER IF NOT EXISTS qiao_question_owner_closed
         AFTER UPDATE OF status ON qiao_task_questions WHEN NEW.status<>'pending' BEGIN
            DELETE FROM qiao_task_question_owners WHERE question_id=NEW.id;
         END;

         CREATE TABLE IF NOT EXISTS qiao_question_paused_leases (
            question_id INTEGER PRIMARY KEY REFERENCES qiao_task_questions(id),
            claim_seq INTEGER NOT NULL REFERENCES qiao_claim_leases(claim_seq),
            wall_remaining_ms INTEGER, ttl_remaining_ms INTEGER
         );
         CREATE TRIGGER IF NOT EXISTS qiao_question_asked AFTER INSERT ON qiao_task_questions BEGIN
            INSERT INTO qiao_events(task_id,kind,status,payload_json)
            VALUES(NEW.task_id,'question_asked',NEW.status,json_object('question_id',NEW.id,
                   'task_id',NEW.task_id,'attempt',NEW.attempt,'title',NEW.title,
                   'question_count',json_array_length(NEW.questions_json)));

            -- Only Qiao's direct worker receipts have their execution clocks
            -- paused. Independently authenticated services retain their lease
            -- expiry, heartbeat and takeover contracts.
            INSERT INTO qiao_question_paused_leases(question_id,claim_seq,wall_remaining_ms,ttl_remaining_ms)
            SELECT NEW.id,l.claim_seq,max(1,l.deadline_at_ms-NEW.asked_at_ms),max(1,l.expires_at_ms-NEW.asked_at_ms)
            FROM qiao_claim_leases l WHERE l.task_id=NEW.task_id AND l.attempt=NEW.attempt AND l.active=1
            AND (l.deadline_at_ms IS NOT NULL OR l.expires_at_ms IS NOT NULL)
            AND NOT EXISTS(SELECT 1 FROM qiao_idempotency_keys k WHERE k.claim_seq_ref=l.claim_seq
                           AND k.op_kind IN ('claim','takeover'));
            UPDATE qiao_claim_leases SET deadline_at_ms=NULL,expires_at_ms=NULL
            WHERE claim_seq=(SELECT claim_seq FROM qiao_question_paused_leases WHERE question_id=NEW.id);
         END;
         CREATE TRIGGER IF NOT EXISTS qiao_question_closed AFTER UPDATE OF status ON qiao_task_questions
         WHEN OLD.status='pending' AND NEW.status<>'pending' BEGIN
            INSERT INTO qiao_events(task_id,kind,status,payload_json) VALUES(NEW.task_id,
                CASE NEW.status WHEN 'cancelled' THEN 'question_cancelled' ELSE 'question_answered' END,
                NEW.status,
                CASE WHEN NEW.status='cancelled' THEN NULL ELSE json_object('question_id',NEW.id,
                     'task_id',NEW.task_id,'attempt',NEW.attempt,'skipped',json(
                     CASE NEW.status WHEN 'skipped' THEN 'true' ELSE 'false' END)) END);
            UPDATE qiao_claim_leases SET
                deadline_at_ms=coalesce(deadline_at_ms,(SELECT CAST(unixepoch('subsec')*1000 AS INTEGER)+wall_remaining_ms
                    FROM qiao_question_paused_leases WHERE question_id=NEW.id)),
                expires_at_ms=coalesce(expires_at_ms,(SELECT CAST(unixepoch('subsec')*1000 AS INTEGER)+ttl_remaining_ms
                    FROM qiao_question_paused_leases WHERE question_id=NEW.id))
            WHERE active=1 AND claim_seq=(SELECT claim_seq FROM qiao_question_paused_leases WHERE question_id=NEW.id);
            DELETE FROM qiao_question_paused_leases WHERE question_id=NEW.id;
         END;
         CREATE TRIGGER IF NOT EXISTS qiao_questions_task_ended AFTER UPDATE OF status,token,agent ON inbox_tasks
         WHEN OLD.status='claimed' AND (NEW.status<>'claimed' OR OLD.token IS NOT NEW.token OR OLD.agent<>NEW.agent) BEGIN
            UPDATE qiao_task_questions SET status='cancelled' WHERE task_id=OLD.id AND status='pending';
         END;
         CREATE TRIGGER IF NOT EXISTS qiao_questions_lease_ended AFTER UPDATE OF active ON qiao_claim_leases
         WHEN OLD.active=1 AND NEW.active=0 BEGIN
            UPDATE qiao_task_questions SET status='cancelled'
            WHERE task_id=OLD.task_id AND attempt=OLD.attempt AND status='pending';
         END;
         CREATE TRIGGER IF NOT EXISTS qiao_questions_input_changed AFTER UPDATE OF current_input_version ON qiao_task_contracts
         WHEN NEW.current_input_version<>OLD.current_input_version BEGIN
            UPDATE qiao_task_questions SET status='cancelled' WHERE task_id=OLD.task_id AND status='pending';
         END;

         -- Clock expiry can precede the next writer. Read-only snapshots and tool
         -- waiters must stop advertising the question at the actual deadline.
         CREATE VIEW IF NOT EXISTS qiao_task_question_history AS
            SELECT q.id,q.task_id,q.attempt,
                CASE WHEN q.status='pending' AND EXISTS(
                    SELECT 1 FROM qiao_claim_leases l WHERE l.task_id=q.task_id AND l.attempt=q.attempt
                    AND l.active=1 AND (l.expires_at_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER)
                                     OR l.deadline_at_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER))
                ) THEN 'cancelled' ELSE q.status END AS status,
                q.title,q.allow_skip,q.questions_json,q.answers_json,q.asked_at_ms,q.answered_at_ms
            FROM qiao_task_questions q;"
    )?;
    Ok(())
}

fn validate_input(input: &QuestionPromptInput) -> Result<String> {
    let title = input.title.trim();
    ensure!(
        (1..=200).contains(&title.chars().count()),
        "question card title must contain 1 to 200 characters"
    );
    ensure!(
        (1..=5).contains(&input.questions.len()),
        "a card requires 1 to 5 questions"
    );
    let mut ids = HashSet::new();
    for item in &input.questions {
        ensure!(
            !item.id.trim().is_empty() && ids.insert(item.id.trim()),
            "question IDs must be nonempty and unique"
        );
        ensure!(
            !item.question.trim().is_empty(),
            "question text is required"
        );
        ensure!(
            (2..=6).contains(&item.options.len()),
            "each question requires 2 to 6 options"
        );
        let mut labels = HashSet::new();
        for option in &item.options {
            ensure!(
                !option.label.trim().is_empty() && labels.insert(option.label.trim()),
                "option labels must be nonempty and unique within a question"
            );
        }
    }
    let questions_json = serde_json::to_string(&input.questions)?;
    ensure!(
        questions_json.len() + title.len() <= MAX_QUESTION_PAYLOAD_BYTES,
        "question card exceeds 16 KiB"
    );
    Ok(questions_json)
}

fn validate_answers(
    card: &TaskQuestionCard,
    answers: &[QuestionAnswer],
    skipped: bool,
) -> Result<()> {
    if skipped {
        ensure!(
            card.allow_skip,
            "this question card does not allow skipping"
        );
        return Ok(());
    }
    ensure!(
        answers.len() == card.questions.len(),
        "answer every question on the card"
    );
    let mut ids = HashSet::new();
    for answer in answers {
        let item = card
            .questions
            .iter()
            .find(|q| q.id == answer.question_id)
            .context("unknown question ID")?;
        ensure!(
            ids.insert(&answer.question_id),
            "duplicate answer for question"
        );
        ensure!(
            !answer.selected_labels.is_empty()
                || answer
                    .custom_text
                    .as_ref()
                    .is_some_and(|s| !s.trim().is_empty()),
            "each question needs a selected option or a written answer"
        );
        ensure!(
            item.multi_select || answer.selected_labels.len() <= 1,
            "select only one option for this question"
        );
        let mut labels = HashSet::new();
        for label in &answer.selected_labels {
            ensure!(
                item.options.iter().any(|option| option.label == *label),
                "answer contains an unknown option"
            );
            ensure!(labels.insert(label), "answer repeats an option");
        }
    }
    Ok(())
}

fn card_from_row(row: &Row<'_>) -> rusqlite::Result<TaskQuestionCard> {
    Ok(TaskQuestionCard {
        id: row.get(0)?,
        task_id: row.get(1)?,
        attempt: row.get(2)?,
        status: row.get(3)?,
        title: row.get(4)?,
        allow_skip: row.get(5)?,
        questions: inbox::json_column(row, 6)?.ok_or_else(|| {
            rusqlite::Error::InvalidColumnType(
                6,
                "questions_json".into(),
                rusqlite::types::Type::Null,
            )
        })?,
        answers: inbox::json_column(row, 7)?,
        asked_at_ms: row.get(8)?,
        answered_at_ms: row.get(9)?,
    })
}

#[cfg(test)]
mod tests;

fn read_card(conn: &Connection, id: i64) -> Result<TaskQuestionCard> {
    let owned = owner::projection(conn)?;
    let (card, owned) = conn
        .query_row(
            &format!("SELECT h.*,{owned} FROM qiao_task_question_history h WHERE h.id=?1"),
            [id],
            |r| Ok((card_from_row(r)?, r.get(10)?)),
        )
        .optional()?
        .context("unknown question card")?;
    visible_card(conn, card, owned)
}

fn visible_card(
    conn: &Connection,
    mut card: TaskQuestionCard,
    owned: bool,
) -> Result<TaskQuestionCard> {
    if owned && card.status == "pending" && !owner::live(conn, card.id)? {
        card.status = "cancelled".into();
    }
    Ok(card)
}

/// The claim receipt is needed to ask. The operator can answer without ever
/// reading that receipt, while the same live-lease checks still apply.
fn live_attempt(
    conn: &Connection,
    task_id: i64,
    attempt: u32,
    token: Option<&str>,
) -> Result<bool> {
    let receipt_hash = token.map(|value| crate::crypto::sha256_hex(value.as_bytes()));
    let claim_seq = conn
        .query_row(
            "SELECT l.claim_seq FROM qiao_claim_leases l JOIN inbox_tasks t ON l.task_id=t.id
         WHERE l.task_id=?1 AND l.attempt=?2 AND l.active=1
           AND (?3 IS NULL OR (l.token_hash=?3 AND t.token=?4))",
            params![task_id, attempt, receipt_hash, token],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    let Some(seq) = claim_seq else {
        return Ok(false);
    };
    Ok(!inbox::cancellation_requested(conn, task_id)?
        && state_machine::compute_lease_currently_active(conn, seq, state_machine::now_epoch_ms())?)
}

pub(crate) fn cancel_for_attempt(conn: &Connection, task_id: i64, attempt: u32) -> Result<usize> {
    Ok(conn.execute("UPDATE qiao_task_questions SET status='cancelled' WHERE task_id=?1 AND attempt=?2 AND status='pending'", params![task_id, attempt])?)
}

impl Inbox {
    pub fn ask_task_question(
        &self,
        task_id: i64,
        attempt: u32,
        token: &str,
        input: QuestionPromptInput,
    ) -> Result<TaskQuestionCard> {
        Ok(self
            .create_question(task_id, attempt, token, input, false)?
            .0)
    }

    /// Hold the returned guard for the lifetime of a waiting MCP tool call.
    pub fn ask_task_question_with_owner(
        &self,
        task_id: i64,
        attempt: u32,
        token: &str,
        input: QuestionPromptInput,
    ) -> Result<(TaskQuestionCard, QuestionOwner)> {
        let (card, owner) = self.create_question(task_id, attempt, token, input, true)?;
        Ok((card, owner.context("missing question owner")?))
    }

    fn create_question(
        &self,
        task_id: i64,
        attempt: u32,
        token: &str,
        input: QuestionPromptInput,
        owned: bool,
    ) -> Result<(TaskQuestionCard, Option<QuestionOwner>)> {
        let questions_json = validate_input(&input)?;
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        owner::reconcile(&tx)?;
        ensure!(
            live_attempt(&tx, task_id, attempt, Some(token))?,
            "task attempt or claim receipt is no longer active"
        );
        let (count, pending) = tx.query_row(
            "SELECT count(*),count(*) FILTER (WHERE status='pending') FROM qiao_task_questions
             WHERE task_id=?1 AND attempt=?2 AND status<>'cancelled'",
            params![task_id, attempt],
            |r| Ok((r.get::<_, usize>(0)?, r.get::<_, usize>(1)?)),
        )?;
        ensure!(
            pending == 0,
            "this attempt already has a pending question card"
        );
        ensure!(
            count < MAX_QUESTIONS_PER_ATTEMPT,
            "this attempt has reached its limit of two question cards; proceed with your best judgement"
        );
        tx.execute(
            "INSERT INTO qiao_task_questions(task_id,attempt,status,title,allow_skip,questions_json,asked_at_ms)
             VALUES(?1,?2,'pending',?3,?4,?5,?6)",
            params![task_id,attempt,input.title.trim(),input.allow_skip,questions_json,state_machine::now_epoch_ms()],
        )?;
        let card = read_card(&tx, tx.last_insert_rowid())?;
        let owner = if owned {
            Some(QuestionOwner::create(&tx, card.id)?)
        } else {
            None
        };
        tx.commit()?;
        Ok((card, owner))
    }

    pub fn answer_question(
        &self,
        question_id: i64,
        answers: Vec<QuestionAnswer>,
        skipped: bool,
    ) -> Result<TaskQuestionCard> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        owner::reconcile(&tx)?;
        let card = read_card(&tx, question_id)?;
        if card.status == "cancelled"
            || (card.status == "pending" && !live_attempt(&tx, card.task_id, card.attempt, None)?)
        {
            tx.execute("UPDATE qiao_task_questions SET status='cancelled' WHERE id=?1 AND status='pending'", [question_id])?;
            tx.commit()?;
            anyhow::bail!("question card is cancelled");
        }
        ensure!(
            card.status == "pending",
            "question card is already {}",
            card.status
        );
        validate_answers(&card, &answers, skipped)?;
        let status = if skipped { "skipped" } else { "answered" };
        let answers = if skipped { Vec::new() } else { answers };
        tx.execute("UPDATE qiao_task_questions SET status=?2,answers_json=?3,answered_at_ms=?4 WHERE id=?1 AND status='pending'",
            params![question_id,status,serde_json::to_string(&answers)?,state_machine::now_epoch_ms()])?;
        let updated = read_card(&tx, question_id)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn get_question(&self, id: i64) -> Result<TaskQuestionCard> {
        ensure!(
            inbox::has_table(&self.conn, "qiao_task_questions")?,
            "unknown question card"
        );
        read_card(&self.conn, id)
    }

    fn question_history(&self, task: Option<i64>, pending: bool) -> Result<Vec<TaskQuestionCard>> {
        if !inbox::has_table(&self.conn, "qiao_task_questions")? {
            return Ok(Vec::new());
        }
        let owned = owner::projection(&self.conn)?;
        let mut query = self.conn.prepare(&format!(
            "SELECT h.*,{owned} FROM qiao_task_question_history h WHERE (?1 IS NULL OR task_id=?1)
                AND (NOT ?2 OR status='pending') ORDER BY id"
        ))?;
        let mut rows = query.query(params![task, pending])?;
        let mut cards = Vec::new();
        while let Some(row) = rows.next()? {
            let card = visible_card(&self.conn, card_from_row(row)?, row.get(10)?)?;
            if !pending || card.status == "pending" {
                cards.push(card);
            }
        }
        Ok(cards)
    }

    pub fn list_questions(&self, task: Option<i64>) -> Result<Vec<TaskQuestionCard>> {
        self.question_history(task, false)
    }

    pub fn pending_questions(&self) -> Result<Vec<TaskQuestionCard>> {
        self.question_history(None, true)
    }

    pub fn has_pending_question(&self, task_id: i64, attempt: u32) -> Result<bool> {
        if !inbox::has_table(&self.conn, "qiao_task_questions")? {
            return Ok(false);
        }
        let owned = owner::projection(&self.conn)?;
        let record = self.conn.query_row(
            &format!("SELECT h.id,{owned} FROM qiao_task_question_history h WHERE task_id=?1 AND attempt=?2 AND status='pending'"),
            params![task_id, attempt], |r| Ok((r.get(0)?,r.get::<_,bool>(1)?)),
        ).optional()?;
        match record {
            Some((id, owned)) => Ok(!owned || owner::live(&self.conn, id)?),
            None => Ok(false),
        }
    }

    pub fn cancel_pending_question(&self, id: i64) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE qiao_task_questions SET status='cancelled' WHERE id=?1 AND status='pending'",
            [id],
        )?)
    }

    pub fn cancel_pending_questions_for_task(&self, task_id: i64, attempt: u32) -> Result<usize> {
        cancel_for_attempt(&self.conn, task_id, attempt)
    }

    pub fn cancel_all_pending_questions(&self) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE qiao_task_questions SET status='cancelled' WHERE status='pending'",
            [],
        )?)
    }
}

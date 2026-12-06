use crate::{
    Inbox, Task,
    contracts::TaskRole,
    export::ExportPolicy,
    inbox::{has_table, has_task_contracts, task_from_row, validate_agent, validate_text},
    pipeline::Project,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

/// Guidance shared by standalone plans, subsequent turns and dispatch planners.
pub const PLANNING_QUESTION_GUIDANCE: &str = r#"请求和仓库无法解答影响需求、架构或方向的关键问题时才提问。每轮 1–4 题，每题 2–5 个选项并标出推荐项。界面自带“其他”。最多两轮。使用 ask_user 工具；AGY CLI 也可以单独输出如下 JSON 块并等待回答。
```qiao-questions
{"title":"交付目标","questions":[{"id":"scope","question":"首版交付什么？","options":[{"label":"试点版","recommended":true},{"label":"完整版本"}]}]}
```
信息足够时直接输出最终方案或要求的派单 JSON。"#;

const USER_REQUEST: &str = "\n\nUser request\n";
const HISTORY_TURNS: usize = 8;
const EXCERPT_BYTES: usize = 4096;

/// Called under the same transaction as the snapshot or the new reply.
pub(crate) fn latest_text_turn(conn: &Connection) -> Result<Option<i64>> {
    let disallowed = if has_task_contracts(conn)? {
        "t.agent='integrator' OR NOT EXISTS (
             SELECT 1 FROM qiao_task_contracts c WHERE c.task_id=t.id
             AND c.required_role IN ('plan','report','review') AND c.required_output='text')"
    } else if has_table(conn, "qiao_dispatch")? {
        "t.agent IN ('codex','claude','integrator') OR EXISTS (
             SELECT 1 FROM qiao_dispatch d WHERE d.task_id=t.id)"
    } else {
        "t.agent IN ('codex','claude','integrator')"
    };
    Ok(conn.query_row(
        &format!(
            "SELECT MAX(id) FROM inbox_tasks WHERE status='completed'
             AND NOT EXISTS (SELECT 1 FROM inbox_tasks t
                             WHERE t.status IN ('queued','claimed') OR {disallowed})"
        ),
        [],
        |r| r.get(0),
    )?)
}

pub(crate) fn is_reply(conn: &Connection, id: i64) -> Result<bool> {
    Ok(has_table(conn, "qiao_conversation_turns")?
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_conversation_turns WHERE task_id=?1)",
            [id],
            |r| r.get(0),
        )?)
}

impl Inbox {
    pub fn continue_standalone_task(
        &mut self,
        parent_task_id: i64,
        message: &str,
        agent: Option<&str>,
    ) -> Result<Task> {
        let message = message.trim();
        validate_text(message, "message")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cancelled: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
            [],
            |r| r.get(0),
        )?;
        ensure!(!cancelled, "run is cancelled");
        ensure!(
            Project::read(&tx)?.is_none(),
            "conversation replies require a standalone run"
        );
        ensure!(
            latest_text_turn(&tx)? == Some(parent_task_id),
            "reply to the latest completed text task after all active tasks finish"
        );
        let (parent_agent, turn): (String, i64) = tx.query_row(
            "SELECT agent,(SELECT COUNT(*)+1 FROM inbox_tasks) FROM inbox_tasks WHERE id=?1",
            [parent_task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let agent = agent.unwrap_or(&parent_agent);
        validate_agent(agent)?;
        ensure!(
            agent != "integrator",
            "integrator cannot answer a conversation"
        );
        let key = format!("reply-{turn}");
        let key_used: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_task_contracts WHERE node_slug=?1)",
            [&key],
            |r| r.get(0),
        )?;
        ensure!(!key_used, "node key {key} already exists");
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS qiao_conversation_turns (
                task_id INTEGER PRIMARY KEY REFERENCES inbox_tasks(id), message TEXT NOT NULL)",
        )?;
        tx.execute(
            "INSERT INTO inbox_tasks(agent,instruction) VALUES (?1,?2)",
            params![agent, message],
        )?;
        let id = tx.last_insert_rowid();
        let policy_id = crate::state_machine::ensure_run_meta_and_default_policy(&tx)?;
        crate::state_machine::ensure_default_service_and_contract_in_tx(
            &tx,
            id,
            Some(&key),
            agent,
            Some(TaskRole::Plan),
            false,
            false,
            None,
        )?;
        let (svc, _, grant) =
            crate::state_machine::load_registered_service_and_latest_grant(&tx, agent)?;
        ensure!(
            grant.allowed_stage_roles.contains(&TaskRole::Plan),
            "service {agent} is not authorized for planning"
        );
        let policy = ExportPolicy::load(&tx, policy_id)?;
        let instruction = conversation_instruction(
            &tx,
            &key,
            message,
            svc.adapter.max_initial_input_bytes,
            &policy,
        )?;
        let mut task = tx.query_row(
            "UPDATE inbox_tasks SET instruction=?2 WHERE id=?1 RETURNING id,agent,instruction,status,NULL,result",
            params![id, instruction],
            task_from_row,
        )?;
        tx.execute(
            "INSERT INTO qiao_deps(parent_id,child_id) VALUES (?1,?2)",
            [parent_task_id, task.id],
        )?;
        tx.execute(
            "INSERT INTO qiao_conversation_turns(task_id,message) VALUES (?1,?2)",
            params![task.id, message],
        )?;
        tx.commit()?;
        task.role = Some(TaskRole::Plan);
        task.node_key = Some(key);
        Ok(task)
    }
}

/// Include the original goal even after older turns drop out of the window. Quote each
/// history line so arbitrary Markdown and earlier wire section markers remain plain data.
fn conversation_instruction(
    tx: &Transaction<'_>,
    key: &str,
    message: &str,
    limit: usize,
    policy: &ExportPolicy,
) -> Result<String> {
    let mut prompt = format!(
        "Task [{key}]\n继续上一轮自由规划对话，结合历史上下文回应用户的补充说明并输出更新后的完整方案。\n{PLANNING_QUESTION_GUIDANCE}\n\nConversation history"
    );
    let history_budget = limit
        .checked_sub(prompt.len() + USER_REQUEST.len() + message.len())
        .context("reply and its task header exceed the service input limit")?;
    let mut history = String::new();
    let initial_prefix = crate::view::initial_request_prefix(tx)?;
    let mut stmt = tx.prepare(
        "SELECT t.agent,t.instruction,t.result,c.node_slug,turn.message,t.status
         FROM inbox_tasks t JOIN qiao_task_contracts c ON c.task_id=t.id
         LEFT JOIN qiao_conversation_turns turn ON turn.task_id=t.id
         WHERE t.id=(SELECT MIN(id) FROM inbox_tasks)
            OR t.id IN (SELECT id FROM inbox_tasks WHERE status='completed' ORDER BY id DESC LIMIT ?1)
         ORDER BY t.id",
    )?;
    let mut rows = stmt.query([HISTORY_TURNS])?;
    let mut first = true;
    while let Some(row) = rows.next()? {
        let agent: String = row.get(0)?;
        let instruction: String = row.get(1)?;
        let reply: Option<String> = row.get(4)?;
        let node: Option<String> = row.get(3)?;
        let user = if let Some(reply) = reply.as_deref() {
            reply
        } else if first
            && let Some(goal) = initial_prefix
                .as_deref()
                .and_then(|p| instruction.strip_prefix(p))
        {
            goal
        } else if node.is_some()
            && let Some((_, goal)) = instruction.split_once(USER_REQUEST)
        {
            goal
        } else {
            &instruction
        };
        // Whole-field scrubbing must precede truncation, which could cut through a PEM block.
        append_excerpt(
            &mut history,
            if first { "Original user goal" } else { "User" },
            &policy.scrub(user).sanitized_text,
        );
        if row.get::<_, String>(5)? == "completed"
            && let Some(result) = row.get::<_, Option<String>>(2)?
        {
            append_excerpt(
                &mut history,
                &format!("Assistant ({agent})"),
                &policy.scrub(&result).sanitized_text,
            );
        }
        first = false;
    }
    // Preserve the current question verbatim. If it leaves little room, retain the
    // oldest goal and the newest exchange before dropping the middle of the history.
    if history.len() <= history_budget {
        prompt.push_str(&history);
    } else if history_budget >= "\n…\n".len() {
        let half = (history_budget - "\n…\n".len()) / 2;
        prompt.push_str(&history[..history.floor_char_boundary(half)]);
        prompt.push_str("\n…\n");
        prompt.push_str(&history[history.ceil_char_boundary(history.len() - half)..]);
    }
    prompt.push_str(USER_REQUEST);
    prompt.push_str(message);
    validate_text(&prompt, "combined conversation instruction")?;
    Ok(prompt)
}

fn append_excerpt(prompt: &mut String, label: &str, text: &str) {
    prompt.push('\n');
    prompt.push_str(label);
    prompt.push('\n');
    prompt.push_str("> ");
    if text.len() <= EXCERPT_BYTES {
        prompt.push_str(&text.replace('\n', "\n> "));
    } else {
        let half = EXCERPT_BYTES / 2;
        let head = &text[..text.floor_char_boundary(half)];
        let tail = &text[text.ceil_char_boundary(text.len() - half)..];
        prompt.push_str(&head.replace('\n', "\n> "));
        prompt.push_str("\n> …\n> ");
        prompt.push_str(&tail.replace('\n', "\n> "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::RequiredOutput;
    use crate::pipeline::Pipeline;
    use serde_json::json;

    fn submit(inbox: &mut Inbox, project: Option<&Project>) -> Result<i64> {
        let flow: Pipeline = serde_json::from_value(json!({"nodes":[{
            "id":"auto", "agent":"agy-cli", "role":"plan",
            "instruction":"Plan\n\nUser request\na placeholder"
        }]}))?;
        Ok(inbox.submit_pipeline(&flow, "Design my workflow", project)?["auto"])
    }

    #[test]
    fn conversation_turns_remain_ordered_and_claims_carry_bounded_history() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("run.sqlite");
        let mut inbox = Inbox::open(&path)?;
        assert!(!inbox.snapshot()?.can_continue_conversation);
        let first = submit(&mut inbox, None)?;
        assert!(!inbox.snapshot()?.can_continue_conversation);
        let claimed = inbox.claim("agy-cli")?.unwrap();
        assert!(!inbox.snapshot()?.can_continue_conversation);
        let padding = "答".repeat(150_000);
        let answer = format!(
            "Proposed workflow\n\nUser request\n{padding} OMITTED_MIDDLE {padding}\nWhich teams?"
        );
        inbox.finish(first, &claimed.token.unwrap(), &answer)?;
        let mut inbox = Inbox::open_existing(&path)?;
        assert!(inbox.snapshot()?.can_continue_conversation);
        let cursor = inbox.latest_event_seq()?;
        for (text, agent) in [
            ("   ", None),
            ("hi", Some("integrator")),
            ("hi", Some("a b")),
        ] {
            assert!(inbox.continue_standalone_task(first, text, agent).is_err());
        }
        // Even a valid standalone message may leave no space for the required task header.
        assert!(
            inbox
                .continue_standalone_task(first, &"x".repeat(1024 * 1024), None)
                .is_err()
        );
        assert_eq!(inbox.latest_event_seq()?, cursor);
        let question = "Two teams\n\nUser request\n(including QA)";
        let second =
            inbox.continue_standalone_task(first, &format!(" {question} "), Some("claude"))?;
        assert_eq!(second.agent, "claude");
        assert_eq!(second.node_key.as_deref(), Some("reply-2"));
        assert_eq!(second.role, Some(TaskRole::Plan));
        assert_eq!(
            inbox.task_contract(second.id)?.required_output,
            RequiredOutput::Text
        );
        let attempts = inbox.attempts(second.id)?;
        assert_eq!(attempts.len(), 1);
        assert_eq!(
            (attempts[0].number, attempts[0].status.as_str()),
            (1, "queued")
        );
        let events = inbox.events(cursor, 10)?;
        assert!(
            events
                .iter()
                .any(|e| e.task_id == Some(second.id) && e.kind == "task_created")
        );
        assert!(!inbox.snapshot()?.can_continue_conversation);
        assert!(
            inbox
                .continue_standalone_task(first, "double-click", None)
                .is_err()
        );
        let claimed = inbox.claim_attempt("claude", second.id, 1)?.unwrap();
        assert!(claimed.instruction.contains("Design my workflow"));
        assert!(claimed.instruction.contains("Which teams?"));
        assert!(!claimed.instruction.contains("a placeholder"));
        assert!(claimed.instruction.contains("Proposed workflow"));
        assert!(!claimed.instruction.contains("OMITTED_MIDDLE"));
        assert_eq!(
            claimed.instruction.split_once(USER_REQUEST).unwrap().1,
            question
        );
        assert!(claimed.instruction.len() < 16 * 1024);
        assert!(!inbox.snapshot()?.can_continue_conversation);
        assert!(
            inbox
                .continue_standalone_task(first, "already claimed", None)
                .is_err()
        );
        inbox.finish(
            second.id,
            &claimed.token.unwrap(),
            "Introduce a weekly review",
        )?;
        assert!(inbox.snapshot()?.can_continue_conversation);
        assert!(inbox.continue_standalone_task(first, "fork", None).is_err());
        let third = inbox.continue_standalone_task(second.id, "Add owners", None)?;
        assert_eq!(third.agent, "claude");
        assert_eq!(third.node_key.as_deref(), Some("reply-3"));
        assert!(third.instruction.contains("> Two teams"));
        assert!(third.instruction.contains("Introduce a weekly review"));
        assert!(third.instruction.ends_with("\n\nUser request\nAdd owners"));
        let snap = inbox.snapshot()?;
        assert_eq!(snap.tasks[2].node_key.as_deref(), Some("reply-3"));
        assert_eq!(snap.tasks[2].role, Some(TaskRole::Plan));
        assert_eq!(
            serde_json::to_value(snap.edges)?,
            json!([
                {"from":first,"to":second.id},{"from":second.id,"to":third.id}
            ])
        );
        assert!(!snap.can_enqueue);
        assert!(inbox.enqueue("agy-cli", "unrelated").is_err());
        inbox.cancel_run()?;
        assert!(!inbox.snapshot()?.can_continue_conversation);
        assert!(
            inbox
                .continue_standalone_task(second.id, "cancelled", None)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn conversation_rejects_bound_runs_and_runs_with_coding_contracts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let project = serde_json::from_value(json!({
            "root":dir.path(), "base":"0".repeat(40), "branch":null
        }))?;
        let mut bound = Inbox::open(&dir.path().join("bound.sqlite"))?;
        let first = submit(&mut bound, Some(&project))?;
        let claimed = bound.claim("agy-cli")?.unwrap();
        bound.finish(first, &claimed.token.unwrap(), "ready")?;
        assert!(!bound.snapshot()?.can_continue_conversation);
        assert!(
            bound
                .continue_standalone_task(first, "reply", None)
                .is_err()
        );
        let mut code = Inbox::open(&dir.path().join("code.sqlite"))?;
        let first = code.enqueue("codex", "Change a file")?.id;
        let claimed = code.claim("codex")?.unwrap();
        code.finish(first, &claimed.token.unwrap(), "done")?;
        assert!(!code.snapshot()?.can_continue_conversation);
        assert!(code.continue_standalone_task(first, "reply", None).is_err());
        Ok(())
    }

    #[test]
    fn conversation_concurrent_clients_cannot_fork_a_completed_turn() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.sqlite");
        let mut inbox = Inbox::open(&path)?;
        let first = inbox.enqueue("agy-cli", "initial goal")?.id;
        let claimed = inbox.claim("agy-cli")?.unwrap();
        inbox.finish(first, &claimed.token.unwrap(), "completed answer")?;
        let barrier = std::sync::Barrier::new(2);
        let submit_once = || -> Result<bool> {
            let mut client = Inbox::open_existing(&path)?;
            barrier.wait();
            Ok(client
                .continue_standalone_task(first, "Follow up", None)
                .is_ok())
        };
        let results = std::thread::scope(|scope| {
            let a = scope.spawn(submit_once);
            let b = scope.spawn(submit_once);
            [a.join().unwrap(), b.join().unwrap()]
        });
        let [a, b] = results;
        assert_ne!(a?, b?);
        assert_eq!(inbox.snapshot()?.tasks.len(), 2);
        Ok(())
    }
}

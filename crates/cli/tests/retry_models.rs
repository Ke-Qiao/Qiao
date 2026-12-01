//! One run, late-bound models, and a retry that must preserve its successful sibling.
#[path = "support/control.rs"]
mod control;

use anyhow::{Result, ensure};
use qiao_core::Inbox;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn api(mut cli: Command, op: Value) -> Result<Value> {
    let mut child = cli
        .arg("api")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    writeln!(
        child.stdin.take().unwrap(),
        "{}",
        json!({"v":1,"id":7,"request":op})
    )?;
    let output = child.wait_with_output()?;
    ensure!(output.status.success(), "JSON control client failed");
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(reply["id"], 7);
    Ok(reply)
}

#[test]
fn cancelling_a_claim_stops_its_model_catalog_query() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = control::project(root.path())?;
    let db = root.path().join("run.sqlite");
    let mut inbox = Inbox::open(&db)?;
    let task = inbox.enqueue("claude", "work")?;
    inbox.select_model(task.id, 1, Some("provider/model"))?;
    let cli = root.path().join("fixture");
    let entered = root.path().join("checking");
    fs::write(
        &cli,
        "#!/bin/sh\nif test \"$1\" = models; then touch \"$CHECKING\"; exec sleep 20; fi\ntouch \"$INFERENCE\"\n",
    )?;
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700))?;
    let worker = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .args(["work", "--agent", "claude", "--project"])
        .arg(repo)
        .env_remove("QIAO_MODEL_CATALOG")
        .env("QIAO_MAGPIE_BIN", &cli)
        .env("QIAO_CLAUDE_BIN", &cli)
        .env("CHECKING", &entered)
        .env("INFERENCE", root.path().join("inference"))
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !entered.is_file() {
        ensure!(
            Instant::now() < deadline,
            "worker did not start its model query"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let cancelled = Instant::now();
    inbox.cancel_run()?;
    let result = worker.wait_with_output()?;
    assert!(cancelled.elapsed() < Duration::from_secs(4));
    assert!(String::from_utf8_lossy(&result.stderr).contains("run cancelled"));
    assert!(!root.path().join("inference").exists());
    Ok(())
}

#[test]
fn retry_changes_one_native_model_and_integrates_the_original_success() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = control::project(root.path())?;
    let db = root.path().join("run.sqlite");
    let catalog = root.path().join("models.json");
    fs::write(
        &catalog,
        r#"{"claude":["limited","available","revision"],"codex":["code-model"]}"#,
    )?;
    let worker = root.path().join("native");
    fs::write(
        &worker,
        r#"#!/bin/sh
set -eu
role=$1
if test "$role" = mcp; then echo '[]'; exit 0; fi
while test "$1" != --model; do shift; done
model=$2
cat >/dev/null
case "$role/$model" in
    exec/code-model) echo "$model" >> "$CALLS.codex"; echo backend > code
        echo '{"type":"item.completed","item":{"type":"agent_message","text":"Implemented code"}}'
        echo '{"type":"turn.completed","usage":{"input_tokens":20,"cached_input_tokens":8,"output_tokens":5}}' ;;
    -p/limited) echo "$model" >> "$CALLS.claude"
        echo '{"type":"result","subtype":"error_during_execution","is_error":true,"usage":{"input_tokens":1,"cache_read_input_tokens":2,"cache_creation_input_tokens":0,"output_tokens":0}}'
        echo "HTTP 402" >&2; exit 1 ;;
    -p/available|-p/revision) echo "$model" >> "$CALLS.claude"; echo frontend > body
        if test "$model" = revision; then echo reviewed > review-marker; fi
        echo '{"type":"result","subtype":"success","is_error":false,"result":"Implemented body","usage":{"input_tokens":5,"cache_read_input_tokens":3,"cache_creation_input_tokens":1,"output_tokens":4}}' ;;
    *) exit 17 ;;
esac
"#,
    )?;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
    let cli = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
        cmd.arg("--db")
            .arg(&db)
            .env("CALLS", root.path().join("calls"))
            .env("QIAO_CLAUDE_BIN", &worker)
            .env("QIAO_CODEX_BIN", &worker)
            .env("QIAO_MODEL_CATALOG", &catalog)
            .env_remove("QIAO_MAGPIE_BIN");
        cmd
    };
    let request = |op| control::request(&db, op);
    let template = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mcp-dispatch.json");
    let ids = request(
        json!({"op":"submit","pipeline":serde_json::from_slice::<Value>(&fs::read(template)?)?,
                             "project":repo,"request":"Deliver both parts"}),
    )?;
    assert_eq!(
        request(json!({"op":"model_policy"}))?["require_choice"],
        false
    );
    assert_eq!(
        request(json!({"op":"set_model_policy","require_choice":true}))?["require_choice"],
        true
    );
    let mut inbox = Inbox::open(&db)?;
    let planner = inbox.claim("agy")?.unwrap();
    let plan = json!({"summary":"Two parts", "tasks":[
        {"agent":"codex","instruction":"Implement code"},
        {"agent":"claude","instruction":"Implement body"}
    ]});
    inbox.finish(planner.id, &planner.token.unwrap(), &plan.to_string())?;
    let tasks = inbox.list()?;
    let task = |role: &str| tasks.iter().find(|t| t.agent == role).unwrap().id;
    let (codex, claude) = (task("codex"), task("claude"));
    let policy = || request(json!({"op":"model_policy"}));
    assert_eq!(policy()?["awaiting"].as_array().unwrap().len(), 2);

    let opts = api(cli(), json!({"op":"models","agent":"claude"}))?;
    assert_eq!(
        opts["result"]["models"],
        json!(["limited", "available", "revision"])
    );
    let opts = cli().args(["models", "codex"]).output()?;
    assert!(opts.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&opts.stdout)?["models"],
        json!(["code-model"])
    );
    let select = |task, model| {
        api(
            cli(),
            json!({"op":"select_model","task":task,"expected_attempt":1,"model":model}),
        )
    };
    let snapshot = || request(json!({"op":"snapshot"}));
    let pristine = snapshot()?;
    assert!(select(claude, "code-model")?.get("error").is_some());
    assert_eq!(snapshot()?, pristine);
    assert!(select(claude, "limited")?.get("result").is_some());
    assert!(select(codex, "code-model")?.get("result").is_some());
    assert_eq!(policy()?["awaiting"], json!([]));

    let drive = |wait: &str| {
        let mut cmd = cli();
        cmd.arg("drive").args(["--wait", wait]).arg("--project").arg(&repo)
        .arg("--work-dir").arg(root.path().join("trees"))
        .args(["--","/bin/sh","-c",
               r#"test "$(cat code)" = backend && test "$(cat body)" = frontend && echo combined-ok"#]);
        cmd
    };
    let failed = drive("0").output()?;
    assert_eq!(
        failed.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&failed.stderr)
    );
    let attempts = |task| request(json!({"op":"attempts","task":task}));
    let good = attempts(codex)?;
    let codex_review = request(json!({"op":"review","task":codex}))?;
    assert_eq!(good.as_array().unwrap().len(), 1);
    assert_eq!(good[0]["requested_model"], "code-model");
    let bad = attempts(claude)?;
    assert_eq!(bad[0]["status"], "failed");
    assert_eq!(bad[0]["requested_model"], "limited");
    assert_eq!(inbox.get(ids["test"].as_i64().unwrap())?.status, "blocked");
    assert_eq!(
        inbox.get(ids["report"].as_i64().unwrap())?.status,
        "blocked"
    );
    let previous = snapshot()?;
    let retry = |expected, model| {
        cli()
            .args([
                "retry",
                &claude.to_string(),
                "--expected-attempt",
                expected,
                "--model",
                model,
            ])
            .output()
    };
    assert!(!retry("2", "available")?.status.success());
    assert!(
        api(
            cli(),
            json!({"op":"retry","task":claude,"expected_attempt":1,"model":"code-model"})
        )?
        .get("error")
        .is_some()
    );
    assert_eq!(snapshot()?, previous);
    assert_eq!(attempts(claude)?, bad);

    let requeued = retry("1", "available")?;
    assert!(
        requeued.status.success(),
        "{}",
        String::from_utf8_lossy(&requeued.stderr)
    );
    let resumed = drive("0").output()?;
    assert_eq!(
        resumed.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert_eq!(attempts(codex)?, good);
    assert_eq!(request(json!({"op":"review","task":codex}))?, codex_review);
    let recovered = attempts(claude)?;
    assert_eq!(recovered.as_array().unwrap().len(), 2);
    assert_eq!(recovered[0], bad[0]);
    assert_eq!(recovered[1]["requested_model"], "available");
    assert_eq!(recovered[1]["status"], "completed");
    assert_eq!(recovered[0]["usage"]["output_tokens"], 0);
    assert_eq!(recovered[1]["usage"]["input_tokens"], 9);
    let usage = request(json!({"op":"usage"}))?;
    let agents = usage["agents"].as_array().unwrap();
    let totals = |role| agents.iter().find(|a| a["agent"] == role).unwrap();
    assert_eq!(totals("codex")["reported_attempts"], 1);
    assert_eq!(totals("codex")["tokens"]["input_tokens"], 20);
    assert_eq!(totals("claude")["reported_attempts"], 2);
    assert_eq!(totals("claude")["tokens"]["input_tokens"], 12);
    assert_eq!(totals("claude")["tokens"]["output_tokens"], 4);
    assert_eq!(
        fs::read_to_string(root.path().join("calls.codex"))?,
        "code-model\n"
    );
    assert_eq!(
        fs::read_to_string(root.path().join("calls.claude"))?,
        "limited\navailable\n"
    );
    let review = request(json!({"op":"review","task":ids["test"]}))?;
    assert!(
        review["check_log"]
            .as_str()
            .unwrap()
            .contains("combined-ok\n")
    );
    let before_revision = snapshot()?;
    for (expected, model) in [(1, "revision"), (2, "code-model")] {
        let invalid = json!({"op":"revise","task":claude,"expected_attempt":expected,
                             "feedback":"add review marker","model":model});
        assert!(api(cli(), invalid)?.get("error").is_some());
    }
    assert_eq!(snapshot()?, before_revision);
    assert_eq!(attempts(claude)?, recovered);

    // The report is waiting for an external host while the driver watches for new work.
    let mut active = drive("5").stdout(Stdio::null()).spawn()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while request(json!({"op":"driver"}))?["state"] != "running" {
        ensure!(
            Instant::now() < deadline && active.try_wait()?.is_none(),
            "driver did not start"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let revised = cli()
        .args([
            "revise",
            &claude.to_string(),
            "--expected-attempt",
            "2",
            "--model",
            "revision",
            "add review marker",
        ])
        .output()?;
    ensure!(
        revised.status.success(),
        "{}",
        String::from_utf8_lossy(&revised.stderr)
    );
    let report = loop {
        if let Some(report) = inbox.claim("agy")? {
            break report;
        }
        ensure!(
            Instant::now() < deadline && active.try_wait()?.is_none(),
            "revision did not finish"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    let reviewed = request(json!({"op":"review","task":ids["test"]}))?;
    let commit = reviewed["commit"].as_str().unwrap();
    assert_ne!(review["commit"], reviewed["commit"]);
    assert_eq!(attempts(claude)?[2]["requested_model"], "revision");
    assert_eq!(
        fs::read_to_string(root.path().join("calls.claude"))?,
        "limited\navailable\nrevision\n"
    );
    assert_eq!(attempts(codex)?, good);
    assert_eq!(report.id, ids["report"].as_i64().unwrap());
    assert!(report.instruction.contains(commit));
    inbox.finish(report.id, &report.token.unwrap(), "Both changes passed")?;
    assert!(active.wait()?.success());
    assert_eq!(snapshot()?["status"], "completed");
    let ready = request(json!({"op":"review","task":ids["test"]}))?;
    assert_eq!(ready["commit"], commit);
    request(
        json!({"op":"approve","project":repo,"task":ids["test"],"expect":ready["commit"],
                  "review_revision":ready["review_revision"]}),
    )?;
    assert_eq!(fs::read_to_string(repo.join("code"))?, "backend\n");
    assert_eq!(fs::read_to_string(repo.join("body"))?, "frontend\n");
    Ok(())
}

#[test]
fn reasoning_effort_flows_through_node_cli_api_retry_revise_and_env_fallback() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = control::project(root.path())?;
    let db = root.path().join("effort.sqlite");
    let catalog = root.path().join("models.json");
    fs::write(&catalog, r#"{"codex":["gpt-6.2-astra"]}"#)?;
    let worker = root.path().join("codex-mock");
    fs::write(
        &worker,
        r#"#!/bin/sh
set -eu
if test "$1" = mcp; then echo '[]'; exit 0; fi
model=default
effort=default
while test $# -gt 0; do
    case "$1" in
        --model) model="$2"; shift 2 ;;
        -c)
            case "$2" in
                model_reasoning_effort=*)
                    effort="${2#model_reasoning_effort=}"
                    effort="${effort#\"}"
                    effort="${effort%\"}"
                    ;;
            esac
            shift 2 ;;
        *) shift ;;
    esac
done
cat >/dev/null
printf '%s/%s\n' "$model" "$effort" >> "$EFFORT_LOG"
if test "$effort" = max; then
    echo "simulated failure on max" >&2
    exit 1
fi
printf '%s/%s\n' "$model" "$effort" > output.txt
echo '{"type":"item.completed","item":{"type":"agent_message","text":"done"}}'
echo '{"type":"turn.completed","usage":{"input_tokens":5,"cached_input_tokens":0,"output_tokens":3}}'
"#,
    )?;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
    let log = root.path().join("effort.log");
    let cli = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
        cmd.arg("--db")
            .arg(&db)
            .env("EFFORT_LOG", &log)
            .env("QIAO_CODEX_BIN", &worker)
            .env("QIAO_MODEL_CATALOG", &catalog)
            .env("QIAO_CODEX_REASONING_EFFORT", "ultra")
            .env_remove("QIAO_MAGPIE_BIN");
        cmd
    };

    // Submit pipeline where codex node declares node-level reasoning_effort = "high".
    let pipeline = json!({"nodes": [
        {"id":"code","agent":"codex","reasoning_effort":"high","instruction":"Implement feature"},
        {"id":"test","agent":"integrator","instruction":"Verify","needs":["code"]}
    ]});
    let ids = control::request(
        &db,
        json!({"op":"submit","pipeline":pipeline,"project":repo,"request":"Add feature"}),
    )?;
    let code_id = ids["code"].as_i64().unwrap();

    // Node-level effort is persisted on attempt 1.
    let a1 = control::request(&db, json!({"op":"attempts","task":code_id}))?;
    assert_eq!(a1[0]["requested_reasoning_effort"], "high");

    // Invalid effort via API is rejected without changing state.
    let bad = api(
        cli(),
        json!({"op":"select_model","task":code_id,"expected_attempt":1,"reasoning_effort":"bogus"}),
    )?;
    assert!(bad.get("error").is_some());

    // CLI select-model overrides both model and effort: gpt-6.2-astra + max.
    let selected = cli()
        .args([
            "select-model",
            &code_id.to_string(),
            "--expected-attempt",
            "1",
            "--model",
            "gpt-6.2-astra",
            "--effort",
            "max",
        ])
        .output()?;
    ensure!(
        selected.status.success(),
        "{}",
        String::from_utf8_lossy(&selected.stderr)
    );

    let drive = || {
        let mut cmd = cli();
        cmd.arg("drive")
            .args(["--wait", "0"])
            .arg("--project")
            .arg(&repo)
            .arg("--work-dir")
            .arg(root.path().join("trees"))
            .args(["--", "/bin/sh", "-c", "test -f output.txt"]);
        cmd
    };

    // Attempt 1 runs with gpt-6.2-astra + max (mock fails on max to test retry).
    assert_eq!(drive().output()?.status.code(), Some(1));
    assert_eq!(fs::read_to_string(&log)?, "gpt-6.2-astra/max\n");

    // Attempt 2 via CLI retry --effort medium.
    let retried = cli()
        .args([
            "retry",
            &code_id.to_string(),
            "--expected-attempt",
            "1",
            "--effort",
            "medium",
        ])
        .output()?;
    ensure!(
        retried.status.success(),
        "{}",
        String::from_utf8_lossy(&retried.stderr)
    );
    assert!(drive().output()?.status.success());
    assert_eq!(
        fs::read_to_string(&log)?,
        "gpt-6.2-astra/max\ngpt-6.2-astra/medium\n"
    );

    // Attempt 3 via API revise with reasoning_effort = "xhigh".
    let revised = api(
        cli(),
        json!({
            "op":"revise",
            "task":code_id,
            "expected_attempt":2,
            "feedback":"tighten logic",
            "reasoning_effort":"xhigh"
        }),
    )?;
    assert!(revised.get("result").is_some(), "{revised}");
    assert!(drive().output()?.status.success());
    assert_eq!(
        fs::read_to_string(&log)?,
        "gpt-6.2-astra/max\ngpt-6.2-astra/medium\ngpt-6.2-astra/xhigh\n"
    );

    // Attempt 4 via CLI revise --default-effort clears override even though QIAO_CODEX_REASONING_EFFORT=ultra is set.
    let cleared = cli()
        .args([
            "revise",
            &code_id.to_string(),
            "--expected-attempt",
            "3",
            "--default-effort",
            "use native default",
        ])
        .output()?;
    ensure!(
        cleared.status.success(),
        "{}",
        String::from_utf8_lossy(&cleared.stderr)
    );
    assert!(drive().output()?.status.success());
    assert_eq!(
        fs::read_to_string(&log)?,
        "gpt-6.2-astra/max\ngpt-6.2-astra/medium\ngpt-6.2-astra/xhigh\ngpt-6.2-astra/default\n"
    );

    // Second run with NO node/attempt effort verifies QIAO_CODEX_REASONING_EFFORT=ultra passes through
    // detached background `start` -> `__drive-service` -> `__run-attempt` (`WorkerSettings`).
    let db2 = root.path().join("env-fallback.sqlite");
    let log2 = root.path().join("env-fallback.log");
    let mut cli2 = Command::new(env!("CARGO_BIN_EXE_qiao"));
    cli2.arg("--db")
        .arg(&db2)
        .env("EFFORT_LOG", &log2)
        .env("QIAO_CODEX_BIN", &worker)
        .env("QIAO_MODEL_CATALOG", &catalog)
        .env("QIAO_CODEX_REASONING_EFFORT", "ultra")
        .env_remove("QIAO_MAGPIE_BIN");
    let plain_pipeline = json!({"nodes": [
        {"id":"code","agent":"codex","instruction":"Run with env fallback"}
    ]});
    control::request(
        &db2,
        json!({"op":"submit","pipeline":plain_pipeline,"project":repo,"request":"Env fallback"}),
    )?;
    let started = cli2
        .args(["start", "--project"])
        .arg(&repo)
        .arg("--work-dir")
        .arg(root.path().join("trees2"))
        .output()?;
    ensure!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let snap = control::request(&db2, json!({"op":"snapshot"}))?;
        if snap["status"] == "completed" {
            break;
        }
        ensure!(
            Instant::now() < deadline && snap["status"] != "failed",
            "env fallback run did not complete cleanly: {snap}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(fs::read_to_string(&log2)?, "default/ultra\n");
    Ok(())
}

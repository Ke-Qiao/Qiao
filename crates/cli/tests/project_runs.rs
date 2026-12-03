#[path = "support/control.rs"]
mod control;
#[path = "support/mcp.rs"]
mod mcp;

use anyhow::{Result, ensure};
use qiao_core::{
    Inbox,
    activity::{ActivityKind, Observation, TokenUsage},
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
};

fn overview(project: Option<&Path>, library: &Path) -> Result<Value> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
    cmd.arg("project-runs").arg("--library").arg(library);
    if let Some(project) = project {
        cmd.arg("--project").arg(project);
    }
    let output = cmd.output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn project_runs_filters_the_library_and_samples_real_mcp_connections() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let project = control::project(temp.path())?;
    let other_project = control::project(other.path())?;
    let root = temp.path().canonicalize()?.join("Runs");
    let first = root.join("a/desktop.sqlite");
    let second = root.join("0-old.sqlite3");
    let submit = |db: &Path, repo: &Path| {
        control::request(
            db,
            json!({
                "op":"submit","project":repo,"request":format!("Inspect API_KEY=hidden-value\n{}", "项目".repeat(100)),
                "pipeline":{"nodes":[{"id":"plan","agent":"agy","instruction":"private plan"},
                                     {"id":"code","agent":"codex","instruction":"private code"}]}
            }),
        )
    };
    let ids = submit(&first, &project)?;
    submit(&second, &project)?;
    submit(&root.join("other.db"), &other_project)?;
    control::request(&second, json!({"op":"cancel"}))?;
    let mut agy = mcp::Host::start(&first);
    agy.initialize("private client name");
    let plan = agy.call("claim_task", json!({}))?["task"].clone();
    assert_eq!(plan["id"], ids["plan"]);
    let mut db = Inbox::open(&first)?;
    let code = db.claim("codex")?.unwrap();
    let receipt = code.token.unwrap();
    db.record_activity(
        code.id,
        &receipt,
        &Observation {
            kind: ActivityKind::TurnCompleted,
            tool_name: None,
            detail: None,
            usage: Some(TokenUsage {
                output_tokens: Some(6),
                ..Default::default()
            }),
        },
    )?;
    db.finish(code.id, &receipt, "private output")?;

    fs::write(root.join("broken.db"), b"invalid SQLite")?;
    fs::set_permissions(root.join("broken.db"), fs::Permissions::from_mode(0o600))?;
    Inbox::open(&root.join("unbound.sqlite"))?.enqueue("agy", "private standalone")?;
    symlink(&second, root.join("alias.sqlite"))?;
    // A link to an entire external directory and a worktree below the library must remain outside the search.
    let outside = other.path().join("external");
    submit(&outside.join("external.sqlite"), &project)?;
    symlink(&outside, root.join("linked-run"))?;
    let work = root.join("worktree");
    submit(&work.join("hidden.db"), &project)?;
    fs::write(work.join(".git"), "gitdir: elsewhere")?;
    submit(&root.join("a/deeper/hidden.db"), &project)?;
    let missing = root.join("new-library");
    assert!(overview(Some(&project), &missing).is_err());
    assert!(!missing.exists());

    fs::create_dir(project.join("subdir"))?;
    let view = overview(Some(&project.join("subdir")), &root)?;
    assert_eq!(view["project"], json!(project.canonicalize()?));
    assert_eq!(view["skipped"], 2);
    assert_eq!(view["other_projects"], 1);
    assert_eq!(view["unbound"], 1);
    assert_eq!(view["truncated"], false);
    let ipc = control::request(
        &root.join("unused.db"),
        json!({"op":"project_runs","project":project,"library":root}),
    )?;
    assert_eq!(ipc, view);
    assert!(!root.join("unused.db").exists());
    let runs = view["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    for run in runs {
        assert_eq!(run["project"], view["project"]);
        assert!(run["created_at"].as_str().unwrap().ends_with('Z'));
        assert_eq!(run["approved"], false);
        let summary = run["request_summary"].as_str().unwrap();
        assert!(summary.starts_with("Inspect ") && summary.ends_with('…'));
        assert_eq!(summary.chars().count(), 160);
    }
    assert!(runs[0]["latest_activity"].as_str() > runs[1]["latest_activity"].as_str());
    assert_eq!(runs[0]["database"], json!(first));
    assert_eq!(runs[1]["database"], json!(second));
    assert_eq!(
        runs[0]["base"],
        control::request(&first, json!({"op":"snapshot"}))?["project"]["base"]
    );
    assert_eq!(runs[0]["task_counts"], json!({"claimed":1,"completed":1}));
    assert_eq!(runs[0]["status"], "running");
    assert_eq!(runs[0]["driver_state"], "idle");
    assert_eq!(runs[0]["live_sessions"], 1);
    assert_eq!(runs[0]["usage"]["agents"][0]["tokens"]["output_tokens"], 6);
    assert_eq!(runs[1]["status"], "cancelled");
    assert_eq!(runs[1]["live_sessions"], 0);
    assert_eq!(runs[1]["usage"]["agents"][0]["reported_attempts"], 0);
    let rendered = view.to_string();
    for secret in [
        "hidden-value",
        "private plan",
        "private code",
        "private output",
        "private client name",
        plan["token"].as_str().unwrap(),
        &receipt,
    ] {
        assert!(!rendered.contains(secret));
    }
    agy.close();
    assert_eq!(
        overview(Some(&project), &root)?["runs"][0]["live_sessions"],
        0
    );
    // Polling an idle run does not allocate a background directory.
    assert!(!first.with_file_name("desktop.sqlite.driver").exists());
    Ok(())
}

#[test]
fn library_wide_cli_and_api_list_bound_and_unbound_runs() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let project = control::project(temp.path())?.canonicalize()?;
    let other_project = control::project(other.path())?.canonicalize()?;
    let library = temp.path().canonicalize()?.join("Runs");
    let first = library.join("first/run.sqlite");
    let second = library.join("second/run.sqlite");
    for (db, repo) in [(&first, &project), (&second, &other_project)] {
        control::request(
            db,
            json!({
                "op":"submit", "project":repo, "request":"Run inspection",
                "pipeline":{"nodes":[{"id":"plan","agent":"agy","instruction":"private plan instruction"}]}
            }),
        )?;
    }
    // The recorded identity survives a project move. Discovery only needs the library.
    fs::rename(&other_project, other.path().join("moved"))?;
    let standalone = library.join("standalone.db");
    Inbox::open(&standalone)?.enqueue("agy", "private standalone task")?;
    let aliased = other.path().join("aliased.db");
    Inbox::open(&aliased)?;
    fs::hard_link(&aliased, library.join("alias.db"))?;
    symlink(&standalone, library.join("link.sqlite"))?;

    let view = overview(None, &library)?;
    let config = temp.path().join("config");
    fs::create_dir_all(config.join("qiao"))?;
    fs::write(config.join("qiao/config.toml"), "library = '../../Runs'\n")?;
    let default_library = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("project-runs")
        .current_dir(&library)
        .env("XDG_CONFIG_HOME", config)
        .output()?;
    assert!(default_library.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&default_library.stdout)?,
        view
    );

    let unused = library.join("unused.db");
    let ipc = control::request(&unused, json!({"op":"project_runs","library":library}))?;
    assert_eq!(ipc, view);
    assert!(!unused.exists());
    assert_eq!(view.get("project"), Some(&Value::Null));
    assert_eq!(view["library"], json!(library));
    assert_eq!(view["unbound"], 1);
    assert_eq!(view["other_projects"], 0);
    assert_eq!(view["skipped"], 2);
    assert_eq!(view["truncated"], false);
    let runs = view["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 3);
    for (db, expected) in [
        (first, Some(project)),
        (second, Some(other_project)),
        (standalone, None),
    ] {
        let row = runs.iter().find(|r| r["database"] == json!(db)).unwrap();
        assert_eq!(row.get("project"), Some(&json!(expected)));
        if expected.is_some() {
            assert!(row["base"].is_string());
            assert_eq!(row["branch"], "refs/heads/main");
        } else {
            assert_eq!(row.get("base"), Some(&Value::Null));
            assert_eq!(row.get("branch"), Some(&Value::Null));
            assert_eq!(row["task_counts"], json!({"queued":1}));
        }
    }
    let rendered = view.to_string();
    assert!(!rendered.contains("private plan instruction"));
    assert!(!rendered.contains("private standalone task"));
    Ok(())
}

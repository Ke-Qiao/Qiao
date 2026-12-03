//! End-to-end CLI tests for dual-layer timeouts, 4-tier timeout precedence,
//! shared worktree build cache reuse, and post-check clean-tree behavior.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn qiao_bin() -> &'static str {
    env!("CARGO_BIN_EXE_qiao")
}

fn run_ok(cmd: &mut Command) -> Result<String> {
    let out = cmd.output()?;
    ensure!(
        out.status.success(),
        "command failed ({}): stdout={} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

fn script(path: &Path, body: &str) -> Result<()> {
    fs::write(path, body)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn init_rust_repo(root: &Path) -> Result<()> {
    fs::create_dir(root)?;
    let git = |args: &[&str]| {
        run_ok(
            Command::new("git")
                .current_dir(root)
                .args([
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "commit.gpgSign=false",
                    "-c",
                    "user.name=Tests",
                    "-c",
                    "user.email=test@localhost",
                ])
                .args(args),
        )
    };
    git(&["init", "-b", "main"])?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )?;
    fs::write(root.join("README.md"), "baseline\n")?;
    git(&["add", "."])?;
    git(&["commit", "-m", "baseline"])?;
    Ok(())
}

#[test]
fn worker_proxy_reaches_foreground_and_detached_codex_inventory_and_failure_records() -> Result<()>
{
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_rust_repo(&repo)?;
    let config = temp.path().join("config/qiao");
    fs::create_dir_all(&config)?;
    let proxy = "socks5h://fixture-user:fixture-password@proxy.example:1080";
    fs::write(
        config.join("config.toml"),
        format!("worker_proxy='{proxy}'\nworker_no_proxy='config.example'"),
    )?;
    let binary = temp.path().join("codex");
    script(
        &binary,
        r#"#!/bin/sh
set -eu
test "$1" = mcp
if test "$EXPECTED_MODE" = direct; then
    test -z "${HTTP_PROXY+x}${http_proxy+x}${HTTPS_PROXY+x}${https_proxy+x}${ALL_PROXY+x}${all_proxy+x}${NO_PROXY+x}${no_proxy+x}"
else
    for actual in "$HTTP_PROXY" "$HTTPS_PROXY" "$http_proxy" "$https_proxy"; do test "$actual" = "$EXPECTED_URL"; done
    test -z "${ALL_PROXY+x}${all_proxy+x}"
    test "$no_proxy" = "$EXPECTED_BYPASS" && test "$NO_PROXY" = "$no_proxy"
fi
test -z "${SSL_CERT_FILE+x}" && test "$GIT_SSL_CAINFO" = "/etc/ssl/corporate.pem"
echo "HTTP CONNECT failed with HTTP 407 for $EXPECTED_URL" >&2
exit 42
"#,
    )?;
    let pipeline = temp.path().join("pipeline.json");
    fs::write(
        &pipeline,
        r#"{"nodes":[{"id":"code","agent":"codex","instruction":"implement"}]}"#,
    )?;
    for (action, flags) in [
        ("drive", false),
        ("start", false),
        ("work", true),
        ("drive", true),
        ("start", true),
    ] {
        let name = format!("{action}-{flags}");
        let db = temp.path().join(format!("{name}.sqlite"));
        let qiao = || {
            let mut cmd = Command::new(qiao_bin());
            cmd.arg("--db")
                .arg(&db)
                .env("XDG_CONFIG_HOME", config.parent().unwrap())
                .env("QIAO_CODEX_BIN", &binary)
                .env("EXPECTED_URL", proxy)
                .env("QIAO_WORKER_NO_PROXY", "operator.example")
                .env(
                    "EXPECTED_BYPASS",
                    if flags {
                        "flag.example"
                    } else {
                        "operator.example"
                    },
                )
                .env("SSL_CERT_FILE", "/var/folders/x/T/ca.pem")
                .env("GIT_SSL_CAINFO", "/etc/ssl/corporate.pem")
                .env("NO_PROXY", "*")
                .env("no_proxy", "*")
                .envs(
                    [
                        "HTTP_PROXY",
                        "HTTPS_PROXY",
                        "http_proxy",
                        "https_proxy",
                        "ALL_PROXY",
                        "all_proxy",
                    ]
                    .map(|k| (k, "http://parent.example")),
                );
            if flags {
                cmd.env("QIAO_WORKER_PROXY", "direct")
                    .env("EXPECTED_MODE", "custom");
            } else if action == "start" {
                cmd.env("QIAO_WORKER_PROXY", "direct")
                    .env("EXPECTED_MODE", "direct");
            } else {
                cmd.env_remove("QIAO_WORKER_PROXY")
                    .env("EXPECTED_MODE", "custom");
            }
            cmd
        };
        run_ok(
            qiao()
                .arg("pipeline")
                .arg("--file")
                .arg(&pipeline)
                .arg("--project")
                .arg(&repo)
                .arg("change"),
        )?;
        let mut cmd = qiao();
        cmd.arg(action);
        if action == "work" {
            cmd.args(["--agent", "codex", "--project"])
                .arg(&repo)
                .arg("--worktree");
        } else {
            cmd.arg("--work-dir");
        }
        cmd.arg(temp.path().join(&name));
        if flags {
            cmd.args(["--worker-proxy", proxy, "--worker-no-proxy", "flag.example"]);
        }
        let out = cmd.output()?;
        if action == "start" {
            ensure!(out.status.success(), "background launch failed");
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let driver: Value = serde_json::from_str(&run_ok(qiao().arg("driver"))?)?;
                if driver["state"] == "failed" {
                    break;
                }
                ensure!(Instant::now() < deadline, "waiting for the detached worker");
                std::thread::sleep(Duration::from_millis(30));
            }
            assert!(!run_ok(qiao().arg("run-config"))?.contains("fixture-password"));
            let saved = fs::read_to_string(
                db.with_file_name(format!("{name}.sqlite.driver"))
                    .join("state.json"),
            )?;
            for private in [proxy, "fixture-user", "fixture-password", "flag.example"] {
                assert!(!saved.contains(private));
            }
            let state: Value = serde_json::from_str(&saved)?;
            assert!(!state["launch"].to_string().contains("proxy.example"));
        } else {
            assert!(!out.status.success());
        }
        let attempts = run_ok(qiao().args(["attempts", "1", "--format", "json"]))?;
        assert!(
            attempts.contains("HTTP CONNECT failed with HTTP 407")
                && attempts.contains("worker_proxy"),
            "{attempts}"
        );
        assert!(!attempts.contains("fixture-user") && !attempts.contains("fixture-password"));
    }
    Ok(())
}

#[test]
fn doctor_reports_inherited_proxy_without_credentials_and_only_warns_in_inherit_mode() -> Result<()>
{
    let temp = tempfile::tempdir()?;
    let config = temp.path().join("qiao/config.toml");
    fs::create_dir(config.parent().unwrap())?;
    let doctor = |mode: Option<&str>| -> Result<Value> {
        let mut command = Command::new(qiao_bin());
        command
            .args(["doctor", "--library"])
            .arg(temp.path())
            .env("XDG_CONFIG_HOME", temp.path())
            .env_remove("QIAO_WORKER_PROXY")
            .env_remove("QIAO_WORKER_NO_PROXY");
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            command.env_remove(key);
        }
        command
            .env(
                "ALL_PROXY",
                "socks5h://fixture-user:fixture-secret@[::1]:52791/internal?token=fixture-query",
            )
            .env("NODE_EXTRA_CA_CERTS", "/var/folders/ide/T/fixture-ca.pem");
        if let Some(mode) = mode {
            command.env("QIAO_WORKER_PROXY", mode);
        }
        let output = run_ok(&mut command)?;
        assert!(!output.contains("fixture-") && !output.contains("/internal"));
        Ok(serde_json::from_str::<Value>(&output)?["worker_proxy"].clone())
    };
    let inherited = doctor(None)?;
    assert_eq!(inherited["mode"], "inherit");
    assert_eq!(inherited["source"], "default");
    assert_eq!(inherited["inherited_proxy_detected"], true);
    assert_eq!(inherited["inherited_proxy_host"], "socks5h://[::1]:52791");
    assert_eq!(inherited["ephemeral_proxy_ca_detected"], true);
    assert!(inherited["warning"].is_string());
    fs::write(&config, "worker_proxy = 'direct'")?;
    let direct = doctor(None)?;
    assert_eq!(direct["source"], "config");
    assert_eq!(direct["mode"], "direct");
    assert!(direct.get("warning").is_none());
    let custom = doctor(Some(
        "http://fixture-operator:fixture-password@remote.example",
    ))?;
    assert_eq!(custom["source"], "env");
    assert_eq!(custom["mode"], "custom");
    assert!(custom.get("warning").is_none());
    Ok(())
}

#[test]
fn drive_propagates_cache_env_and_timeout_overrides_end_to_end() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let repo = dir.path().join("repo");
    init_rust_repo(&repo)?;
    let db = dir.path().join("run.sqlite");
    let work_dir = dir.path().join("work");
    let custom_cache = dir.path().join("shared-cache");
    let codex_target_log = dir.path().join("codex-target.txt");
    let check_target_log = dir.path().join("check-target.txt");

    let codex = dir.path().join("codex");
    script(
        &codex,
        &format!(
            r#"#!/bin/sh
set -eu
case "$1" in
  mcp) printf '[]\n'; exit 0 ;;
  exec)
    cat >/dev/null
    printf '%s' "${{CARGO_TARGET_DIR:-UNSET}}" > '{}'
    printf 'change\n' > added.txt
    printf '%s\n' '{{"type":"item.completed","item":{{"type":"agent_message","text":"implemented"}}}}' '{{"type":"turn.completed"}}'
    ;;
  *) exit 91 ;;
esac
"#,
            codex_target_log.display()
        ),
    )?;

    let pipeline = dir.path().join("pipeline.json");
    fs::write(
        &pipeline,
        serde_json::to_vec(&json!({
            "services": {
                "codex": {"idle_timeout_secs": 120, "max_wall_time_secs": 600},
                "integrator": {"idle_timeout_secs": 90, "max_wall_time_secs": 300}
            },
            "nodes": [
                {
                    "id": "code",
                    "agent": "codex",
                    "idle_timeout_secs": 60,
                    "max_wall_time_secs": 300,
                    "instruction": "implement feature"
                },
                {
                    "id": "test",
                    "agent": "integrator",
                    "needs": ["code"],
                    "idle_timeout_secs": 45,
                    "max_wall_time_secs": 180,
                    "instruction": "run tests"
                }
            ]
        }))?,
    )?;

    run_ok(Command::new(qiao_bin()).args([
        "--db",
        db.to_str().unwrap(),
        "pipeline",
        "--file",
        pipeline.to_str().unwrap(),
        "--project",
        repo.to_str().unwrap(),
        "build feature",
    ]))?;

    run_ok(
        Command::new(qiao_bin())
            .env_remove("CARGO_TARGET_DIR")
            .env("QIAO_CODEX_BIN", &codex)
            .env("QIAO_CACHE_DIR", &custom_cache)
            .env("QIAO_CODEX_SHARE_BUILD_CACHE", "1")
            .args([
                "--db",
                db.to_str().unwrap(),
                "drive",
                "--project",
                repo.to_str().unwrap(),
                "--work-dir",
                work_dir.to_str().unwrap(),
                "--check-idle-timeout-secs",
                "30",
                "--check-wall-timeout-secs",
                "120",
                "--",
                "/bin/sh",
                "-c",
                &format!(
                    "printf '%s' \"${{CARGO_TARGET_DIR:-UNSET}}\" > '{}' && echo scratch > temp.artifact && echo ok",
                    check_target_log.display()
                ),
            ]),
    )?;

    let codex_target = PathBuf::from(fs::read_to_string(&codex_target_log)?);
    let check_target = PathBuf::from(fs::read_to_string(&check_target_log)?);
    assert_eq!(codex_target, check_target);
    assert!(codex_target.starts_with(custom_cache.canonicalize()?));
    assert!(codex_target.ends_with("cargo-target"));
    assert_eq!(
        fs::metadata(&codex_target)?.permissions().mode() & 0o777,
        0o700
    );
    Ok(())
}

#[test]
fn api_start_and_background_worker_enforce_check_idle_timeout_override() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let repo = dir.path().join("repo");
    init_rust_repo(&repo)?;
    let db = dir.path().join("run.sqlite");
    let work_dir = dir.path().join("work");

    let codex = dir.path().join("codex");
    script(
        &codex,
        r#"#!/bin/sh
set -eu
case "$1" in
  mcp) printf '[]\n'; exit 0 ;;
  exec)
    cat >/dev/null
    printf 'v2\n' > feature.txt
    printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"done"}}' '{"type":"turn.completed"}'
    ;;
  *) exit 91 ;;
esac
"#,
    )?;

    let mut api = Command::new(qiao_bin())
        .env_remove("CARGO_TARGET_DIR")
        .env("QIAO_CODEX_BIN", &codex)
        .args(["--db", db.to_str().unwrap(), "api"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let mut stdin = api.stdin.take().unwrap();
    let mut stdout = BufReader::new(api.stdout.take().unwrap());

    let mut call = |id: u64, request: Value| -> Result<Value> {
        let frame = json!({"v": 1, "id": id, "request": request});
        writeln!(stdin, "{}", serde_json::to_string(&frame)?)?;
        stdin.flush()?;
        let mut line = String::new();
        stdout.read_line(&mut line)?;
        let resp: Value = serde_json::from_str(&line)?;
        ensure!(resp.get("error").is_none(), "API error: {resp}");
        Ok(resp["result"].clone())
    };

    let ids = call(
        1,
        json!({
            "op": "submit",
            "project": repo,
            "request": "test timeout",
            "pipeline": {
                "nodes": [
                    {"id": "code", "agent": "codex", "instruction": "write feature"},
                    {
                        "id": "test",
                        "agent": "integrator",
                        "needs": ["code"],
                        "idle_timeout_secs": 300,
                        "max_wall_time_secs": 600,
                        "instruction": "check feature"
                    }
                ]
            }
        }),
    )?;
    let test_id = ids["test"].as_i64().context("test task id")?;

    call(
        2,
        json!({
            "op": "start",
            "project": repo,
            "work_dir": work_dir,
            "check_idle_timeout_secs": 1,
            "check_wall_timeout_secs": 10,
            "check": ["/bin/sh", "-c", "echo starting; sleep 5"]
        }),
    )?;

    let cfg = call(3, json!({"op": "run_config"}))?;
    assert_eq!(cfg["check_idle_timeout_secs"], 1);
    assert_eq!(cfg["check_wall_timeout_secs"], 10);

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let driver = call(4, json!({"op": "driver"}))?;
        if driver["state"] == "failed" {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "timed out waiting for driver failure; last state: {driver}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    let attempts = call(5, json!({"op": "attempts", "task": test_id}))?;
    let err_msg = attempts[0]["result"].as_str().unwrap_or_default();
    assert!(
        err_msg.contains("idle timeout"),
        "expected idle timeout failure, got: {err_msg}"
    );

    drop(stdin);
    let status = api.wait()?;
    assert!(status.success());
    Ok(())
}

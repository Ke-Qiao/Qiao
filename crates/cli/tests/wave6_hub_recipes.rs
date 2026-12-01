//! These tests use the production HTTP parser, TLS handshake, worker and durable registry.
//! A socket pair carries the same bytes in sandboxes which prohibit listening on TCP ports.
use anyhow::{Context, Result, ensure};
use qiao::{
    hub,
    network::{self, Endpoint},
    worker,
};
use qiao_core::{
    Inbox,
    export::ExportPolicy,
    hub_store::HubStore,
    pipeline::Pipeline,
    quarantine::{
        FileModes, OverlayEntry, Tree, verify_quarantined_bundle, verify_three_tree_overlay,
    },
};
use qiao_protocol::{
    crypto::{hex_encode, hmac_sha256, sha256_hex},
    hub::{
        Capabilities, CheckBinding, CheckReceipt, HubNode, select_best_node, verify_check_receipt,
    },
    lineage::ContainmentLevel,
    placement::{Placement, RedispatchPolicy, TargetArch, TargetOs, WorkerPoolPolicy},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixStream,
    },
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};
use tempfile::tempdir;

const BIN: &str = env!("CARGO_BIN_EXE_qiao");
fn cmd(args: &[&str]) -> Result<Value> {
    let out = Command::new(BIN).args(args).output()?;
    ensure!(
        out.status.success(),
        "qiao failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}
fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}
fn ipc(db: &Path, op: Value) -> Result<Value> {
    let mut child = Command::new(BIN)
        .env("QIAO_CODEX_BIN", BIN)
        .args(["--db", path(db), "api"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    writeln!(
        child.stdin.take().unwrap(),
        "{}",
        json!({"v":1,"id":12,"request":op})
    )?;
    let frame: Value = serde_json::from_slice(&child.wait_with_output()?.stdout)?;
    ensure!(
        frame.get("error").is_none(),
        "IPC error: {}",
        frame["error"]
    );
    Ok(frame["result"].clone())
}
fn wire(dir: &Path, ep: &Endpoint, url: &str, token: &str, body: &Value) -> Result<Value> {
    let (server, client) = UnixStream::pair()?;
    for s in [&server, &client] {
        s.set_read_timeout(Some(Duration::from_secs(4)))?;
        s.set_write_timeout(Some(Duration::from_secs(4)))?;
    }
    thread::scope(|s| {
        let handler = s.spawn(|| hub::serve_connection(dir, server));
        let result = network::exchange_on(client, ep, url, token, body);
        let served = handler.join().unwrap();
        if result.is_ok() {
            served?;
        }
        result
    })
}
fn caps() -> Capabilities {
    Capabilities {
        os: TargetOs::Linux,
        arch: TargetArch::X86_64,
        labels: BTreeSet::from(["gpu=cuda".into()]),
        tools: BTreeSet::from(["codex".into()]),
        max_concurrency: 1,
    }
}

#[test]
fn hub_registry_opens_through_a_symlinked_parent() -> Result<()> {
    let tmp = tempdir()?;
    let real = tmp.path().join("private");
    let alias = tmp.path().join("var");
    fs::create_dir(&real)?;
    symlink(&real, &alias)?;
    let state = alias.join("hub");
    assert!(HubStore::open_read_only(&state)?.is_none());
    assert!(HubStore::existing(&state).is_err());
    assert!(!state.exists());

    let (token, _) = HubStore::open(&state)?.enroll(300, 1000)?;
    let (id, _) = HubStore::existing(&state)?.pair(&token, "worker", &caps(), 1000)?;
    let view = HubStore::open_read_only(&state)?.context("expected the registry")?;
    assert_eq!(view.nodes(1000)?[0].node_id, id);
    let direct = tmp.path().join("registry");
    symlink(real.join("hub"), &direct)?;
    assert_eq!(HubStore::open(&direct)?.nodes(1000)?[0].node_id, id);
    assert_eq!(HubStore::existing(&direct)?.nodes(1000)?[0].node_id, id);
    assert_eq!(HubStore::inspect(&direct, 1000)?[0].node_id, id);
    Ok(())
}

#[test]
fn hub_registry_requires_a_private_regular_file_for_every_open() -> Result<()> {
    let tmp = tempdir()?;
    let state = tmp.path().join("hub");
    let db = state.join("hub.sqlite");
    let saved = tmp.path().join("saved.sqlite");
    HubStore::open(&state)?;
    assert_eq!(db.symlink_metadata()?.permissions().mode() & 0o7777, 0o600);
    let reject = || {
        assert!(HubStore::open(&state).is_err());
        assert!(HubStore::existing(&state).is_err());
        assert!(HubStore::open_read_only(&state).is_err());
    };
    for mode in [0o400, 0o644, 0o700] {
        fs::set_permissions(&db, fs::Permissions::from_mode(mode))?;
        reject();
    }
    fs::set_permissions(&db, fs::Permissions::from_mode(0o600))?;
    fs::rename(&db, &saved)?;
    assert!(HubStore::open_read_only(&state)?.is_none());
    assert!(!db.exists());
    symlink(&saved, &db)?;
    reject();
    fs::remove_file(&saved)?;
    reject();
    assert!(!saved.exists());
    fs::remove_file(&db)?;
    fs::create_dir(&db)?;
    reject();
    fs::remove_dir(&db)?;
    fs::write(&db, [])?;
    fs::set_permissions(&db, fs::Permissions::from_mode(0o600))?;
    assert!(HubStore::open_read_only(&state)?.is_none());
    assert_eq!(db.metadata()?.len(), 0);
    Ok(())
}

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn pairing_pins_node_bound_principals_and_cross_run_capacity() -> Result<()> {
    let tmp = tempdir()?;
    let (state, worker_dir) = (tmp.path().join("hub"), tmp.path().join("worker"));
    let h = path(&state);
    let init = cmd(&["hub", "init", "--state-dir", h])?;
    assert_eq!(init, cmd(&["hub", "init", "--state-dir", h])?);
    assert!(qiao_protocol::hub::valid_pin(init["pin"].as_str().unwrap()));
    let listen = match TcpListener::bind("127.0.0.1:0") {
        Ok(probe) => {
            drop(probe);
            let mut server = Server(
                Command::new(BIN)
                    .args(["hub", "start", "--state-dir", h, "--bind", "127.0.0.1:0"])
                    .stdout(Stdio::piped())
                    .spawn()?,
            );
            let mut line = String::new();
            BufReader::new(server.0.stdout.take().unwrap()).read_line(&mut line)?;
            let ready: Value = serde_json::from_str(&line)?;
            assert_eq!(ready["pin"], init["pin"]);
            Some(server)
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => None,
        Err(e) => return Err(e.into()),
    };
    let exchange = |ep: &Endpoint, url: &str, t: &str, b: &Value| {
        if listen.is_some() {
            network::exchange(ep, url, t, b)
        } else {
            wire(&state, ep, url, t, b)
        }
    };
    let enrollment = ipc(
        &tmp.path().join("unused"),
        json!({"op":"hub_enroll","state_dir":state}),
    )?;
    let uri = enrollment["pairing_uri"].as_str().unwrap();
    let wrong = uri.replace(
        init["pin"].as_str().unwrap(),
        &format!("sha256:{}", "0".repeat(64)),
    );
    let pair = |dir: &Path, uri: &str| {
        worker::pair_with(
            dir,
            uri,
            "test worker",
            BTreeSet::from(["gpu=cuda".into()]),
            1,
            exchange,
        )
    };
    assert!(format!("{:#}", pair(&worker_dir, &wrong).unwrap_err()).contains("pin mismatch"));
    assert!(!worker_dir.join("worker.json").exists());
    let paired = if listen.is_some() {
        cmd(&[
            "worker",
            "pair",
            uri,
            "--state-dir",
            path(&worker_dir),
            "--name",
            "test worker",
            "--labels",
            "gpu=cuda",
        ])?
    } else {
        pair(&worker_dir, uri)?
    };
    assert!(paired.get("bearer").is_none());
    assert!(pair(&tmp.path().join("other"), uri).is_err());
    assert_eq!(fs::metadata(&state)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(
        fs::metadata(state.join("hub.sqlite"))?.permissions().mode() & 0o777,
        0o600
    );
    let credential = worker_dir.join("worker.json");
    assert_eq!(
        fs::metadata(&credential)?.permissions().mode() & 0o777,
        0o600
    );
    let stored: Value = serde_json::from_slice(&fs::read(credential)?)?;
    let ep: Endpoint = serde_json::from_value(stored["endpoint"].clone())?;
    let token = stored["bearer"].as_str().unwrap();
    assert!(token.starts_with("qnode_") && token.len() == 70);
    let hb = if listen.is_some() {
        cmd(&[
            "worker",
            "connect",
            "--once",
            "--state-dir",
            path(&worker_dir),
        ])?
    } else {
        worker::Session::load(&worker_dir, &[])?
            .heartbeat_with(exchange)?
            .0
    };
    assert_eq!(hb["node_id"], paired["node_id"]);
    let list = ipc(
        &tmp.path().join("unused"),
        json!({"op":"hub_nodes","state_dir":state}),
    )?;
    assert_eq!(list["nodes"][0]["online"], true);
    assert_eq!(list["nodes"][0]["max_concurrency"], 1);
    assert!(
        list["nodes"][0]["labels"]
            .as_array()
            .unwrap()
            .contains(&json!("gpu=cuda"))
    );
    assert!(!list.to_string().contains(token));
    assert_eq!(exchange(&ep, "/v1/nodes", token, &json!({}))?, list);
    assert!(
        exchange(
            &ep,
            "/v1/nodes",
            &format!("qnode_{}", "0".repeat(64)),
            &json!({})
        )
        .is_err()
    );
    for url in [
        "/v1/nodes/heartbeat",
        "/v1/slots/reserve",
        "/v1/slots/release",
        "/v1/receipts",
        "/v1/nodes",
    ] {
        let err = exchange(&ep, url, token, &json!({"node_id":"forged"})).unwrap_err();
        assert!(err.to_string().contains("403"), "{err}");
    }
    let reserve = |run| {
        exchange(
            &ep,
            "/v1/slots/reserve",
            token,
            &json!({"run_uuid":run,"task_id":1}),
        )
    };
    let (a, b) = thread::scope(|s| {
        let first = s.spawn(|| reserve("run-a"));
        let other = s.spawn(|| reserve("run-b"));
        (first.join().unwrap(), other.join().unwrap())
    });
    assert!(a.is_ok() ^ b.is_ok());
    let (run, slot) = if let Ok(slot) = a {
        ("run-a", slot)
    } else {
        ("run-b", b?)
    };
    assert_eq!(reserve(run)?, slot);
    let id = &slot["reservation_id"];
    let n = &list["nodes"][0];
    let level = match n["os"].as_str().unwrap() {
        "macos" => "strict_kernel_generation",
        "linux" => "best_effort_session",
        _ => "strict_job_object",
    };
    let check = json!({"candidate_commit_oid":"a".repeat(40),"review_revision":1,"exported_test_tree_oid":"b".repeat(40),
        "export_policy_digest":"c".repeat(64),"check_spec_digest":"d".repeat(64),"log_sha256":sha256_hex(b"ok"),
        "exit_code":0,"worker_node_id":paired["node_id"],"os":n["os"],"arch":n["arch"],"containment_level":level});
    let mut forged = check.clone();
    forged["worker_node_id"] = json!("another-worker");
    assert!(
        exchange(
            &ep,
            "/v1/receipts",
            token,
            &json!({"reservation_id":id,"receipt":forged})
        )
        .is_err()
    );
    exchange(
        &ep,
        "/v1/receipts",
        token,
        &json!({"reservation_id":id,"receipt":check}),
    )?;
    let reg = json!({"reservation_id":id,"bundle_digest":"a".repeat(64)});
    exchange(&ep, "/v1/receipts", token, &reg)?;
    let now = network::now_ms();
    assert_eq!(HubStore::inspect(&state, now)?[0].used, 1);
    exchange(
        &ep,
        "/v1/slots/release",
        token,
        &json!({"reservation_id":id}),
    )?;
    assert!(reserve(run).is_err());
    exchange(&ep, "/v1/receipts", token, &reg)?;
    assert!(reserve("run-c").is_ok());
    assert_eq!(HubStore::inspect(&state, now + 60_000)?[0].online, false);

    if init["transport"] == "tls" {
        let staged = cmd(&["hub", "init", "--state-dir", h, "--rotate-cert", "--stage"])?;
        assert_ne!(staged["pin"], staged["staged_pin"]);
        let new = cmd(&["hub", "enroll", "--state-dir", h])?;
        let rotating = tmp.path().join("rotating");
        pair(&rotating, new["pairing_uri"].as_str().unwrap())?;
        let switched = cmd(&["hub", "init", "--state-dir", h, "--rotate-cert"])?;
        assert_eq!(switched["pin"], staged["staged_pin"]);
        assert!(
            worker::Session::load(&worker_dir, &[])?
                .heartbeat_with(exchange)
                .is_err()
        );
        assert!(
            worker::Session::load(&rotating, &[])?
                .heartbeat_with(exchange)
                .is_ok()
        );
    }
    Ok(())
}

#[test]
fn loopback_identity_without_openssl_and_expiring_tokens() -> Result<()> {
    let tmp = tempdir()?;
    let state = tmp.path().join("hub");
    let output = Command::new(BIN)
        .args(["hub", "init", "--state-dir", path(&state)])
        .env("PATH", tmp.path().join("empty"))
        .output()?;
    ensure!(output.status.success(), "offline init failed");
    let init: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(init["transport"], "loopback_hmac");
    assert!(hub::enroll(Some(&state), 10, "192.0.2.1", Some(7443)).is_err());
    let enrollment = hub::enroll(Some(&state), 10, "127.0.0.1", Some(7443))?;
    let uri = enrollment["pairing_uri"].as_str().unwrap();
    let exchange = |ep: &Endpoint, url: &str, t: &str, b: &Value| wire(&state, ep, url, t, b);
    let worker = tmp.path().join("worker");
    let wrong = uri.replace(
        init["pin"].as_str().unwrap(),
        &format!("sha256:{}", "f".repeat(64)),
    );
    assert!(worker::pair_with(&worker, &wrong, "local", BTreeSet::new(), 1, exchange).is_err());
    worker::pair_with(&worker, uri, "local", BTreeSet::new(), 1, exchange)?;
    worker::Session::load(&worker, &[])?.heartbeat_with(exchange)?;
    cmd(&[
        "hub",
        "init",
        "--state-dir",
        path(&state),
        "--rotate-cert",
        "--stage",
    ])?;
    let dual = hub::enroll(Some(&state), 10, "127.0.0.1", Some(7443))?;
    let staged = tmp.path().join("staged");
    worker::pair_with(
        &staged,
        dual["pairing_uri"].as_str().unwrap(),
        "rotation",
        BTreeSet::new(),
        1,
        exchange,
    )?;
    cmd(&["hub", "init", "--state-dir", path(&state), "--rotate-cert"])?;
    worker::Session::load(&staged, &[])?.heartbeat_with(exchange)?;
    assert!(
        worker::Session::load(&worker, &[])?
            .heartbeat_with(exchange)
            .is_err()
    );
    let mut store = HubStore::open(&state)?;
    let (token, end) = store.enroll(1, 100)?;
    assert!(store.pair(&token, "late", &caps(), end).is_err());
    assert_eq!(
        hex_encode(&hmac_sha256(&[0x0b; 20], b"Hi There")),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    Ok(())
}

#[test]
fn routing_and_frozen_placement_preserve_legacy_defaults() -> Result<()> {
    let remote = HubNode {
        node_id: "remote".into(),
        name: "Linux".into(),
        capabilities: caps(),
        is_local: false,
        online: true,
        last_seen_ms: 90,
        used: 0,
        cooldown_until_ms: 0,
        rtt_ms: None,
    };
    let mut local = remote.clone();
    local.node_id = "local".into();
    local.is_local = true;
    local.capabilities.os = TargetOs::Macos;
    local.capabilities.arch = TargetArch::Aarch64;
    local.capabilities.labels.clear();
    let mut nodes = vec![remote.clone(), local];
    let default = Placement::default();
    let select = |n: &[HubNode], pool, placement: &Placement| {
        select_best_node(n, pool, placement, 100).map(|n| n.node_id.clone())
    };
    use WorkerPoolPolicy::{Auto, LocalOnly};
    assert_eq!(
        select(&nodes, LocalOnly, &default).as_deref(),
        Some("local")
    );
    assert_eq!(select(&nodes, Auto, &default).as_deref(), Some("local"));
    nodes[1].used = 1;
    nodes[1].capabilities.max_concurrency = 4;
    assert_eq!(select(&nodes, Auto, &default).as_deref(), Some("remote"));
    let p = Placement {
        os: Some(TargetOs::Linux),
        arch: Some(TargetArch::X86_64),
        labels: BTreeSet::from(["gpu=cuda".into()]),
        node: Some("remote".into()),
    };
    assert_eq!(select(&nodes, LocalOnly, &p).as_deref(), Some("remote"));
    for missing in [
        json!({"os":"windows"}),
        json!({"arch":"aarch64"}),
        json!({"labels":["xcode"]}),
        json!({"node":"other"}),
    ] {
        assert!(select(&nodes[..1], Auto, &serde_json::from_value(missing)?).is_none());
    }
    nodes[0].cooldown_until_ms = 101;
    assert!(select(&nodes, Auto, &p).is_none());
    nodes[0].cooldown_until_ms = 100;
    nodes[0].used = 1;
    assert!(select(&nodes, Auto, &p).is_none());
    nodes[0].used = 0;
    nodes[0].online = false;
    assert!(select(&nodes, Auto, &p).is_none());
    let tmp = tempdir()?;
    let db = tmp.path().join("run.sqlite");
    let mut inbox = Inbox::open(&db)?;
    let flow: Pipeline = serde_json::from_value(
        json!({"worker_pool":"auto","nodes":[{"id":"task","agent":"codex","role":"review",
        "instruction":"Inspect","runs_on":p,"redispatch_policy":"require_verified_stop"}]}),
    )?;
    let ids = inbox.submit_pipeline(&flow, "review", None)?;
    assert_eq!(
        Inbox::open_read_only(&db)?.node_placement(ids["task"])?,
        (Auto, p, RedispatchPolicy::RequireVerifiedStop)
    );
    assert!(inbox.ready_local_attempts()?.is_empty());
    assert!(inbox.claim("codex")?.is_none());
    let hub = tmp.path().join("hub");
    let mut registry = HubStore::open(&hub)?;
    let now = network::now_ms();
    let (t, _) = registry.enroll(10, now)?;
    let (remote, _) = registry.pair(&t, "Linux", &caps(), now)?;
    let routed_db = tmp.path().join("routed.sqlite");
    let mut routed = Inbox::open(&routed_db)?;
    let topology: Pipeline = serde_json::from_value(
        json!({"nodes":[{"id":"here","agent":"codex","role":"review","instruction":"local"},
        {"id":"there","agent":"codex","role":"review","instruction":"remote","runs_on":{"node":remote}}]}),
    )?;
    let tasks = routed.submit_pipeline(&topology, "review", None)?;
    for (task, expected) in [("here", "local"), ("there", remote.as_str())] {
        let result = ipc(
            &routed_db,
            json!({"op":"hub_route","state_dir":hub,"task":tasks[task]}),
        )?;
        assert_eq!(result["node"]["node_id"], expected);
    }
    let legacy = tmp.path().join("legacy.sqlite");
    let mut inbox = Inbox::open(&legacy)?;
    let flow: Pipeline = serde_json::from_value(
        json!({"nodes":[{"id":"task","agent":"codex","role":"review","instruction":"Inspect"}]}),
    )?;
    let ids = inbox.submit_pipeline(&flow, "review", None)?;
    assert_eq!(
        Inbox::open_read_only(&legacy)?.node_placement(ids["task"])?,
        Default::default()
    );
    for labels in [
        vec!["bad label".to_owned()],
        vec!["a".repeat(65)],
        (0..33).map(|i| i.to_string()).collect(),
    ] {
        let flow: Pipeline = serde_json::from_value(
            json!({"nodes":[{"id":"a","agent":"codex","instruction":"a","runs_on":{"labels":labels}}]}),
        )?;
        assert!(flow.validate().is_err());
    }
    Ok(())
}

#[test]
fn merged_candidate_receipt_and_overlay_fail_closed() -> Result<()> {
    let b = CheckBinding {
        candidate_commit_oid: "1".repeat(40),
        review_revision: 2,
        exported_test_tree_oid: "2".repeat(40),
        export_policy_digest: "3".repeat(64),
        check_spec_digest: "4".repeat(64),
        worker_node_id: "worker".into(),
        os: TargetOs::Linux,
        arch: TargetArch::X86_64,
        containment_level: ContainmentLevel::BestEffortSession,
    };
    let mut receipt = CheckReceipt {
        binding: b.clone(),
        exit_code: 0,
        log_sha256: sha256_hex(b"ok"),
    };
    verify_check_receipt(&receipt, &b, b"ok")?;
    let round: CheckReceipt = serde_json::from_value(serde_json::to_value(&receipt)?)?;
    assert_eq!(receipt, round);
    for (k, v) in [
        ("candidate_commit_oid", json!("5".repeat(40))),
        ("review_revision", json!(3)),
        ("exported_test_tree_oid", json!("5".repeat(40))),
        ("export_policy_digest", json!("5".repeat(64))),
        ("check_spec_digest", json!("5".repeat(64))),
        ("worker_node_id", json!("other")),
        ("os", json!("macos")),
        ("arch", json!("aarch64")),
        ("containment_level", json!("strict_cgroup_v2")),
    ] {
        let mut expected = serde_json::to_value(&b)?;
        expected[k] = v;
        assert!(verify_check_receipt(&receipt, &serde_json::from_value(expected)?, b"ok").is_err());
    }
    assert!(verify_check_receipt(&receipt, &b, b"changed").is_err());
    receipt.exit_code = 1;
    assert!(verify_check_receipt(&receipt, &b, b"ok").is_err());
    let policy = policy()?;
    let e = OverlayEntry {
        mode: "100644".into(),
        oid: "a".repeat(40),
    };
    let mut real: Tree = [".env", "private/key", "src/code", "secrets"]
        .into_iter()
        .map(|s| (s.into(), e.clone()))
        .collect();
    let mut base: Tree = ["src/code", "secrets"]
        .into_iter()
        .map(|s| (s.into(), e.clone()))
        .collect();
    base.get_mut("secrets").unwrap().oid = "b".repeat(40);
    let writable = BTreeSet::from(["src/code".into()]);
    let mut good = base.clone();
    good.get_mut("src/code").unwrap().oid = "c".repeat(40);
    let merged = verify_three_tree_overlay(&policy, &real, &base, &good, &writable)?;
    assert_eq!(merged["secrets"], real["secrets"]);
    assert_eq!(merged["src/code"], good["src/code"]);
    for additions in [
        vec![".env"],
        vec![".ENV"],
        vec!["private/key"],
        vec!["PRIVATE"],
        vec!["private/key/file"],
        vec!["private/KEY"],
        vec!["Foo.rs", "foo.rs"],
        vec!["Src/a"],
        vec!["secret.pem"],
        vec!["../outside"],
    ] {
        let mut bad = base.clone();
        for s in additions {
            bad.insert(s.into(), e.clone());
        }
        assert!(verify_three_tree_overlay(&policy, &real, &base, &bad, &writable).is_err());
    }
    let mut bad = base.clone();
    bad.remove("secrets");
    assert!(verify_three_tree_overlay(&policy, &real, &base, &bad, &writable).is_err());
    real.get_mut(".env").unwrap().mode = "100755".into();
    assert_eq!(
        verify_three_tree_overlay(&policy, &real, &base, &base, &writable)?[".env"].mode,
        "100755"
    );
    Ok(())
}
fn policy() -> Result<ExportPolicy> {
    ExportPolicy::parse(
        1,
        "version = 1\ndeny_globs = [\"*.pem\"]\nredact_patterns = []\n",
    )
}

#[test]
fn recipes_merge_validate_and_reject_escaping_files() -> Result<()> {
    let tmp = tempdir()?;
    let project = tmp.path().join("project");
    fs::create_dir(&project)?;
    let p = path(&project);
    let list = cmd(&["recipes", "list", "--project", p])?;
    let builtins = list["recipes"].as_array().unwrap();
    assert_eq!(builtins.len(), 5);
    for id in [
        "feature-duo",
        "bug-detective",
        "contract-refactor",
        "adversarial-heal",
        "cross-platform-gate",
    ] {
        let r = cmd(&["recipes", "show", id])?;
        assert_eq!(r["source"], "builtin");
        serde_json::from_value::<Pipeline>(r["pipeline"].clone())?.validate()?;
    }
    let recipe = json!({"id":"mine","name":"Mine","description":"Independent review","source":"repo","tags":["review"],
        "pipeline":{"nodes":[{"id":"review","agent":"codex","role":"review","instruction":"Review"}]},"recommended_check":["cargo","test"]});
    let dir = project.join(".qiao/recipes");
    fs::create_dir_all(&dir)?;
    let file = dir.join("mine.json");
    fs::write(&file, serde_json::to_vec(&recipe)?)?;
    assert_eq!(
        cmd(&["recipes", "validate", "--project", p])?,
        json!({"valid":true,"count":6})
    );
    assert_eq!(
        cmd(&["recipes", "show", "mine", "--project", p])?["recommended_check"],
        recipe["recommended_check"]
    );
    assert_eq!(
        ipc(
            &tmp.path().join("no-run"),
            json!({"op":"recipes","project":p})
        )?,
        cmd(&["recipes", "list", "--project", p])?
    );
    assert!(cmd(&["recipes", "show", "../mine", "--project", p]).is_err());
    let validate = || cmd(&["recipes", "validate", "--project", p]);
    for (k, v) in [
        ("id", json!("../escape")),
        ("id", json!("feature-duo")),
        ("source", json!("builtin")),
        ("pipeline", json!({"nodes":[]})),
    ] {
        let mut bad = recipe.clone();
        bad[k] = v;
        fs::write(&file, serde_json::to_vec(&bad)?)?;
        assert!(validate().is_err());
    }
    fs::write(&file, b"{")?;
    assert!(validate().is_err());
    fs::write(&file, vec![b' '; 256 * 1024 + 1])?;
    assert!(validate().is_err());
    fs::remove_file(&file)?;
    let outside = tmp.path().join("outside");
    fs::write(&outside, serde_json::to_vec(&recipe)?)?;
    symlink(&outside, &file)?;
    assert!(validate().is_err());
    fs::remove_file(&file)?;
    let foreign = tmp.path().join("foreign");
    fs::rename(&dir, &foreign)?;
    symlink(&foreign, &dir)?;
    assert!(validate().is_err());
    fs::remove_file(&dir)?;
    fs::remove_dir(project.join(".qiao"))?;
    symlink(tmp.path(), project.join(".qiao"))?;
    assert!(validate().is_err());
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@localhost")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@localhost")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "git {}: {}",
        args[0],
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim_end().to_owned())
}
#[test]
fn git_bundle_is_audited_in_quarantine_without_importing_worker_objects() -> Result<()> {
    let tmp = tempdir()?;
    let host = tmp.path().join("host");
    let worker = tmp.path().join("worker");
    for dir in [&host, &worker] {
        fs::create_dir(dir)?;
        git(dir, &["init", "-q", "-b", "base"])?;
        fs::write(dir.join("code"), b"original\n")?;
    }
    fs::write(host.join(".env"), b"host only\n")?;
    git(&host, &["add", "."])?;
    git(&host, &["commit", "-qm", "real"])?;
    let real = git(&host, &["rev-parse", "HEAD"])?;
    git(&worker, &["add", "."])?;
    git(&worker, &["commit", "-qm", "export"])?;
    let exported = git(&worker, &["rev-parse", "HEAD"])?;
    git(
        &host,
        &["fetch", "-q", path(&worker), "HEAD:refs/qiao/exported"],
    )?;
    git(&worker, &["checkout", "-qb", "qiao-candidate"])?;
    let bundle = tmp.path().join("delta.bundle");
    let writable = BTreeSet::from(["code".into()]);
    let pack = || -> Result<Vec<u8>> {
        git(&worker, &["add", "."])?;
        git(&worker, &["commit", "-qm", "delta"])?;
        git(
            &worker,
            &[
                "bundle",
                "create",
                path(&bundle),
                "refs/heads/qiao-candidate",
                &format!("^{exported}"),
            ],
        )?;
        Ok(fs::read(&bundle)?)
    };
    fs::write(worker.join("code"), b"worker\n")?;
    let bytes = pack()?;
    let verify = |bundle: &[u8]| {
        verify_quarantined_bundle(
            &host,
            &real,
            &exported,
            &writable,
            &policy()?,
            FileModes::Native,
            bundle,
        )
    };
    let candidate = git(&worker, &["rev-parse", "HEAD"])?;
    let overlay = verify(&bytes)?;
    assert_eq!(
        overlay["code"].oid,
        git(&worker, &["rev-parse", "HEAD:code"])?
    );
    assert_eq!(
        overlay[".env"].oid,
        git(&host, &["rev-parse", "HEAD:.env"])?
    );
    let explicit = std::collections::BTreeMap::from([("code".into(), "100755".into())]);
    let modes = FileModes::Inherit {
        explicit_mode_changes: &explicit,
    };
    assert_eq!(
        verify_quarantined_bundle(
            &host,
            &real,
            &exported,
            &writable,
            &policy()?,
            modes,
            &bytes
        )?["code"]
            .mode,
        "100755"
    );
    assert!(git(&host, &["cat-file", "-e", &candidate]).is_err());
    let mut altered = bytes.clone();
    let start = altered
        .windows(4)
        .position(|w| w == b"PACK")
        .context("pack signature")?;
    altered[start + 8..start + 12].copy_from_slice(&50_001u32.to_be_bytes());
    assert!(verify(&altered).is_err());
    let mut wrong_base = bytes.clone();
    let off = wrong_base
        .windows(exported.len())
        .position(|w| w == exported.as_bytes())
        .unwrap();
    wrong_base[off..off + exported.len()].fill(b'0');
    assert!(verify(&wrong_base).is_err());
    fs::write(worker.join(".env"), b"overwrite\n")?;
    assert!(verify(&pack()?).is_err());
    assert_eq!(fs::read(host.join(".env"))?, b"host only\n");
    assert_eq!(git(&host, &["rev-parse", "HEAD"])?, real);
    Ok(())
}

#[test]
fn restart_expiry_and_strict_stop_never_revive_publication() -> Result<()> {
    use qiao_protocol::{hub::HEARTBEAT_TTL_MS, lineage::CleanupStatus};
    let tmp = tempdir()?;
    let directory = tmp.path().join("hub");
    let mut store = HubStore::open(&directory)?;
    let (t, _) = store.enroll(300, 1000)?;
    let (_, token) = store.pair(&t, "Linux", &caps(), 1000)?;
    let (t, _) = store.enroll(300, 1000)?;
    let (_, peer_token) = store.pair(&t, "other", &caps(), 1000)?;
    let node = store.authenticate(&token)?;
    let other = store.authenticate(&peer_token)?;
    let strict = RedispatchPolicy::RequireVerifiedStop;
    let lease = RedispatchPolicy::FencedLease;
    let id = store.reserve(&node, "run", 1, 1, strict, 1000)?;
    assert!(store.release(&other, &id, None).is_err());
    assert!(store.reserve(&other, "run", 1, 1, strict, 1000).is_err());
    drop(store);
    let mut store = HubStore::open(&directory)?;
    assert_eq!(store.reserve(&node, "run", 1, 1, strict, 1001)?, id);
    let timed_out = 1000 + HEARTBEAT_TTL_MS;
    assert!(
        store
            .heartbeat(
                &node,
                &caps(),
                None,
                Some(1),
                std::slice::from_ref(&id),
                timed_out
            )
            .is_err()
    );
    store.heartbeat(&node, &caps(), None, Some(1), &[], timed_out)?;
    assert!(
        store
            .register(&node, &id, None, Some(&"1".repeat(64)), timed_out)
            .is_err()
    );
    assert!(
        store
            .reserve(&node, "run-2", 2, 1, lease, timed_out)
            .is_err()
    );
    assert!(store.release(&node, &id, None).is_err());
    assert!(
        store
            .release(
                &node,
                &id,
                Some((
                    CleanupStatus::VerifiedEmpty,
                    ContainmentLevel::StrictJobObject
                ))
            )
            .is_err()
    );
    store.release(
        &node,
        &id,
        Some((
            CleanupStatus::VerifiedEmpty,
            ContainmentLevel::StrictCgroupV2,
        )),
    )?;
    let active = store.reserve(&node, "run-2", 2, 1, lease, timed_out)?;
    store.heartbeat(
        &node,
        &caps(),
        None,
        None,
        std::slice::from_ref(&active),
        timed_out + 5,
    )?;
    let after = timed_out + HEARTBEAT_TTL_MS + 5;
    store.heartbeat(&node, &caps(), Some(after + 5), None, &[], after)?;
    assert!(store.reserve(&node, "run-3", 3, 1, lease, after).is_err());
    store.reserve(&node, "run-3", 3, 1, lease, after + 5)?;
    assert!(
        store
            .register(&node, &active, None, Some(&"2".repeat(64)), after + 5)
            .is_err()
    );
    Ok(())
}

#[test]
fn one_invitation_can_only_be_redeemed_by_one_process_transaction() -> Result<()> {
    use std::sync::Barrier;
    let tmp = tempdir()?;
    let dir = tmp.path().join("registry");
    let (token, _) = HubStore::open(&dir)?.enroll(1, 1)?;
    let barrier = Barrier::new(2);
    let redeem = || -> Result<_> {
        let mut store = HubStore::existing(&dir)?;
        barrier.wait();
        store.pair(&token, "concurrent worker", &caps(), 2)
    };
    let (left, right) = thread::scope(|s| {
        let a = s.spawn(redeem);
        let b = s.spawn(redeem);
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(left.is_ok() ^ right.is_ok());
    assert_eq!(HubStore::inspect(&dir, 3)?.len(), 1);
    Ok(())
}

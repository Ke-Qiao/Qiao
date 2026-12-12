//! End-to-end tests for zero-copy LAN discovery (`LanResponder` / `hub scan` / `hub connect-lan`),
//! cross-LAN Assist Code over the zero-trust blind Relay (`HubRelayBridge` / `LocalRelayProxy`),
//! Direct Assist Code (`QIAO-D1-...`), `--json-events` GUI approval protocol, security negatives,
//! and real `qiao api` IPC contract before a run database exists.

use anyhow::{Context, Result, ensure};
use qiao::{
    hub, lan, network, relay,
    worker::{NetworkHubClient, Session},
};
use qiao_core::hub_store::HubStore;
use qiao_protocol::{
    discovery::{
        ASSIST_PROTOCOL_VERSION, AssistOffer, AssistWorkerMeta, LAN_PROTOCOL_VERSION, LanOffer,
        WorkerArch, WorkerOs, assist_passcode_verifier, compute_sas_code, decode_direct_assist_code,
        generate_assist_code, sign_assist_offer,
    },
    hub::{RemoteJobKind, RemoteJobSpec},
    placement::RedispatchPolicy,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::UdpSocket,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::Duration,
};
use tempfile::tempdir;

const BIN: &str = env!("CARGO_BIN_EXE_qiao");

/// Ensures background Hubs spawned during tests are always terminated on drop.
struct HubGuard {
    state_dir: PathBuf,
}

impl HubGuard {
    fn start(state_dir: &Path, relay: Option<&str>) -> Result<(Self, Value)> {
        let mut cmd = Command::new(BIN);
        cmd.args([
            "hub",
            "start",
            "--state-dir",
            state_dir.to_str().unwrap(),
            "--bind",
            "127.0.0.1:0",
            "--background",
        ]);
        if let Some(r) = relay {
            cmd.args(["--relay", r]);
        }
        let out = cmd.output()?;
        ensure!(
            out.status.success(),
            "qiao hub start --background failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let status: Value = serde_json::from_slice(&out.stdout)?;
        Ok((
            Self {
                state_dir: state_dir.to_owned(),
            },
            status,
        ))
    }
}

impl Drop for HubGuard {
    fn drop(&mut self) {
        let _ = hub::stop_background(Some(&self.state_dir));
    }
}

/// Ensures spawned `qiao worker up` child processes are always reaped on drop.
struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn take(&mut self) -> Option<Child> {
        self.0.take()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn reserve_udp_port() -> Result<u16> {
    let sock = UdpSocket::bind("127.0.0.1:0")?;
    Ok(sock.local_addr()?.port())
}

fn read_json_line<R: BufRead>(reader: &mut R) -> Result<Value> {
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    ensure!(n > 0, "unexpected EOF while reading JSON event line");
    serde_json::from_str(line.trim())
        .with_context(|| format!("invalid JSON event line: {:?}", line.trim()))
}

fn run_check_job_through_session(
    hub_dir: &Path,
    worker_dir: &Path,
    node_id: &str,
    marker: &str,
) -> Result<(bool, bool, String)> {
    let job_id = HubStore::new_job_id()?;
    let spec = RemoteJobSpec {
        kind: RemoteJobKind::CheckOnly,
        agent: "integrator".into(),
        prompt: String::new(),
        model: None,
        reasoning_effort: None,
        idle_timeout_secs: 30,
        wall_timeout_secs: 30,
        exported_commit_oid: None,
        snapshot_sha256: None,
        check_command: vec!["sh".into(), "-c".into(), format!("echo {marker}")],
        check_binding: None,
    };
    HubStore::open(hub_dir)?.enqueue_job(
        &job_id,
        node_id,
        "run-e2e-check",
        1,
        1,
        RedispatchPolicy::FencedLease,
        &spec,
        network::now_ms(),
    )?;

    let mut session = Session::load(worker_dir, &[])?;
    let (hb, _) = session.heartbeat_with(network::exchange)?;
    ensure!(hb["online"] == true, "expected online heartbeat: {hb}");
    let executed = session
        .poll_and_execute_once(Arc::new(NetworkHubClient))?
        .context("expected worker to poll and execute queued check job")?;
    let using_relay = session.is_using_relay();
    Ok((
        executed.ok,
        using_relay,
        executed.check_log.unwrap_or_default(),
    ))
}

#[test]
fn lan_scan_connect_sas_pair_heartbeat_and_remote_job() -> Result<()> {
    let tmp = tempdir()?;
    let hub_dir = tmp.path().join("hub");
    let worker_dir = tmp.path().join("worker");
    let udp_port = reserve_udp_port()?;

    let (_hub_guard, status) = HubGuard::start(&hub_dir, None)?;
    assert_eq!(status["running"], json!(true));
    assert_eq!(status["relay_connected"], json!(false));

    let child = Command::new(BIN)
        .args([
            "worker",
            "up",
            "--state-dir",
            worker_dir.to_str().unwrap(),
            "--name",
            "lan-worker-box",
            "--labels",
            "gpu=cuda",
            "--auto-approve",
            "--once",
            "--discovery-port",
            &udp_port.to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut guard = ChildGuard::new(child);

    // Poll LAN scan until the freshly spawned worker is advertising on UDP.
    let mut found = None;
    for _ in 0..10 {
        let scan = hub::scan(Some(&hub_dir), 500, udp_port)?;
        if let Some(peer) = scan["peers"]
            .as_array()
            .and_then(|arr| arr.iter().find(|p| p["name"] == "lan-worker-box"))
            .cloned()
        {
            found = Some(peer);
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let peer = found.context("LAN scan did not discover lan-worker-box")?;
    assert_eq!(peer["already_paired"], json!(false));
    assert_eq!(peer["paired_this_hub"], json!(false));
    let ip = peer["ip"].as_str().unwrap();
    let offer_port = peer["offer_port"].as_u64().unwrap() as u16;
    let device_id = peer["device_id"].as_str().unwrap();
    assert!(offer_port > 0);
    assert!(
        peer["labels"]
            .as_array()
            .is_some_and(|l| l.iter().any(|v| v == "gpu=cuda"))
    );

    let connected = hub::connect_lan(
        Some(&hub_dir),
        ip,
        offer_port,
        Some(device_id),
        Some("127.0.0.1"),
    )?;
    assert_eq!(connected["connected"], json!(true));
    assert_eq!(connected["mode"], json!("lan"));
    assert_eq!(connected["name"], json!("lan-worker-box"));
    let node_id = connected["node_id"].as_str().unwrap().to_owned();
    let sas = connected["sas_code"].as_str().unwrap();
    assert_eq!(sas.len(), 7);
    assert_eq!(sas.as_bytes()[3], b' ');

    let output = guard.take().unwrap().wait_with_output()?;
    ensure!(
        output.status.success(),
        "worker up --once failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let worker_out: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(worker_out["paired"]["node_id"], json!(node_id));
    assert_eq!(worker_out["heartbeat"]["online"], json!(true));

    // Verify Hub registry sees the paired node online.
    let nodes = hub::nodes(Some(&hub_dir))?;
    assert!(
        nodes["nodes"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|n| n["node_id"] == node_id && n["online"] == true)),
        "expected online paired node in {nodes}"
    );

    // Execute a real remote check job over live pinned TLS.
    let (ok, using_relay, log) =
        run_check_job_through_session(&hub_dir, &worker_dir, &node_id, "LAN_JOB_VERIFIED")?;
    assert!(ok);
    assert!(!using_relay);
    assert!(log.contains("LAN_JOB_VERIFIED"), "unexpected log: {log}");
    Ok(())
}

#[test]
fn relay_assist_code_blind_tls_pair_heartbeat_and_remote_job() -> Result<()> {
    let tmp = tempdir()?;
    let hub_dir = tmp.path().join("hub");
    let worker_dir = tmp.path().join("worker");
    let udp_port = reserve_udp_port()?;

    let relay_srv = relay::spawn_relay_server("127.0.0.1:0".parse()?)?;
    let relay_addr = relay_srv.addr_string();

    let (_hub_guard, status) = HubGuard::start(&hub_dir, Some(&relay_addr))?;
    assert_eq!(status["running"], json!(true));
    assert_eq!(status["relay_addr"], json!(relay_addr));
    assert_eq!(status["relay_connected"], json!(true));

    let mut child = Command::new(BIN)
        .args([
            "worker",
            "up",
            "--state-dir",
            worker_dir.to_str().unwrap(),
            "--name",
            "relay-worker-box",
            "--relay",
            &relay_addr,
            "--discovery-port",
            &udp_port.to_string(),
            "--json-events",
            "--once",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut guard = ChildGuard::new(child);

    let ready = read_json_line(&mut reader)?;
    assert_eq!(ready["event"], json!("ready"));
    assert_eq!(ready["already_paired"], json!(false));
    assert_eq!(ready["relay_addr"], json!(relay_addr));
    let assist_code = ready["assist_code"].as_str().unwrap().to_owned();
    let passcode = ready["passcode"].as_str().unwrap().to_owned();
    assert_eq!(assist_code.len(), 11);
    assert_eq!(passcode.len(), 6);

    // Connect from Hub using the 9-digit Assist Code + Passcode over the blind Relay.
    let connected =
        hub::connect_assist(Some(&hub_dir), &assist_code, Some(&passcode), Some(&relay_addr))?;
    assert_eq!(connected["connected"], json!(true));
    assert_eq!(connected["mode"], json!("relay"));
    assert_eq!(connected["relay_addr"], json!(relay_addr));
    let node_id = connected["node_id"].as_str().unwrap().to_owned();

    let paired_ev = read_json_line(&mut reader)?;
    assert_eq!(paired_ev["event"], json!("paired"));
    assert_eq!(paired_ev["mode"], json!("relay"));
    assert_eq!(paired_ev["node_id"], json!(node_id));

    let conn_ev = read_json_line(&mut reader)?;
    assert_eq!(conn_ev["event"], json!("connected"));
    assert_eq!(conn_ev["online"], json!(true));
    assert_eq!(conn_ev["relayed"], json!(true));

    let exit = guard.take().unwrap().wait()?;
    assert!(exit.success());

    // Now overwrite worker.json's direct `endpoint.addr` with a guaranteed-unreachable
    // RFC 5737 address so we prove Session::effective_endpoint fails over to LocalRelayProxy
    // and executes a real remote job end-to-end through the blind Relay with SPKI-pinned TLS!
    let cred_path = worker_dir.join("worker.json");
    let mut cred: Value = serde_json::from_slice(&fs::read(&cred_path)?)?;
    cred["endpoint"]["addr"] = json!("192.0.2.1:7443");
    assert_eq!(cred["endpoint"]["relay"]["relay_addr"], json!(relay_addr));
    network::save_json(&cred_path, &cred, true)?;

    let (ok, using_relay, log) =
        run_check_job_through_session(&hub_dir, &worker_dir, &node_id, "RELAY_TUNNEL_OK")?;
    assert!(ok, "remote job through blind Relay failed: {log}");
    assert!(using_relay, "expected Session to route through LocalRelayProxy");
    assert!(log.contains("RELAY_TUNNEL_OK"), "unexpected log: {log}");
    Ok(())
}

#[test]
fn direct_assist_code_without_relay_pairs_and_connects() -> Result<()> {
    let tmp = tempdir()?;
    let hub_dir = tmp.path().join("hub");
    let worker_dir = tmp.path().join("worker");
    let udp_port = reserve_udp_port()?;

    let (_hub_guard, _) = HubGuard::start(&hub_dir, None)?;

    let mut child = Command::new(BIN)
        .args([
            "worker",
            "up",
            "--state-dir",
            worker_dir.to_str().unwrap(),
            "--name",
            "direct-assist-worker",
            "--advertise-addr",
            "127.0.0.1",
            "--discovery-port",
            &udp_port.to_string(),
            "--json-events",
            "--once",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut guard = ChildGuard::new(child);

    let ready = read_json_line(&mut reader)?;
    assert_eq!(ready["event"], json!("ready"));
    assert!(ready["assist_code"].is_null());
    assert!(ready["relay_addr"].is_null());
    let direct_code = ready["direct_assist_code"].as_str().unwrap().to_owned();
    assert!(direct_code.starts_with("QIAO-D1-"));

    let connected = hub::connect_assist(Some(&hub_dir), &direct_code, None, None)?;
    assert_eq!(connected["connected"], json!(true));
    assert_eq!(connected["mode"], json!("direct"));
    let node_id = connected["node_id"].as_str().unwrap().to_owned();

    let paired_ev = read_json_line(&mut reader)?;
    assert_eq!(paired_ev["event"], json!("paired"));
    assert_eq!(paired_ev["mode"], json!("direct"));
    assert_eq!(paired_ev["node_id"], json!(node_id));

    let conn_ev = read_json_line(&mut reader)?;
    assert_eq!(conn_ev["event"], json!("connected"));
    assert_eq!(conn_ev["online"], json!(true));
    assert_eq!(conn_ev["relayed"], json!(false));

    let exit = guard.take().unwrap().wait()?;
    assert!(exit.success());
    Ok(())
}

#[test]
fn security_negatives_lockout_tampered_pin_and_mismatched_sas() -> Result<()> {
    let tmp = tempdir()?;
    let worker_dir = tmp.path().join("worker");
    let udp_port = reserve_udp_port()?;

    // 1. Relay wrong-passcode lockout (5 attempts invalidate the assist code).
    let relay_srv = relay::spawn_relay_server("127.0.0.1:0".parse()?)?;
    let relay_addr = relay_srv.addr_string();
    let code = generate_assist_code()?;
    let real_pass = "K7M4P9";
    let good_verifier = assist_passcode_verifier(&code, real_pass);
    let bad_verifier = assist_passcode_verifier(&code, "WRONG9");

    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let (reg_tx, reg_rx) = std::sync::mpsc::channel();
    let r_bg = relay_addr.clone();
    let c_bg = code.clone();
    let v_bg = good_verifier.clone();
    let relay_worker = thread::spawn(move || {
        let meta = AssistWorkerMeta {
            device_id: "dev-lockout".into(),
            name: "LockoutBox".into(),
            os: WorkerOs::Linux,
            arch: WorkerArch::X86_64,
            tools: vec![],
            labels: vec![],
            max_concurrency: 1,
        };
        relay::register_assist_with_code_and_wait(
            &r_bg,
            &c_bg,
            &v_bg,
            &meta,
            |assigned, _| {
                let _ = reg_tx.send(assigned.to_owned());
            },
            |_| unreachable!("locked-out worker must never receive bad-passcode offer"),
            &stop_bg,
        )
    });
    let registered = reg_rx.recv_timeout(Duration::from_secs(5))?;
    assert_eq!(registered, code);

    let dummy_offer = AssistOffer {
        version: ASSIST_PROTOCOL_VERSION.into(),
        hub_id: "hub-neg".into(),
        hub_name: "EvilHub".into(),
        hub_pin: format!("sha256:{}", "a".repeat(64)),
        next_pin: None,
        local_key: None,
        next_local_key: None,
        enroll_token: format!("qenroll_{}", "b".repeat(64)),
        relay_addr: Some(relay_addr.clone()),
        tunnel_token: Some("tok".into()),
        direct_addrs: vec![],
        sas_code: "123 456".into(),
        expires_at_ms: network::now_ms() + 60_000,
    };
    let signed_bad = sign_assist_offer("WRONG9", &dummy_offer)?;
    for attempt in 1..=5 {
        let err = relay::send_assist_offer(&relay_addr, &code, &bad_verifier, &signed_bad)
            .expect_err(&format!("attempt {attempt} must fail"));
        assert!(
            err.to_string().contains("invalid passcode"),
            "unexpected lockout error: {err}"
        );
    }
    // 6th attempt with the REAL passcode must fail because entry was invalidated.
    let signed_good = sign_assist_offer(real_pass, &dummy_offer)?;
    let locked = relay::send_assist_offer(&relay_addr, &code, &good_verifier, &signed_good)
        .expect_err("assist code must be invalidated after 5 failed attempts");
    assert!(locked.to_string().contains("not found"));
    assert!(relay_worker.join().unwrap()?.is_none());

    // 2. Live worker rejects tampered `hub_pin` in SignedAssistOffer and mismatched SAS in LanOffer.
    let mut child = Command::new(BIN)
        .args([
            "worker",
            "up",
            "--state-dir",
            worker_dir.to_str().unwrap(),
            "--name",
            "sec-worker",
            "--advertise-addr",
            "127.0.0.1",
            "--auto-approve",
            "--discovery-port",
            &udp_port.to_string(),
            "--json-events",
            "--once",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let _guard = ChildGuard::new(child);

    let ready = read_json_line(&mut reader)?;
    let direct_code = ready["direct_assist_code"].as_str().unwrap();
    let payload = decode_direct_assist_code(direct_code)?;

    // 2a. Tampered hub_pin inside SignedAssistOffer must be rejected by Worker's HMAC check.
    let mut legit_offer = dummy_offer.clone();
    legit_offer.relay_addr = None;
    legit_offer.tunnel_token = None;
    legit_offer.direct_addrs = vec!["127.0.0.1:7443".into()];
    legit_offer.sas_code = compute_sas_code(
        &legit_offer.hub_pin,
        &payload.nonce,
        &legit_offer.enroll_token,
    );
    let mut tampered = sign_assist_offer(&payload.passcode, &legit_offer)?;
    tampered.offer.hub_pin = format!("sha256:{}", "f".repeat(64));
    let tampered_reply = lan::send_direct_assist_offer(&payload.addr, &tampered)?;
    assert!(!tampered_reply.accepted);
    assert!(
        tampered_reply
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("HMAC")),
        "expected HMAC rejection reason, got: {tampered_reply:?}"
    );

    // 2b. Mismatched SAS code on LanOffer must be rejected even with --auto-approve.
    let beacon = lan::fetch_worker_beacon(&payload.addr)?;
    let pin = format!("sha256:{}", "c".repeat(64));
    let tok = format!("qenroll_{}", "d".repeat(64));
    let real_sas = compute_sas_code(&pin, &beacon.nonce, &tok);
    let wrong_sas = if real_sas == "000 000" {
        "999 999"
    } else {
        "000 000"
    };
    let bad_sas_reply = lan::send_lan_offer(
        &payload.addr,
        &LanOffer {
            version: LAN_PROTOCOL_VERSION.into(),
            hub_name: "SpoofHub".into(),
            hub_addr: "127.0.0.1:7443".into(),
            hub_pin: pin,
            next_pin: None,
            local_key: None,
            next_local_key: None,
            enroll_token: tok,
            sas_code: wrong_sas.into(),
            expires_at_ms: network::now_ms() + 60_000,
        },
    )?;
    assert!(!bad_sas_reply.accepted);
    assert!(
        bad_sas_reply
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("SAS")),
        "expected SAS rejection reason, got: {bad_sas_reply:?}"
    );
    assert!(!worker_dir.join("worker.json").exists());

    // 3. Tampered Relay offer rejected by Worker emits an error event on --json-events
    // because the single-use assist code was consumed.
    let relay_worker_dir = tmp.path().join("relay-sec-worker");
    let mut relay_child = Command::new(BIN)
        .args([
            "worker",
            "up",
            "--state-dir",
            relay_worker_dir.to_str().unwrap(),
            "--name",
            "relay-sec-worker",
            "--relay",
            &relay_addr,
            "--discovery-port",
            &reserve_udp_port()?.to_string(),
            "--json-events",
            "--once",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut relay_reader = BufReader::new(relay_child.stdout.take().unwrap());
    let _relay_guard = ChildGuard::new(relay_child);

    let relay_ready = read_json_line(&mut relay_reader)?;
    assert_eq!(relay_ready["event"], json!("ready"));
    let r_code = relay_ready["assist_code"].as_str().unwrap();
    let r_pass = relay_ready["passcode"].as_str().unwrap();
    let r_verifier = assist_passcode_verifier(r_code, r_pass);

    let mut relay_offer = dummy_offer;
    relay_offer.sas_code = compute_sas_code(&relay_offer.hub_pin, r_code, &relay_offer.enroll_token);
    let mut tampered_relay = sign_assist_offer(r_pass, &relay_offer)?;
    tampered_relay.offer.hub_pin = format!("sha256:{}", "e".repeat(64));
    let r_reply = relay::send_assist_offer(&relay_addr, r_code, &r_verifier, &tampered_relay)?;
    assert!(!r_reply.accepted);

    let err_ev = read_json_line(&mut relay_reader)?;
    assert_eq!(err_ev["event"], json!("error"));
    let err_msg = err_ev["message"].as_str().unwrap_or("");
    assert!(
        err_msg.contains("HMAC") && err_msg.contains("consumed"),
        "expected rejected+consumed error event, got: {err_ev}"
    );
    Ok(())
}

#[test]
fn json_events_interactive_approval_and_rejection() -> Result<()> {
    let tmp = tempdir()?;
    let hub_dir = tmp.path().join("hub");
    let worker_dir = tmp.path().join("worker");
    let udp_port = reserve_udp_port()?;

    let (_hub_guard, _) = HubGuard::start(&hub_dir, None)?;

    let mut child = Command::new(BIN)
        .args([
            "worker",
            "up",
            "--state-dir",
            worker_dir.to_str().unwrap(),
            "--name",
            "wpf-worker",
            "--discovery-port",
            &udp_port.to_string(),
            "--json-events",
            "--once",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut guard = ChildGuard::new(child);

    let ready = read_json_line(&mut reader)?;
    assert_eq!(ready["event"], json!("ready"));
    let offer_port = ready["offer_port"].as_u64().unwrap() as u16;
    let device_id = ready["device_id"].as_str().unwrap().to_owned();

    // 1. Reject first LAN offer via stdin JSON decision.
    let hub_dir_deny = hub_dir.clone();
    let dev_deny = device_id.clone();
    let deny_handle = thread::spawn(move || {
        hub::connect_lan(
            Some(&hub_dir_deny),
            "127.0.0.1",
            offer_port,
            Some(&dev_deny),
            Some("127.0.0.1"),
        )
    });

    let pending1 = read_json_line(&mut reader)?;
    assert_eq!(pending1["event"], json!("offer_pending"));
    assert_eq!(pending1["mode"], json!("lan"));
    let offer_id1 = pending1["offer_id"].as_str().unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"offer_id": offer_id1, "approve": false, "reason": "denied in GUI"})
    )?;
    stdin.flush()?;

    let deny_err = deny_handle
        .join()
        .unwrap()
        .expect_err("denied offer must fail connect_lan");
    assert!(
        deny_err.to_string().contains("denied in GUI"),
        "unexpected deny error: {deny_err}"
    );
    assert!(!worker_dir.join("worker.json").exists());

    // 2. Approve second LAN offer via stdin JSON decision.
    let hub_dir_ok = hub_dir.clone();
    let dev_ok = device_id.clone();
    let ok_handle = thread::spawn(move || {
        hub::connect_lan(
            Some(&hub_dir_ok),
            "127.0.0.1",
            offer_port,
            Some(&dev_ok),
            Some("127.0.0.1"),
        )
    });

    let pending2 = read_json_line(&mut reader)?;
    assert_eq!(pending2["event"], json!("offer_pending"));
    let offer_id2 = pending2["offer_id"].as_str().unwrap();
    assert_ne!(offer_id1, offer_id2);
    writeln!(
        stdin,
        "{}",
        json!({"offer_id": offer_id2, "approve": true})
    )?;
    stdin.flush()?;

    let ok_res = ok_handle.join().unwrap()?;
    assert_eq!(ok_res["connected"], json!(true));
    assert_eq!(ok_res["mode"], json!("lan"));
    let node_id = ok_res["node_id"].as_str().unwrap().to_owned();

    let paired_ev = read_json_line(&mut reader)?;
    assert_eq!(paired_ev["event"], json!("paired"));
    assert_eq!(paired_ev["node_id"], json!(node_id));
    assert_eq!(paired_ev["mode"], json!("lan"));

    let conn_ev = read_json_line(&mut reader)?;
    assert_eq!(conn_ev["event"], json!("connected"));
    assert_eq!(conn_ev["online"], json!(true));
    assert_eq!(conn_ev["relayed"], json!(false));

    drop(stdin);
    let exit = guard.take().unwrap().wait()?;
    assert!(exit.success());
    Ok(())
}

#[test]
fn ipc_hub_scan_connect_lan_and_connect_assist_work_before_run_db() -> Result<()> {
    let tmp = tempdir()?;
    let hub_dir = tmp.path().join("hub");
    let lan_worker_dir = tmp.path().join("lan-worker");
    let relay_worker_dir = tmp.path().join("relay-worker");
    let unused_db = tmp.path().join("never-created.sqlite");
    let udp_port = reserve_udp_port()?;

    let relay_srv = relay::spawn_relay_server("127.0.0.1:0".parse()?)?;
    let relay_addr = relay_srv.addr_string();

    // Persistent `qiao --db <nonexistent> api` session just like macOS QiaoIPCClient.
    let mut api = Command::new(BIN)
        .args(["--db", unused_db.to_str().unwrap(), "api"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut api_in = api.stdin.take().unwrap();
    let mut api_out = BufReader::new(api.stdout.take().unwrap());
    let mut api_guard = ChildGuard::new(api);
    let mut next_id = 1u64;

    let mut rpc = |request: Value| -> Result<Value> {
        let id = next_id;
        next_id += 1;
        writeln!(
            api_in,
            "{}",
            json!({"v": 1, "id": id, "request": request})
        )?;
        api_in.flush()?;
        let frame = read_json_line(&mut api_out)?;
        ensure!(frame["v"] == 1 && frame["id"] == id, "bad IPC envelope: {frame}");
        ensure!(
            frame.get("error").is_none(),
            "IPC error for request {request}: {}",
            frame["error"]
        );
        Ok(frame["result"].clone())
    };

    // Guard ensures Hub stops even if an assertion fails mid-test.
    let _cleanup_hub = HubGuard {
        state_dir: hub_dir.clone(),
    };

    // 1. hub_status before start.
    let st0 = rpc(json!({"op": "hub_status", "state_dir": hub_dir}))?;
    assert_eq!(st0["running"], json!(false));
    assert!(st0["relay_addr"].is_null());
    assert_eq!(st0["relay_connected"], json!(false));

    // 2. hub_start with relay.
    let st1 = rpc(json!({
        "op": "hub_start",
        "state_dir": hub_dir,
        "bind": "127.0.0.1:0",
        "advertise_mdns": false,
        "relay": relay_addr,
    }))?;
    assert_eq!(st1["running"], json!(true));
    assert_eq!(st1["relay_addr"], json!(relay_addr));
    assert_eq!(st1["relay_connected"], json!(true));

    // 3. hub_status reflects running Relay bridge.
    let st2 = rpc(json!({"op": "hub_status", "state_dir": hub_dir}))?;
    assert_eq!(st2["relay_addr"], json!(relay_addr));
    assert_eq!(st2["relay_connected"], json!(true));

    // 4. hub_scan + hub_connect_lan over IPC.
    let lan_child = Command::new(BIN)
        .args([
            "worker",
            "up",
            "--state-dir",
            lan_worker_dir.to_str().unwrap(),
            "--name",
            "ipc-lan-worker",
            "--auto-approve",
            "--once",
            "--discovery-port",
            &udp_port.to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut lan_guard = ChildGuard::new(lan_child);

    let mut found_peer = None;
    for _ in 0..10 {
        let scan = rpc(json!({
            "op": "hub_scan",
            "state_dir": hub_dir,
            "timeout_ms": 500,
            "discovery_port": udp_port,
        }))?;
        if let Some(p) = scan["peers"]
            .as_array()
            .and_then(|arr| arr.iter().find(|p| p["name"] == "ipc-lan-worker"))
            .cloned()
        {
            found_peer = Some(p);
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let peer = found_peer.context("IPC hub_scan did not discover ipc-lan-worker")?;
    let lan_res = rpc(json!({
        "op": "hub_connect_lan",
        "state_dir": hub_dir,
        "ip": peer["ip"],
        "offer_port": peer["offer_port"],
        "device_id": peer["device_id"],
        "hub_host": "127.0.0.1",
    }))?;
    assert_eq!(lan_res["connected"], json!(true));
    assert_eq!(lan_res["mode"], json!("lan"));
    let lan_node_id = lan_res["node_id"].as_str().unwrap().to_owned();
    assert!(lan_guard.take().unwrap().wait()?.success());

    // 5. hub_connect_assist (combined QIAO-XXXXXXXXX-YYYYYY format) over IPC.
    let mut relay_child = Command::new(BIN)
        .args([
            "worker",
            "up",
            "--state-dir",
            relay_worker_dir.to_str().unwrap(),
            "--name",
            "ipc-relay-worker",
            "--relay",
            &relay_addr,
            "--discovery-port",
            &reserve_udp_port()?.to_string(),
            "--json-events",
            "--once",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut relay_stdout = BufReader::new(relay_child.stdout.take().unwrap());
    let mut relay_guard = ChildGuard::new(relay_child);

    let ready = read_json_line(&mut relay_stdout)?;
    let code = ready["assist_code"].as_str().unwrap();
    let pass = ready["passcode"].as_str().unwrap();
    let digits: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    let combined = format!("QIAO-{digits}-{pass}");

    let assist_res = rpc(json!({
        "op": "hub_connect_assist",
        "state_dir": hub_dir,
        "assist_code": combined,
        "relay": relay_addr,
    }))?;
    assert_eq!(assist_res["connected"], json!(true));
    assert_eq!(assist_res["mode"], json!("relay"));
    assert_eq!(assist_res["relay_addr"], json!(relay_addr));
    let relay_node_id = assist_res["node_id"].as_str().unwrap().to_owned();
    assert!(relay_guard.take().unwrap().wait()?.success());

    // 6. Both nodes are registered in hub_nodes.
    let nodes = rpc(json!({"op": "hub_nodes", "state_dir": hub_dir}))?;
    let node_list = nodes["nodes"].as_array().unwrap();
    assert!(node_list.iter().any(|n| n["node_id"] == lan_node_id));
    assert!(node_list.iter().any(|n| n["node_id"] == relay_node_id));

    // 7. hub_stop cleanly shuts down Hub.
    let stopped = rpc(json!({"op": "hub_stop", "state_dir": hub_dir}))?;
    assert_eq!(stopped["stopped"], json!(true));
    assert_eq!(stopped["running"], json!(false));

    drop(api_in);
    assert!(api_guard.take().unwrap().wait()?.success());

    // 8. Run database must NEVER have been created.
    assert!(
        !unused_db.exists(),
        "global Hub IPC operations must not create run DB"
    );
    Ok(())
}

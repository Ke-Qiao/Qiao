//! Local control plane. Every authenticated handler receives a principal looked up from the
//! bearer; request bodies can only assert consistency with that principal.
mod identity;
use crate::network::{self, http, now_ms, state_dir};
use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use identity::Pins;
use qiao_core::hub_store::HubStore;
use qiao_protocol::{
    activity::Observation,
    crypto::sha256_hex,
    hub::{
        Capabilities, CheckReceipt, HEARTBEAT_TTL_MS, HubNode, RemoteJobResult, valid_job_id,
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener},
    os::fd::AsRawFd,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

pub const DEFAULT_PORT: u16 = 7443;
pub const DEFAULT_TTL: u32 = 300;

#[derive(Subcommand)]
pub enum CommandLine {
    Init {
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long)]
        rotate_cert: bool,
        #[arg(long, requires = "rotate_cert")]
        stage: bool,
    },
    Enroll {
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long,default_value_t=DEFAULT_TTL)]
        ttl_secs: u32,
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long)]
        port: Option<u16>,
    },
    Start {
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long, default_value = "127.0.0.1:7443")]
        bind: SocketAddr,
        #[arg(long)]
        advertise_mdns: bool,
        /// Start the Hub server detached in the background and return its status.
        #[arg(long)]
        background: bool,
    },
    /// Report whether the Control Hub is initialized and running.
    Status {
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Stop a background Hub process recorded in the state directory.
    Stop {
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    Nodes {
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Inspect multi-machine reported scopes and active fenced leases for a project_id.
    Coord {
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long)]
        project_id: String,
    },
}

impl CommandLine {
    pub fn run(self) -> Result<Value> {
        match self {
            Self::Init {
                state_dir: dir,
                rotate_cert,
                stage,
            } => {
                let pins = Pins::init(&state_dir(dir.as_deref(), "Hub")?, rotate_cert, stage)?;
                Ok(
                    json!({"pin":pins.active.pin,"staged_pin":pins.staged.map(|p|p.pin),
                    "transport":if pins.active.loopback_seed.is_some() {"loopback_hmac"} else {"tls"}}),
                )
            }
            Self::Enroll {
                state_dir,
                ttl_secs,
                host,
                port,
            } => enroll(state_dir.as_deref(), ttl_secs, &host, port),
            Self::Start {
                state_dir: dir,
                bind,
                advertise_mdns,
                background,
            } => {
                if background {
                    start_background(dir.as_deref(), bind, advertise_mdns)
                } else {
                    start(&state_dir(dir.as_deref(), "Hub")?, bind, advertise_mdns)
                }
            }
            Self::Status { state_dir } => status(state_dir.as_deref()),
            Self::Stop { state_dir } => stop_background(state_dir.as_deref()),
            Self::Nodes { state_dir } => nodes(state_dir.as_deref()),
            Self::Coord {
                state_dir,
                project_id,
            } => coord_state(state_dir.as_deref(), &project_id),
        }
    }
}

pub fn coord_state(dir: Option<&Path>, project_id: &str) -> Result<Value> {
    let (scopes, leases) = HubStore::inspect_coord(&state_dir(dir, "Hub")?, project_id, now_ms())?;
    Ok(json!({"project_id": project_id, "scopes": scopes, "leases": leases}))
}

pub fn job_dir(hub_dir: &Path, job_id: &str) -> Result<PathBuf> {
    ensure!(valid_job_id(job_id), "invalid job ID");
    Ok(hub_dir.join("jobs").join(job_id))
}

#[derive(Clone, Serialize, Deserialize)]
struct HubRuntimePid {
    pid: i32,
    addr: String,
    pin: String,
    advertise_mdns: bool,
}

fn pid_alive(pid: i32) -> bool {
    pid > 0 && nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

pub fn status(dir: Option<&Path>) -> Result<Value> {
    let dir = state_dir(dir, "Hub")?;
    let pins = if dir.join("identity.json").try_exists()? {
        Some(Pins::load(&dir)?)
    } else {
        None
    };
    let runtime = if dir.join("hub.pid").try_exists()? {
        network::read_json::<HubRuntimePid>(&dir.join("hub.pid"))
            .ok()
            .filter(|r| pid_alive(r.pid))
    } else {
        None
    };
    let listen_addr = runtime.as_ref().map(|r| r.addr.clone()).or_else(|| {
        dir.join("listen.json")
            .try_exists()
            .ok()
            .filter(|&ok| ok)
            .and_then(|_| network::read_json::<SocketAddr>(&dir.join("listen.json")).ok())
            .map(|a| a.to_string())
    });
    let nodes = HubStore::inspect(&dir, now_ms()).unwrap_or_default();
    let online = nodes.iter().filter(|n| n.online).count();
    Ok(json!({
        "initialized": pins.is_some(),
        "running": runtime.is_some(),
        "pid": runtime.as_ref().map(|r| r.pid),
        "addr": listen_addr,
        "pin": pins.as_ref().map(|p| p.active.pin.as_str()),
        "transport": pins.as_ref().map(|p| if p.active.loopback_seed.is_some() { "loopback_hmac" } else { "tls" }),
        "nodes_total": nodes.len(),
        "nodes_online": online,
    }))
}

pub fn start_background(dir: Option<&Path>, bind: SocketAddr, advertise_mdns: bool) -> Result<Value> {
    let dir = state_dir(dir, "Hub")?;
    if dir.join("hub.pid").try_exists()?
        && let Ok(existing) = network::read_json::<HubRuntimePid>(&dir.join("hub.pid"))
        && pid_alive(existing.pid)
    {
        return status(Some(&dir));
    }
    let pins = Pins::init(&dir, false, false)?;
    // Ensure hub.sqlite exists so nodes/enroll calls succeed immediately.
    let _ = HubStore::open(&dir)?;
    ensure!(
        pins.active.loopback_seed.is_none() || bind.ip().is_loopback(),
        "HMAC identity cannot bind to a network interface"
    );
    let exe = std::env::current_exe().context("locate qiao executable")?;
    let mut cmd = Command::new(exe);
    cmd.args(["hub", "start", "--state-dir"])
        .arg(&dir)
        .args(["--bind", &bind.to_string()]);
    if advertise_mdns {
        cmd.arg("--advertise-mdns");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("spawn background Hub process")?;
    let stdout = child.stdout.take().context("capture Hub startup output")?;
    let mut reader = BufReader::new(stdout);
    let mut first_line = String::new();
    let n = reader.read_line(&mut first_line)?;
    if n == 0 {
        let out = child.wait_with_output()?;
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        bail!(
            "background Hub exited before listening: {}",
            if err.is_empty() { "unknown error" } else { &err }
        );
    }
    let ready: Value = serde_json::from_str(first_line.trim())
        .context("unexpected Hub startup handshake")?;
    let addr = ready["addr"]
        .as_str()
        .context("missing Hub listen address")?
        .to_owned();
    let pin = ready["pin"]
        .as_str()
        .unwrap_or(&pins.active.pin)
        .to_owned();
    let record = HubRuntimePid {
        pid: child.id() as i32,
        addr,
        pin,
        advertise_mdns,
    };
    network::save_json(&dir.join("hub.pid"), &record, true)?;
    // Detach stdio handles so the background Hub keeps running independently.
    drop(reader);
    drop(child);
    status(Some(&dir))
}

pub fn stop_background(dir: Option<&Path>) -> Result<Value> {
    let dir = state_dir(dir, "Hub")?;
    let pid_file = dir.join("hub.pid");
    if !pid_file.try_exists()? {
        return Ok(json!({"stopped": false, "running": false}));
    }
    let record: HubRuntimePid = network::read_json(&pid_file)?;
    if pid_alive(record.pid) {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(record.pid),
            nix::sys::signal::Signal::SIGTERM,
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while pid_alive(record.pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
    }
    let _ = fs::remove_file(&pid_file);
    Ok(json!({"stopped": true, "running": pid_alive(record.pid)}))
}

pub fn nodes(dir: Option<&Path>) -> Result<Value> {
    Ok(json!({"nodes":HubStore::inspect(&state_dir(dir,"Hub")?,now_ms())?}))
}

/// Resolve the best online node (local or paired remote) for a task in `inbox`.
pub fn select_node_for_task(
    inbox: &qiao_core::Inbox,
    dir: Option<&Path>,
    task_id: i64,
) -> Result<Option<HubNode>> {
    let task = inbox.get(task_id)?;
    let (pool, placement, _) = inbox.node_placement(task.id)?;
    let now = now_ms();
    let mut candidates = HubStore::inspect(&state_dir(dir, "Hub")?, now)?;
    let (used, max) = inbox.local_slot_usage()?;
    let mut caps = crate::worker::capabilities(&Default::default(), 1)?;
    caps.max_concurrency = max;
    candidates.push(HubNode {
        node_id: "local".into(),
        name: "Local".into(),
        capabilities: caps,
        is_local: true,
        online: true,
        last_seen_ms: now,
        used,
        cooldown_until_ms: 0,
        rtt_ms: None,
    });
    // The integrator owns the authoritative host merge, irrespective of pool policy.
    candidates.retain(|n| {
        if qiao_protocol::NATIVE_AGENT_IDS.contains(&task.agent.as_str()) {
            n.capabilities.tools.contains(&task.agent)
        } else {
            n.is_local
        }
    });
    Ok(qiao_protocol::hub::select_best_node(&candidates, pool, &placement, now).cloned())
}

/// Resolve the submitted task against this run's local slots and the shared online registry.
pub fn route(db: &Path, dir: Option<&Path>, task: i64) -> Result<Value> {
    let inbox = qiao_core::Inbox::open_read_only(db)?;
    Ok(json!({"node": select_node_for_task(&inbox, dir, task)?}))
}

pub fn enroll(dir: Option<&Path>, ttl: u32, host: &str, port: Option<u16>) -> Result<Value> {
    let dir = state_dir(dir, "Hub")?;
    let pins = Pins::load(&dir)?;
    let port = match port {
        Some(p) => p,
        None if dir.join("listen.json").try_exists()? => {
            network::read_json::<SocketAddr>(&dir.join("listen.json"))?.port()
        }
        None => DEFAULT_PORT,
    };
    let addr = network::address(host, port)?;
    if pins.active.loopback_seed.is_some() {
        ensure!(
            addr.parse::<SocketAddr>()
                .is_ok_and(|a| a.ip().is_loopback()),
            "local identity requires a literal loopback address"
        );
    }
    let (token, expires) = HubStore::open(&dir)?.enroll(ttl, now_ms())?;
    let mut uri = format!(
        "qiao-pair://v1?addr={addr}&pin={}&token={token}",
        pins.active.pin
    );
    if let Some(p) = pins.staged {
        uri.push_str(&format!("&next_pin={}", p.pin));
        if let Some(key) = p.proof_key(&token) {
            uri.push_str(&format!("&next_local_key={key}"));
        }
    }
    if let Some(key) = pins.active.proof_key(&token) {
        uri.push_str(&format!("&local_key={key}"));
    }
    Ok(json!({"pairing_uri":uri,"expires_at_ms":expires,"addr":addr,"pin":pins.active.pin}))
}

struct Advertisement(Child);
impl Drop for Advertisement {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn advertise(addr: SocketAddr) -> Result<Advertisement> {
    ensure!(!addr.ip().is_loopback(), "mDNS requires a LAN bind address");
    let (exe, mut args) = if cfg!(target_os = "macos") {
        ("dns-sd", vec!["-R", "Qiao Hub", "_qiao-hub._tcp", "local."])
    } else {
        ("avahi-publish-service", vec!["Qiao Hub", "_qiao-hub._tcp"])
    };
    let port = addr.port().to_string();
    args.push(&port);
    Ok(Advertisement(
        Command::new(exe)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .context("start mDNS service registration")?,
    ))
}

fn start(dir: &Path, bind: SocketAddr, mdns: bool) -> Result<Value> {
    let pins = Pins::load(dir)?;
    ensure!(
        pins.active.loopback_seed.is_none() || bind.ip().is_loopback(),
        "HMAC identity cannot bind to a network interface"
    );
    let listener = TcpListener::bind(bind).context("bind Hub listener")?;
    let addr = listener.local_addr()?;
    let _advertisement = mdns.then(|| advertise(addr)).transpose()?;
    network::save_json(&dir.join("listen.json"), &addr, true)?;
    let _ = network::save_json(
        &dir.join("hub.pid"),
        &HubRuntimePid {
            pid: std::process::id() as i32,
            addr: addr.to_string(),
            pin: pins.active.pin.clone(),
            advertise_mdns: mdns,
        },
        true,
    );
    println!(
        "{}",
        json!({"addr":addr,"pin":pins.active.pin,"advertise_mdns":mdns})
    );
    std::io::stdout().flush()?;
    let (sender, receiver) = mpsc::sync_channel(64);
    let receiver = Mutex::new(receiver);
    thread::scope(|scope| -> Result<()> {
        for _ in 0..16 {
            scope.spawn(|| {
                loop {
                    let next = receiver.lock().expect("Hub connection queue").recv();
                    let Ok(socket) = next else { break };
                    let _ = serve_connection(dir, socket);
                }
            });
        }
        for socket in listener.incoming() {
            let socket = socket?;
            socket.set_read_timeout(Some(Duration::from_secs(60)))?;
            socket.set_write_timeout(Some(Duration::from_secs(60)))?;
            let _ = sender.try_send(socket);
        }
        drop(sender);
        Ok(())
    })?;
    Ok(json!({"stopped":true}))
}

/// Serve a connected descriptor; the listener has already restricted local identities to loopback.
pub fn serve_connection<S: network::LocalChannel + AsRawFd>(
    dir: &Path,
    mut stream: S,
) -> Result<()> {
    let pins = Pins::load(dir)?;
    let identity = &pins.active;
    if let Some(seed) = &identity.loopback_seed {
        network::prove_server(&mut stream, seed, &identity.pin)?;
        serve_http(dir, &pins, stream)
    } else {
        let keys = dir.join(&identity.key_dir);
        serve_http(
            dir,
            &pins,
            network::tls::Stream::accept(stream, &keys.join("cert.pem"), &keys.join("key.pem"))?,
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    token: String,
    name: String,
    capabilities: Capabilities,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Heartbeat {
    capabilities: Capabilities,
    hb_seq: u64,
    rtt_ms: Option<u32>,
    cooldown_until_ms: Option<i64>,
    #[serde(default)]
    active_reservations: Vec<String>,
    #[serde(default)]
    tool_models: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobHeartbeat {
    claim_token: String,
    hb_seq: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobActivity {
    claim_token: String,
    observations: Vec<Observation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobComplete {
    claim_token: String,
    result: RemoteJobResult,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobStopped {
    claim_token: String,
    cleanup_status: qiao_protocol::lineage::CleanupStatus,
    containment_level: qiao_protocol::lineage::ContainmentLevel,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reserve {
    run_uuid: String,
    task_id: i64,
    #[serde(default = "first_attempt")]
    attempt: u32,
    #[serde(default)]
    redispatch_policy: qiao_protocol::placement::RedispatchPolicy,
}
fn first_attempt() -> u32 {
    1
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    reservation_id: String,
    stopped: Option<Stopped>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stopped {
    cleanup_status: qiao_protocol::lineage::CleanupStatus,
    containment_level: qiao_protocol::lineage::ContainmentLevel,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Register {
    reservation_id: String,
    receipt: Option<CheckReceipt>,
    bundle_digest: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportCoordScope {
    project_id: String,
    run_uuid: String,
    task_id: i64,
    #[serde(default = "first_attempt")]
    attempt: u32,
    #[serde(default)]
    expected_paths: Vec<String>,
    #[serde(default)]
    observed_paths: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AcquireCoordLease {
    project_id: String,
    resource_key: String,
    run_uuid: String,
    task_id: Option<i64>,
    #[serde(default = "default_hub_lease_ttl_ms")]
    ttl_ms: i64,
}
fn default_hub_lease_ttl_ms() -> i64 {
    120_000
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenewCoordLease {
    project_id: String,
    resource_key: String,
    fence_token: i64,
    #[serde(default = "default_hub_lease_ttl_ms")]
    ttl_ms: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseCoordLease {
    project_id: String,
    resource_key: String,
    fence_token: i64,
}

fn body<T: DeserializeOwned>(value: Value) -> Result<T> {
    Ok(serde_json::from_value(value)?)
}

fn parse_job_route(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/v1/jobs/")?;
    let (job_id, action) = rest.split_once('/')?;
    valid_job_id(job_id).then_some((job_id, action))
}

fn serve_http(dir: &Path, pins: &Pins, mut stream: impl Read + Write) -> Result<()> {
    enum Reply {
        Json(Value),
        Bytes(Vec<u8>),
    }
    let result: Result<Reply> = (|| {
        let msg = http::read_head_and_body(&mut stream, |line| {
            let mut parts = line.split(' ');
            let (m, p) = (parts.next(), parts.next());
            if m == Some("POST")
                && p.and_then(parse_job_route)
                    .is_some_and(|(_, act)| act == "bundle")
            {
                http::BUNDLE_LIMIT
            } else {
                http::BODY_LIMIT
            }
        })?;
        let mut parts = msg.line.split(' ');
        let (method, path) = (parts.next(), parts.next());
        ensure!(
            parts.next() == Some("HTTP/1.1") && parts.next().is_none(),
            "invalid HTTP request line"
        );
        let mut store = if method == Some("GET") {
            HubStore::open_read_only(dir)?.context("unauthorized node")?
        } else {
            HubStore::existing(dir).context("Hub has no enrollment registry")?
        };
        let now = now_ms();
        if (method, path) == (Some("POST"), Some("/v1/pair")) {
            let pair: Pair = serde_json::from_slice(&msg.body)?;
            let (id, bearer) = store.pair(&pair.token, &pair.name, &pair.capabilities, now)?;
            return Ok(Reply::Json(json!({
                "node_id": id,
                "bearer": bearer,
                "pin": pins.active.pin,
                "local_key": pins.active.proof_key(&bearer),
                "next_pin": pins.staged.as_ref().map(|p| &p.pin),
                "next_local_key": pins.staged.as_ref().and_then(|p| p.proof_key(&bearer))
            })));
        }

        let bearer = msg
            .headers
            .get("authorization")
            .and_then(|s| s.strip_prefix("Bearer "))
            .context("unauthorized node")?;
        let principal = store.authenticate(bearer)?;

        // Binary routes carry raw Git bundle bytes instead of a JSON object body.
        if let Some((job_id, action)) = path.and_then(parse_job_route) {
            if method == Some("GET") && action == "snapshot" {
                let claim_token = msg
                    .headers
                    .get("x-qiao-claim-token")
                    .map(String::as_str)
                    .context("invalid claim token")?;
                store.verify_job_snapshot_access(&principal, job_id, claim_token, now)?;
                let snap_path = job_dir(dir, job_id)?.join("snapshot.bundle");
                let data = qiao_sys::fs_private::read_regular_bounded(
                    &snap_path,
                    http::BUNDLE_LIMIT,
                )
                .context("unknown job")?;
                return Ok(Reply::Bytes(data));
            }
            if method == Some("POST") && action == "bundle" {
                let claim_token = msg
                    .headers
                    .get("x-qiao-claim-token")
                    .map(String::as_str)
                    .context("invalid claim token")?;
                ensure!(
                    !msg.body.is_empty() && msg.body.len() <= http::BUNDLE_LIMIT,
                    "invalid delta bundle size"
                );
                store.verify_job_snapshot_access(&principal, job_id, claim_token, now)?;
                let digest = sha256_hex(&msg.body);
                let jdir = job_dir(dir, job_id)?;
                qiao_sys::fs_private::create_private_dir_all(&jdir)?;
                let mut tmp = tempfile::Builder::new()
                    .prefix(".delta-")
                    .tempfile_in(&jdir)?;
                fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600))?;
                tmp.write_all(&msg.body)?;
                tmp.as_file().sync_all()?;
                tmp.persist(jdir.join("delta.bundle"))?;
                store.record_job_bundle(&principal, job_id, claim_token, &digest, now)?;
                return Ok(Reply::Json(json!({"bundle_sha256": digest})));
            }
        }

        let mut value = if msg.body.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&msg.body)?
        };
        let attrs = value.as_object_mut().context("expected JSON object")?;
        if let Some(id) = attrs.remove("node_id") {
            ensure!(
                id.as_str() == Some(principal.id()),
                "node principal mismatch"
            );
        }
        let json_out = match (method, path) {
            (Some("GET"), Some("/v1/nodes")) => {
                ensure!(attrs.is_empty(), "unexpected node listing fields");
                json!({"nodes": store.nodes(now)?})
            }
            (Some("POST"), Some("/v1/nodes/heartbeat")) => {
                let h: Heartbeat = body(value)?;
                store.heartbeat(
                    &principal,
                    &h.capabilities,
                    h.cooldown_until_ms,
                    h.rtt_ms,
                    &h.active_reservations,
                    now,
                )?;
                if !h.tool_models.is_empty() {
                    store.update_node_models(&principal, &h.tool_models, now)?;
                }
                json!({"node_id": principal.id(), "hb_seq": h.hb_seq, "ttl_remaining_ms": HEARTBEAT_TTL_MS})
            }
            (Some("POST"), Some("/v1/slots/reserve")) => {
                let r: Reserve = body(value)?;
                json!({"reservation_id": store.reserve(&principal, &r.run_uuid, r.task_id, r.attempt, r.redispatch_policy, now)?})
            }
            (Some("POST"), Some("/v1/slots/release")) => {
                let r: Release = body(value)?;
                store.release(
                    &principal,
                    &r.reservation_id,
                    r.stopped.map(|s| (s.cleanup_status, s.containment_level)),
                )?;
                json!({"released": true})
            }
            (Some("POST"), Some("/v1/receipts")) => {
                let r: Register = body(value)?;
                store.register(
                    &principal,
                    &r.reservation_id,
                    r.receipt.as_ref(),
                    r.bundle_digest.as_deref(),
                    now,
                )?;
                json!({"registered": true})
            }
            (Some("POST"), Some("/v1/jobs/poll")) => {
                ensure!(attrs.is_empty(), "unexpected job poll fields");
                let assignment = store.poll_next_job(&principal, now)?;
                json!({"job": assignment})
            }
            (Some("POST"), Some(p)) if parse_job_route(p).is_some() => {
                let (job_id, action) = parse_job_route(p).unwrap();
                match action {
                    "heartbeat" => {
                        let r: JobHeartbeat = body(value)?;
                        serde_json::to_value(store.heartbeat_job(
                            &principal,
                            job_id,
                            &r.claim_token,
                            r.hb_seq,
                            now,
                        )?)?
                    }
                    "activity" => {
                        let r: JobActivity = body(value)?;
                        let n = store.append_job_activity(
                            &principal,
                            job_id,
                            &r.claim_token,
                            &r.observations,
                            now,
                        )?;
                        json!({"recorded": n})
                    }
                    "complete" => {
                        let r: JobComplete = body(value)?;
                        let replayed = store.complete_job(
                            &principal,
                            job_id,
                            &r.claim_token,
                            &r.result,
                            now,
                        )?;
                        json!({"accepted": true, "replayed": replayed})
                    }
                    "stopped" => {
                        let r: JobStopped = body(value)?;
                        store.record_job_stopped(
                            &principal,
                            job_id,
                            &r.claim_token,
                            r.cleanup_status,
                            r.containment_level,
                            now,
                        )?;
                        json!({"stopped": true})
                    }
                    _ => bail!("unknown Hub operation"),
                }
            }
            (Some("POST"), Some("/v1/coord/scopes")) => {
                let r: ReportCoordScope = body(value)?;
                let rec = store.report_coord_scope(
                    &principal,
                    &r.project_id,
                    &r.run_uuid,
                    r.task_id,
                    r.attempt,
                    &r.expected_paths,
                    &r.observed_paths,
                    now,
                )?;
                serde_json::to_value(rec)?
            }
            (Some("GET"), Some(p)) if p.starts_with("/v1/coord/scopes/") => {
                let project_id = p.trim_start_matches("/v1/coord/scopes/");
                ensure!(attrs.is_empty(), "unexpected coord scopes listing fields");
                json!({"project_id": project_id, "scopes": store.list_coord_scopes(project_id)?})
            }
            (Some("POST"), Some("/v1/coord/leases/acquire")) => {
                let r: AcquireCoordLease = body(value)?;
                let rec = store.acquire_coord_lease(
                    &principal,
                    &r.project_id,
                    &r.resource_key,
                    &r.run_uuid,
                    r.task_id,
                    r.ttl_ms,
                    now,
                )?;
                serde_json::to_value(rec)?
            }
            (Some("POST"), Some("/v1/coord/leases/renew")) => {
                let r: RenewCoordLease = body(value)?;
                let rec = store.renew_coord_lease(
                    &principal,
                    &r.project_id,
                    &r.resource_key,
                    r.fence_token,
                    r.ttl_ms,
                    now,
                )?;
                serde_json::to_value(rec)?
            }
            (Some("POST"), Some("/v1/coord/leases/release")) => {
                let r: ReleaseCoordLease = body(value)?;
                store.release_coord_lease(
                    &principal,
                    &r.project_id,
                    &r.resource_key,
                    r.fence_token,
                    now,
                )?;
                json!({"released": true})
            }
            (Some("GET"), Some(p)) if p.starts_with("/v1/coord/leases/") => {
                let project_id = p.trim_start_matches("/v1/coord/leases/");
                ensure!(attrs.is_empty(), "unexpected coord leases listing fields");
                json!({"project_id": project_id, "leases": store.list_coord_leases(project_id, now)?})
            }
            _ => bail!("unknown Hub operation"),
        };
        Ok(Reply::Json(json_out))
    })();
    match result {
        Ok(Reply::Json(value)) => http::response(stream, "200 OK", &value),
        Ok(Reply::Bytes(bytes)) => {
            http::response_bytes(stream, "200 OK", "application/octet-stream", &bytes)
        }
        Err(e) => {
            let message = e.to_string();
            let status = match message.as_str() {
                "unauthorized node" => "401 Unauthorized",
                "node principal mismatch"
                | "invalid claim token"
                | "receipt principal or platform mismatch"
                | "unknown node reservation"
                | "lease principal mismatch" => "403 Forbidden",
                "reservation unavailable"
                | "node is offline, cooling down or at capacity"
                | "conflicting receipt replay"
                | "stale or expired job claim"
                | "uploaded bundle digest mismatch"
                | "lease unavailable"
                | "stale fence token" => "409 Conflict",
                "unknown Hub operation" | "unknown job" => "404 Not Found",
                _ => "400 Bad Request",
            };
            // Serde and SQLite errors can echo caller-controlled strings. Never reflect credentials.
            let public = if e.is::<serde_json::Error>() {
                "invalid Hub request"
            } else {
                &message
            };
            http::response(stream, status, &json!({"error": public}))
        }
    }
}

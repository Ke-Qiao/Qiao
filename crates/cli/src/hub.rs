//! Local control plane. Every authenticated handler receives a principal looked up from the
//! bearer; request bodies can only assert consistency with that principal.
mod identity;
use crate::network::{self, http, now_ms, state_dir};
use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use identity::Pins;
use qiao_core::hub_store::HubStore;
use qiao_protocol::hub::{Capabilities, CheckReceipt, HEARTBEAT_TTL_MS};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, mpsc},
    thread,
    time::Duration,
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
            } => start(&state_dir(dir.as_deref(), "Hub")?, bind, advertise_mdns),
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

pub fn nodes(dir: Option<&Path>) -> Result<Value> {
    Ok(json!({"nodes":HubStore::inspect(&state_dir(dir,"Hub")?,now_ms())?}))
}

/// Resolve the submitted task against this run's local slots and the shared online registry.
pub fn route(db: &Path, dir: Option<&Path>, task: i64) -> Result<Value> {
    let inbox = qiao_core::Inbox::open_read_only(db)?;
    let task = inbox.get(task)?;
    let (pool, placement, _) = inbox.node_placement(task.id)?;
    let now = now_ms();
    let mut candidates = HubStore::inspect(&state_dir(dir, "Hub")?, now)?;
    let (used, max) = inbox.local_slot_usage()?;
    let mut caps = crate::worker::capabilities(&Default::default(), 1)?;
    caps.max_concurrency = max;
    candidates.push(qiao_protocol::hub::HubNode {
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
    Ok(json!({"node":qiao_protocol::hub::select_best_node(&candidates,pool,&placement,now)}))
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
    println!(
        "{}",
        json!({"addr":addr,"pin":pins.active.pin,"advertise_mdns":mdns})
    );
    std::io::stdout().flush()?;
    let (sender, receiver) = mpsc::sync_channel(16);
    let receiver = Mutex::new(receiver);
    thread::scope(|scope| -> Result<()> {
        for _ in 0..8 {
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
            socket.set_read_timeout(Some(Duration::from_secs(8)))?;
            socket.set_write_timeout(Some(Duration::from_secs(8)))?;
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

fn serve_http(dir: &Path, pins: &Pins, mut stream: impl Read + Write) -> Result<()> {
    let result = (|| {
        let msg = http::read(&mut stream)?;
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
            return Ok(
                json!({"node_id":id,"bearer":bearer,"pin":pins.active.pin,"local_key":pins.active.proof_key(&bearer),
                    "next_pin":pins.staged.as_ref().map(|p|&p.pin),"next_local_key":pins.staged.as_ref().and_then(|p|p.proof_key(&bearer))}),
            );
        }

        let bearer = msg
            .headers
            .get("authorization")
            .and_then(|s| s.strip_prefix("Bearer "))
            .context("unauthorized node")?;
        let principal = store.authenticate(bearer)?;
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
        match (method, path) {
            (Some("GET"), Some("/v1/nodes")) => {
                ensure!(attrs.is_empty(), "unexpected node listing fields");
                Ok(json!({"nodes":store.nodes(now)?}))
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
                Ok(
                    json!({"node_id":principal.id(),"hb_seq":h.hb_seq,"ttl_remaining_ms":HEARTBEAT_TTL_MS}),
                )
            }
            (Some("POST"), Some("/v1/slots/reserve")) => {
                let r: Reserve = body(value)?;
                Ok(
                    json!({"reservation_id":store.reserve(&principal,&r.run_uuid,r.task_id,r.attempt,r.redispatch_policy,now)?}),
                )
            }
            (Some("POST"), Some("/v1/slots/release")) => {
                let r: Release = body(value)?;
                store.release(
                    &principal,
                    &r.reservation_id,
                    r.stopped.map(|s| (s.cleanup_status, s.containment_level)),
                )?;
                Ok(json!({"released":true}))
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
                Ok(json!({"registered":true}))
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
                Ok(serde_json::to_value(rec)?)
            }
            (Some("GET"), Some(p)) if p.starts_with("/v1/coord/scopes/") => {
                let project_id = p.trim_start_matches("/v1/coord/scopes/");
                ensure!(attrs.is_empty(), "unexpected coord scopes listing fields");
                Ok(json!({"project_id": project_id, "scopes": store.list_coord_scopes(project_id)?}))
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
                Ok(serde_json::to_value(rec)?)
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
                Ok(serde_json::to_value(rec)?)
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
                Ok(json!({"released":true}))
            }
            (Some("GET"), Some(p)) if p.starts_with("/v1/coord/leases/") => {
                let project_id = p.trim_start_matches("/v1/coord/leases/");
                ensure!(attrs.is_empty(), "unexpected coord leases listing fields");
                Ok(json!({"project_id": project_id, "leases": store.list_coord_leases(project_id, now)?}))
            }
            _ => bail!("unknown Hub operation"),
        }
    })();
    match result {
        Ok(value) => http::response(stream, "200 OK", &value),
        Err(e) => {
            let message = e.to_string();
            let status = match message.as_str() {
                "unauthorized node" => "401 Unauthorized",
                "node principal mismatch"
                | "receipt principal or platform mismatch"
                | "unknown node reservation"
                | "lease principal mismatch" => "403 Forbidden",
                "reservation unavailable"
                | "node is offline, cooling down or at capacity"
                | "conflicting receipt replay"
                | "lease unavailable"
                | "stale fence token" => "409 Conflict",
                "unknown Hub operation" => "404 Not Found",
                _ => "400 Bad Request",
            };
            // Serde and SQLite errors can echo caller-controlled strings. Never reflect credentials.
            let public = if e.is::<serde_json::Error>() {
                "invalid Hub request"
            } else {
                &message
            };
            http::response(stream, status, &json!({"error":public}))
        }
    }
}

//! Pair once, store the pinned endpoint and node bearer privately, then report capabilities
//! and execute jobs dispatched by the Control Hub.
pub mod exec;

use crate::{
    lan::{self, LanResponder, OfferListener},
    network::{self, Endpoint},
    relay::{self, LocalRelayProxy},
};
use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use qiao_protocol::{
    crypto::{constant_time_eq, random_hex},
    discovery::{
        ASSIST_PROTOCOL_VERSION, AssistOffer, AssistOfferReply, AssistWorkerMeta,
        DirectAssistPayload, LAN_DISCOVERY_PORT, LAN_PROTOCOL_VERSION, LanBeacon, LanOffer,
        LanOfferReply, RelayEndpointConfig, SignedAssistOffer, assist_passcode_verifier,
        compute_sas_code, encode_direct_assist_code, generate_assist_code, generate_passcode,
        verify_assist_offer,
    },
    hub::{
        Capabilities, RemoteJobAssignment, RemoteJobResult, hex_of_len, valid_label, valid_pin,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const DIRECT_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Transport abstraction allowing real TLS/HTTPS connections and sandboxed UnixStream tests
/// to execute the exact same Worker engine.
pub trait HubClient: Send + Sync {
    fn post_json(&self, ep: &Endpoint, path: &str, token: &str, body: &Value) -> Result<Value>;
    fn download_bytes(
        &self,
        ep: &Endpoint,
        path: &str,
        token: &str,
        claim_token: &str,
    ) -> Result<Vec<u8>>;
    fn upload_bytes(
        &self,
        ep: &Endpoint,
        path: &str,
        token: &str,
        claim_token: &str,
        bytes: &[u8],
    ) -> Result<Value>;
}

/// Default production Hub client using pinned TLS / loopback HMAC / Windows curl.exe.
#[derive(Clone, Copy, Default)]
pub struct NetworkHubClient;

impl HubClient for NetworkHubClient {
    fn post_json(&self, ep: &Endpoint, path: &str, token: &str, body: &Value) -> Result<Value> {
        network::exchange(ep, path, token, body)
    }

    fn download_bytes(
        &self,
        ep: &Endpoint,
        path: &str,
        token: &str,
        claim_token: &str,
    ) -> Result<Vec<u8>> {
        network::exchange_bytes_download(ep, path, token, claim_token)
    }

    fn upload_bytes(
        &self,
        ep: &Endpoint,
        path: &str,
        token: &str,
        claim_token: &str,
        bytes: &[u8],
    ) -> Result<Value> {
        network::exchange_bytes_upload(ep, path, token, claim_token, bytes)
    }
}

#[derive(Subcommand)]
pub enum CommandLine {
    /// Start a zero-command Worker: advertise on LAN, register Assist Code, pair, and run.
    Up {
        #[arg(long)]
        name: Option<String>,
        #[arg(long, value_delimiter = ',')]
        labels: Vec<String>,
        #[arg(long, default_value_t = 1)]
        max_concurrency: u32,
        /// Optional Relay server address (`host:port`) for cross-LAN Assist Code & NAT traversal.
        #[arg(long)]
        relay: Option<String>,
        /// Optional explicit reachable `host:port` to embed in the Direct Assist Code.
        #[arg(long)]
        advertise_addr: Option<String>,
        /// Skip interactive `[y/N]` confirmation prompt on LAN pairing offers.
        #[arg(long)]
        auto_approve: bool,
        /// Allow pairing to a new Hub even if `worker.json` already exists.
        #[arg(long)]
        re_pair: bool,
        /// Pair (if needed), send one heartbeat, and exit.
        #[arg(long)]
        once: bool,
        /// UDP port used for LAN discovery beacons and probes (default 7444).
        #[arg(long, default_value_t = LAN_DISCOVERY_PORT)]
        discovery_port: u16,
        /// Bind the pairing listener to localhost and skip LAN broadcasts and relay registration.
        #[arg(long, conflicts_with_all = ["relay", "advertise_addr"])]
        local_offers_only: bool,
        /// Emit newline-delimited JSON lifecycle events on stdout and read offer approvals from stdin.
        #[arg(long)]
        json_events: bool,
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    Pair {
        pairing_uri: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, value_delimiter = ',')]
        labels: Vec<String>,
        #[arg(long, default_value_t = 1)]
        max_concurrency: u32,
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    Connect {
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Send a single heartbeat and exit without polling for jobs.
        #[arg(long)]
        once: bool,
        /// Send one heartbeat, execute at most one queued job if present, then exit.
        #[arg(long)]
        poll_once: bool,
        /// Additional trusted SPKI pin for a staged certificate rotation.
        #[arg(long)]
        tls_pin: Vec<String>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
struct Credential {
    endpoint: Endpoint,
    node_id: String,
    bearer: String,
    labels: BTreeSet<String>,
    max_concurrency: u32,
}

#[derive(Clone, Serialize, Deserialize)]
struct DeviceIdentity {
    device_id: String,
}

#[derive(Clone, Debug)]
pub struct UpOptions {
    pub name: Option<String>,
    pub labels: Vec<String>,
    pub max_concurrency: u32,
    pub relay: Option<String>,
    pub advertise_addr: Option<String>,
    pub auto_approve: bool,
    pub re_pair: bool,
    pub once: bool,
    pub discovery_port: u16,
    pub local_offers_only: bool,
    pub json_events: bool,
    pub state_dir: Option<PathBuf>,
}

pub fn capabilities(labels: &BTreeSet<String>, max_concurrency: u32) -> Result<Capabilities> {
    qiao_protocol::hub::host::detect(labels, max_concurrency, |tool| {
        qiao_agents::executable(tool).is_some()
    })
}

pub fn load_or_create_device_id(dir: &Path) -> Result<String> {
    network::private_directory(dir)?;
    let path = dir.join("device.json");
    if path.try_exists()?
        && let Ok(existing) = network::read_json::<DeviceIdentity>(&path)
        && !existing.device_id.trim().is_empty()
    {
        return Ok(existing.device_id);
    }
    let device_id = format!("dev_{}", random_hex(8)?);
    network::save_json(
        &path,
        &DeviceIdentity {
            device_id: device_id.clone(),
        },
        true,
    )?;
    Ok(device_id)
}

fn default_worker_name(explicit: Option<String>) -> String {
    if let Some(name) = explicit
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        return name;
    }
    if let Ok(name) = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")) {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        let rc = unsafe { nix::libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(host) = std::str::from_utf8(&buf[..end]) {
                let trimmed = host.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_owned();
                }
            }
        }
    }
    "Qiao Worker".into()
}

fn tcp_reachable(addr: &str, timeout: Duration) -> bool {
    let Ok(addrs) = addr.to_socket_addrs() else {
        return false;
    };
    for sock in addrs {
        if TcpStream::connect_timeout(&sock, timeout).is_ok() {
            return true;
        }
    }
    false
}

#[derive(Clone)]
struct EventEmitter {
    json_events: bool,
    lock: Arc<Mutex<()>>,
}

impl EventEmitter {
    fn new(json_events: bool) -> Self {
        Self {
            json_events,
            lock: Arc::new(Mutex::new(())),
        }
    }

    fn emit(&self, event: &Value) {
        if !self.json_events {
            return;
        }
        let _guard = self.lock.lock().expect("stdout event lock");
        if let Ok(line) = serde_json::to_string(event) {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
        }
    }

    fn emit_error(&self, message: impl AsRef<str>) {
        if self.json_events {
            self.emit(&json!({
                "event": "error",
                "message": message.as_ref(),
            }));
        } else {
            eprintln!("{}", message.as_ref());
        }
    }

    fn emit_relay_unavailable(&self, message: impl AsRef<str>) {
        if self.json_events {
            self.emit(&json!({
                "event": "error",
                "message": message.as_ref(),
                "relay_unavailable": true,
            }));
        } else {
            self.emit_error(message);
        }
    }

    fn emit_jobs(&self, active: usize, finished_ok: Option<bool>) {
        if self.json_events {
            self.emit(&json!({
                "event": "jobs",
                "active": active,
                "finished_ok": finished_ok,
            }));
        }
    }
}

#[derive(Deserialize)]
struct StdinOfferDecision {
    offer_id: String,
    approve: bool,
    #[serde(default)]
    reason: Option<String>,
}

fn prompt_lan_offer_json(
    emitter: &EventEmitter,
    hub_name: &str,
    hub_addr: &str,
    sas_code: &str,
) -> Result<(bool, Option<String>)> {
    let offer_id = format!("off_{}", random_hex(8)?);
    emitter.emit(&json!({
        "event": "offer_pending",
        "offer_id": offer_id,
        "mode": "lan",
        "hub_name": hub_name,
        "hub_addr": hub_addr,
        "sas_code": sas_code,
    }));

    let mut line = String::new();
    let n = match std::io::stdin().read_line(&mut line) {
        Ok(n) => n,
        Err(_) => return Ok((false, Some("failed to read offer decision from stdin".into()))),
    };
    if n == 0 {
        return Ok((false, Some("stdin closed before offer decision".into())));
    }
    let decision: StdinOfferDecision = match serde_json::from_str(line.trim()) {
        Ok(d) => d,
        Err(_) => return Ok((false, Some("invalid JSON offer decision".into()))),
    };
    if decision.offer_id != offer_id {
        return Ok((false, Some("mismatched offer_id in decision".into())));
    }
    if decision.approve {
        Ok((true, None))
    } else {
        Ok((
            false,
            decision
                .reason
                .filter(|r| !r.trim().is_empty())
                .or_else(|| Some("declined by operator".into())),
        ))
    }
}

fn prompt_lan_offer_tty(hub_name: &str, hub_addr: &str, sas_code: &str) -> (bool, Option<String>) {
    eprintln!();
    eprintln!("收到局域网配对请求:");
    eprintln!("  控制端: {hub_name} ({hub_addr})");
    eprintln!("  核对码: {sas_code}");
    eprint!("确认与该控制端配对并允许接收任务？[y/N]: ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return (false, Some("failed to read terminal confirmation".into()));
    }
    if matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        (true, None)
    } else {
        (false, Some("declined by operator".into()))
    }
}

impl CommandLine {
    /// Returns true when this subcommand streams NDJSON events directly to stdout
    /// and therefore must not have a trailing pretty-printed summary appended by `main`.
    pub fn streams_stdout(&self) -> bool {
        matches!(self, Self::Up { json_events: true, .. })
    }

    pub fn run(self) -> Result<Value> {
        match self {
            Self::Up {
                name,
                labels,
                max_concurrency,
                relay,
                advertise_addr,
                auto_approve,
                re_pair,
                once,
                discovery_port,
                local_offers_only,
                json_events,
                state_dir,
            } => up(UpOptions {
                name,
                labels,
                max_concurrency,
                relay,
                advertise_addr,
                auto_approve,
                re_pair,
                once,
                discovery_port,
                local_offers_only,
                json_events,
                state_dir,
            }),
            Self::Pair {
                pairing_uri,
                name,
                labels,
                max_concurrency,
                state_dir,
            } => {
                let dir = network::state_dir(state_dir.as_deref(), "Worker")?;
                let name = default_worker_name(name);
                pair_with(
                    &dir,
                    &pairing_uri,
                    &name,
                    labels.into_iter().collect(),
                    max_concurrency,
                    network::exchange,
                )
            }
            Self::Connect {
                state_dir,
                once,
                poll_once,
                tls_pin,
            } => {
                let dir = network::state_dir(state_dir.as_deref(), "Worker")?;
                let mut worker = Session::load(&dir, &tls_pin)?;
                let client = Arc::new(NetworkHubClient);
                if once {
                    let (result, _) = worker.heartbeat_with(network::exchange)?;
                    return Ok(result);
                }
                if poll_once {
                    let (hb, _) = worker.heartbeat_with(network::exchange)?;
                    let executed = worker.poll_and_execute_once(client)?;
                    return Ok(json!({
                        "heartbeat": hb,
                        "executed": executed.is_some(),
                        "result": executed,
                    }));
                }
                worker.serve_forever(client)
            }
        }
    }
}

struct PairedOutcome {
    summary: Value,
    node_id: String,
    hub_addr: String,
    mode: &'static str,
    sas_code: String,
    from_relay: bool,
}

fn format_direct_addr(explicit: Option<&str>, offer_port: u16) -> (String, String) {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.parse::<SocketAddr>().is_ok()
            || (raw.contains(':') && !raw.starts_with('[') && raw.matches(':').count() == 1)
            || raw.contains("]:")
        {
            let lan_ip = raw
                .rsplit_once(':')
                .map(|(h, _)| h.trim_matches(['[', ']']).to_owned())
                .unwrap_or_else(|| raw.to_owned());
            return (lan_ip, raw.to_owned());
        }
        let formatted = if raw.contains(':') {
            format!("[{raw}]:{offer_port}")
        } else {
            format!("{raw}:{offer_port}")
        };
        return (raw.to_owned(), formatted);
    }
    let lan_ip = lan::detect_lan_ip_for("").unwrap_or_else(|| "127.0.0.1".to_owned());
    let formatted = if lan_ip.contains(':') {
        format!("[{lan_ip}]:{offer_port}")
    } else {
        format!("{lan_ip}:{offer_port}")
    };
    (lan_ip, formatted)
}

fn start_discovery(
    local_only: bool,
    port: u16,
    beacon: Arc<Mutex<LanBeacon>>,
    emitter: &EventEmitter,
) -> Option<LanResponder> {
    if local_only {
        return None;
    }
    match LanResponder::start_shared(port, beacon) {
        Ok(responder) => Some(responder),
        Err(err) => {
            emitter.emit_error(format!("LAN discovery UDP port {port} unavailable: {err}"));
            None
        }
    }
}

pub fn up(opts: UpOptions) -> Result<Value> {
    let dir = network::state_dir(opts.state_dir.as_deref(), "Worker")?;
    network::private_directory(&dir)?;
    let device_id = load_or_create_device_id(&dir)?;
    let worker_name = default_worker_name(opts.name);
    let label_set: BTreeSet<String> = opts
        .labels
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let caps = capabilities(&label_set, opts.max_concurrency)?;
    let emitter = EventEmitter::new(opts.json_events);
    let relay_addr = opts
        .relay
        .or_else(|| std::env::var("QIAO_RELAY_ADDR").ok())
        .filter(|_| !opts.local_offers_only)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let worker_file = dir.join("worker.json");
    if worker_file.try_exists()? && !opts.re_pair {
        let mut session = Session::load(&dir, &[])?;
        let first_pin = session.first_pin().map(str::to_owned);
        let beacon = LanBeacon {
            version: LAN_PROTOCOL_VERSION.to_owned(),
            device_id: device_id.clone(),
            name: worker_name.clone(),
            os: caps.os,
            arch: caps.arch,
            tools: caps.tools.iter().cloned().collect(),
            labels: caps.labels.iter().cloned().collect(),
            max_concurrency: opts.max_concurrency,
            offer_port: 0,
            nonce: random_hex(16)?,
            already_paired: true,
            paired_hub_pin: first_pin,
            timestamp_ms: network::now_ms(),
        };
        let responder = start_discovery(
            opts.local_offers_only,
            opts.discovery_port,
            Arc::new(Mutex::new(beacon)),
            &emitter,
        );
        let lan_ip = if opts.local_offers_only {
            Ipv4Addr::LOCALHOST.to_string()
        } else {
            lan::detect_lan_ip_for("").unwrap_or_else(|| "127.0.0.1".to_owned())
        };
        emitter.emit(&json!({
            "event": "ready",
            "device_id": device_id,
            "name": worker_name,
            "os": caps.os,
            "arch": caps.arch,
            "offer_port": 0,
            "lan_ip": lan_ip,
            "lan_discovery": responder.is_some(),
            "direct_assist_code": "",
            "assist_code": Value::Null,
            "passcode": Value::Null,
            "relay_addr": session.relay_addr(),
            "already_paired": true,
        }));
        if !opts.json_events {
            eprintln!(
                "Qiao Worker 已就绪: {worker_name} (node_id={}, 已配对)",
                session.node_id()
            );
            let _ = std::io::stderr().flush();
        }
        let client = Arc::new(NetworkHubClient);
        if opts.once {
            let (hb, _) = session.heartbeat_with(network::exchange)?;
            emitter.emit(&json!({
                "event": "connected",
                "node_id": session.node_id(),
                "online": true,
                "rtt_ms": session.rtt_ms(),
                "relayed": session.is_using_relay(),
            }));
            return Ok(hb);
        }
        return session.serve_forever_with_emitter(client, emitter);
    }

    // Unpaired (or --re-pair) standby flow.
    let worker_nonce = random_hex(16)?;
    let passcode = generate_passcode()?;

    let shared_beacon = Arc::new(Mutex::new(LanBeacon {
        version: LAN_PROTOCOL_VERSION.to_owned(),
        device_id: device_id.clone(),
        name: worker_name.clone(),
        os: caps.os,
        arch: caps.arch,
        tools: caps.tools.iter().cloned().collect(),
        labels: caps.labels.iter().cloned().collect(),
        max_concurrency: opts.max_concurrency,
        offer_port: 0,
        nonce: worker_nonce.clone(),
        already_paired: false,
        paired_hub_pin: None,
        timestamp_ms: network::now_ms(),
    }));

    let pairing_done = Arc::new(Mutex::new(false));
    let (paired_tx, paired_rx) = mpsc::sync_channel::<PairedOutcome>(1);

    // 1. LAN Offer handler.
    let on_lan_offer = {
        let dir = dir.clone();
        let worker_name = worker_name.clone();
        let label_set = label_set.clone();
        let worker_nonce = worker_nonce.clone();
        let pairing_done = Arc::clone(&pairing_done);
        let paired_tx = paired_tx.clone();
        let emitter = emitter.clone();
        let auto_approve = opts.auto_approve;
        let re_pair = opts.re_pair;
        let max_concurrency = opts.max_concurrency;
        Arc::new(move |offer: LanOffer| -> Result<LanOfferReply> {
            let mut done = pairing_done.lock().expect("pairing gate lock");
            if *done {
                return Ok(LanOfferReply {
                    accepted: false,
                    node_id: None,
                    name: None,
                    reason: Some("worker already paired".into()),
                });
            }
            if offer.version != LAN_PROTOCOL_VERSION {
                return Ok(LanOfferReply {
                    accepted: false,
                    node_id: None,
                    name: None,
                    reason: Some("unsupported LAN offer version".into()),
                });
            }
            if offer.expires_at_ms <= network::now_ms() {
                return Ok(LanOfferReply {
                    accepted: false,
                    node_id: None,
                    name: None,
                    reason: Some("LAN offer expired".into()),
                });
            }
            let expected_sas =
                compute_sas_code(&offer.hub_pin, &worker_nonce, &offer.enroll_token);
            if !constant_time_eq(offer.sas_code.trim().as_bytes(), expected_sas.as_bytes()) {
                return Ok(LanOfferReply {
                    accepted: false,
                    node_id: None,
                    name: None,
                    reason: Some("SAS verification code mismatch".into()),
                });
            }
            if !auto_approve {
                let (approved, reason) = if emitter.json_events {
                    prompt_lan_offer_json(&emitter, &offer.hub_name, &offer.hub_addr, &expected_sas)?
                } else {
                    prompt_lan_offer_tty(&offer.hub_name, &offer.hub_addr, &expected_sas)
                };
                if !approved {
                    return Ok(LanOfferReply {
                        accepted: false,
                        node_id: None,
                        name: None,
                        reason,
                    });
                }
            }

            let mut pins = vec![offer.hub_pin.clone()];
            if let Some(next) = offer.next_pin.clone() {
                pins.push(next);
            }
            let endpoint = Endpoint {
                addr: offer.hub_addr.clone(),
                pins,
                local_key: offer.local_key.clone(),
                next_local_key: offer.next_local_key.clone(),
                relay: None,
            };
            let summary = pair_endpoint_with(
                &dir,
                &endpoint,
                endpoint.clone(),
                &offer.enroll_token,
                &worker_name,
                label_set.clone(),
                max_concurrency,
                re_pair,
                network::exchange,
            )?;
            let node_id = summary["node_id"]
                .as_str()
                .context("missing node_id from pair")?
                .to_owned();
            *done = true;
            let _ = paired_tx.try_send(PairedOutcome {
                summary,
                node_id: node_id.clone(),
                hub_addr: offer.hub_addr,
                mode: "lan",
                sas_code: expected_sas,
                from_relay: false,
            });
            Ok(LanOfferReply {
                accepted: true,
                node_id: Some(node_id),
                name: Some(worker_name.clone()),
                reason: None,
            })
        })
    };

    // 2. Direct Assist Offer handler (HMAC-authenticated against local passcode).
    let on_direct_assist = {
        let dir = dir.clone();
        let worker_name = worker_name.clone();
        let label_set = label_set.clone();
        let passcode = passcode.clone();
        let worker_nonce = worker_nonce.clone();
        let pairing_done = Arc::clone(&pairing_done);
        let paired_tx = paired_tx.clone();
        let re_pair = opts.re_pair;
        let max_concurrency = opts.max_concurrency;
        Arc::new(move |signed: SignedAssistOffer| -> Result<AssistOfferReply> {
            handle_signed_assist_offer(
                &dir,
                &worker_name,
                &label_set,
                max_concurrency,
                re_pair,
                &passcode,
                &worker_nonce,
                "direct",
                false,
                &pairing_done,
                &paired_tx,
                signed,
            )
        })
    };

    let bind_ip = if opts.local_offers_only {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    let offer_listener = OfferListener::start(
        SocketAddr::from((bind_ip, 0)),
        Arc::clone(&shared_beacon),
        on_lan_offer,
        on_direct_assist,
    )?;
    let offer_port = offer_listener.port();
    if let Ok(mut b) = shared_beacon.lock() {
        b.offer_port = offer_port;
    }

    let lan_responder = start_discovery(
        opts.local_offers_only,
        opts.discovery_port,
        Arc::clone(&shared_beacon),
        &emitter,
    );

    let advertise = if opts.local_offers_only {
        Some("127.0.0.1")
    } else {
        opts.advertise_addr.as_deref()
    };
    let (lan_ip, direct_addr) = format_direct_addr(advertise, offer_port);
    let direct_assist_code = encode_direct_assist_code(&DirectAssistPayload {
        addr: direct_addr,
        device_id: device_id.clone(),
        nonce: worker_nonce.clone(),
        passcode: passcode.clone(),
    })?;

    // 3. Optional Relay Assist Code registration thread.
    let relay_stop = Arc::new(AtomicBool::new(false));
    let mut registered_assist_code: Option<String> = None;
    let mut relay_thread: Option<thread::JoinHandle<()>> = None;

    if let Some(ref r_addr) = relay_addr {
        let code = generate_assist_code()?;
        let verifier = assist_passcode_verifier(&code, &passcode);
        let meta = AssistWorkerMeta {
            device_id: device_id.clone(),
            name: worker_name.clone(),
            os: caps.os,
            arch: caps.arch,
            tools: caps.tools.iter().cloned().collect(),
            labels: caps.labels.iter().cloned().collect(),
            max_concurrency: opts.max_concurrency,
        };
        let (reg_tx, reg_rx) = mpsc::sync_channel::<Result<String, String>>(1);
        let registered_flag = Arc::new(AtomicBool::new(false));
        let registered_bg = Arc::clone(&registered_flag);
        let r_addr_bg = r_addr.clone();
        let code_bg = code.clone();
        let verifier_bg = verifier;
        let passcode_bg = passcode.clone();
        let dir_bg = dir.clone();
        let worker_name_bg = worker_name.clone();
        let label_set_bg = label_set.clone();
        let pairing_done_bg = Arc::clone(&pairing_done);
        let paired_tx_bg = paired_tx.clone();
        let relay_stop_bg = Arc::clone(&relay_stop);
        let emitter_bg = emitter.clone();
        let re_pair = opts.re_pair;
        let max_concurrency = opts.max_concurrency;

        let handle = thread::spawn(move || {
            let code_for_offer = code_bg.clone();
            let reg_tx_ok = reg_tx.clone();
            let registered_on_ok = Arc::clone(&registered_bg);
            let res = relay::register_assist_with_code_and_wait(
                &r_addr_bg,
                &code_bg,
                &verifier_bg,
                &meta,
                move |assigned_code, _| {
                    registered_on_ok.store(true, Ordering::SeqCst);
                    let _ = reg_tx_ok.try_send(Ok(assigned_code.to_owned()));
                },
                move |signed| {
                    handle_signed_assist_offer(
                        &dir_bg,
                        &worker_name_bg,
                        &label_set_bg,
                        max_concurrency,
                        re_pair,
                        &passcode_bg,
                        &code_for_offer,
                        "relay",
                        true,
                        &pairing_done_bg,
                        &paired_tx_bg,
                        signed,
                    )
                },
                &relay_stop_bg,
            );
            match res {
                Ok(Some(reply)) => {
                    if !reply.accepted && !relay_stop_bg.load(Ordering::SeqCst) {
                        let reason = reply.reason.as_deref().unwrap_or("rejected by worker");
                        emitter_bg.emit_relay_unavailable(format!(
                            "Relay assist offer rejected ({reason}); assist code consumed — restart `qiao worker up` to obtain a new code"
                        ));
                    }
                }
                Ok(None) => {
                    if !relay_stop_bg.load(Ordering::SeqCst) {
                        emitter_bg.emit_relay_unavailable(
                            "Relay assist code expired or invalidated; restart `qiao worker up` to obtain a new code",
                        );
                    }
                }
                Err(err) => {
                    if relay_stop_bg.load(Ordering::SeqCst) {
                        return;
                    }
                    if registered_bg.load(Ordering::SeqCst) {
                        // The main thread only consumes the first registration result.
                        emitter_bg.emit_relay_unavailable(format!(
                            "Relay assist session lost ({r_addr_bg}): {err}"
                        ));
                    } else {
                        let msg = format!("Relay assist registration failed ({r_addr_bg}): {err}");
                        if reg_tx.try_send(Err(msg.clone())).is_err() {
                            emitter_bg.emit_error(msg);
                        }
                    }
                }
            }
        });
        relay_thread = Some(handle);

        match reg_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(assigned)) => {
                registered_assist_code = Some(assigned);
            }
            Ok(Err(msg)) => {
                emitter.emit_error(msg);
            }
            Err(_) => {
                emitter.emit_error(format!(
                    "Relay assist registration timed out waiting for {r_addr}"
                ));
            }
        }
    }

    // Emit ready event / print human-readable standby banner.
    let reported_passcode = registered_assist_code.as_ref().map(|_| passcode.as_str());
    let reported_relay = registered_assist_code
        .as_ref()
        .and(relay_addr.as_deref());
    emitter.emit(&json!({
        "event": "ready",
        "device_id": device_id,
        "name": worker_name,
        "os": caps.os,
        "arch": caps.arch,
        "offer_port": offer_port,
        "lan_ip": lan_ip,
        "lan_discovery": lan_responder.is_some(),
        "direct_assist_code": direct_assist_code,
        "assist_code": registered_assist_code,
        "passcode": reported_passcode,
        "relay_addr": reported_relay,
        "already_paired": false,
    }));

    if !opts.json_events {
        eprintln!("============================================================");
        eprintln!(
            "Qiao Worker 已启动: {worker_name} ({:?}/{:?}, device={device_id})",
            caps.os, caps.arch
        );
        if lan_responder.is_some() {
            eprintln!(
                "  [同 Wi-Fi 局域网] UDP :{} / Offer TCP :{} — 在控制端「工作机 → 扫描附近机器」选择本机即可连接",
                opts.discovery_port, offer_port
            );
        } else {
            eprintln!("  [配对监听] {bind_ip}:{offer_port}，局域网发现未开启");
        }
        if let (Some(code), Some(r_addr)) = (&registered_assist_code, &relay_addr) {
            let digits_only: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
            eprintln!("  [跨网协助码 (Relay: {r_addr})]");
            eprintln!(
                "  协助码: {code}  安全码: {passcode}  (完整码: QIAO-{digits_only}-{passcode})"
            );
        }
        eprintln!("  [直连协助码 (局域网/VPN/Tailscale)]");
        eprintln!("  直连码: {direct_assist_code}");
        eprintln!("等待控制端连接...");
        eprintln!("============================================================");
        let _ = std::io::stderr().flush();
    }

    // Wait for first accepted pairing from LAN, Direct Assist, or Relay Assist.
    let outcome = paired_rx
        .recv()
        .context("pairing channel closed before receiving an accepted offer")?;

    // Ensure reply frames flush completely before stopping listeners or exiting (--once).
    if outcome.from_relay {
        // Relay registration thread exits immediately after writing offer_reply.
        if let Some(handle) = relay_thread.take() {
            let _ = handle.join();
        }
        drop(offer_listener);
    } else {
        // OfferListener::drop drains in-flight TCP offer reply writes.
        drop(offer_listener);
        relay_stop.store(true, Ordering::SeqCst);
        if let Some(handle) = relay_thread.take() {
            let _ = handle.join();
        }
    }

    let mut session = Session::load(&dir, &[])?;
    let first_pin = session.first_pin().map(str::to_owned);
    if let Some(ref responder) = lan_responder {
        responder.update_beacon_with(|b| {
            b.already_paired = true;
            b.paired_hub_pin = first_pin.clone();
            b.offer_port = 0;
        });
    }

    emitter.emit(&json!({
        "event": "paired",
        "node_id": outcome.node_id,
        "hub_addr": outcome.hub_addr,
        "mode": outcome.mode,
        "sas_code": outcome.sas_code,
    }));
    if !opts.json_events {
        eprintln!(
            "配对成功！节点 ID: {} (mode={}, 核对码={})，正在建立心跳连接...",
            outcome.node_id, outcome.mode, outcome.sas_code
        );
        let _ = std::io::stderr().flush();
    }

    let client = Arc::new(NetworkHubClient);
    if opts.once {
        let (hb, _) = session.heartbeat_with(network::exchange)?;
        emitter.emit(&json!({
            "event": "connected",
            "node_id": session.node_id(),
            "online": true,
            "rtt_ms": session.rtt_ms(),
            "relayed": session.is_using_relay(),
        }));
        return Ok(json!({
            "paired": outcome.summary,
            "heartbeat": hb,
        }));
    }

    let _keep_responder = lan_responder;
    session.serve_forever_with_emitter(client, emitter)
}

#[allow(clippy::too_many_arguments)]
fn handle_signed_assist_offer(
    dir: &Path,
    worker_name: &str,
    label_set: &BTreeSet<String>,
    max_concurrency: u32,
    re_pair: bool,
    passcode: &str,
    sas_nonce: &str,
    mode: &'static str,
    from_relay: bool,
    pairing_done: &Mutex<bool>,
    paired_tx: &mpsc::SyncSender<PairedOutcome>,
    signed: SignedAssistOffer,
) -> Result<AssistOfferReply> {
    let mut done = pairing_done.lock().expect("pairing gate lock");
    if *done {
        return Ok(AssistOfferReply {
            accepted: false,
            node_id: None,
            name: None,
            reason: Some("worker already paired".into()),
        });
    }
    if signed.offer.version != ASSIST_PROTOCOL_VERSION {
        return Ok(AssistOfferReply {
            accepted: false,
            node_id: None,
            name: None,
            reason: Some("unsupported assist offer version".into()),
        });
    }
    if signed.offer.expires_at_ms <= network::now_ms() {
        return Ok(AssistOfferReply {
            accepted: false,
            node_id: None,
            name: None,
            reason: Some("assist offer expired".into()),
        });
    }
    if !verify_assist_offer(passcode, &signed)? {
        return Ok(AssistOfferReply {
            accepted: false,
            node_id: None,
            name: None,
            reason: Some("invalid assist offer HMAC proof".into()),
        });
    }
    let expected_sas = compute_sas_code(
        &signed.offer.hub_pin,
        sas_nonce,
        &signed.offer.enroll_token,
    );
    if !constant_time_eq(signed.offer.sas_code.trim().as_bytes(), expected_sas.as_bytes()) {
        return Ok(AssistOfferReply {
            accepted: false,
            node_id: None,
            name: None,
            reason: Some("assist offer SAS mismatch".into()),
        });
    }

    let summary = pair_from_assist_offer(
        dir,
        &signed.offer,
        worker_name,
        label_set,
        max_concurrency,
        re_pair,
    )?;
    let node_id = summary["node_id"]
        .as_str()
        .context("missing node_id from assist pair")?
        .to_owned();
    let hub_addr = signed
        .offer
        .direct_addrs
        .first()
        .cloned()
        .or_else(|| signed.offer.relay_addr.clone())
        .unwrap_or_default();
    *done = true;
    let _ = paired_tx.try_send(PairedOutcome {
        summary,
        node_id: node_id.clone(),
        hub_addr,
        mode,
        sas_code: expected_sas,
        from_relay,
    });
    Ok(AssistOfferReply {
        accepted: true,
        node_id: Some(node_id),
        name: Some(worker_name.to_owned()),
        reason: None,
    })
}

pub fn pair_from_assist_offer(
    dir: &Path,
    offer: &AssistOffer,
    name: &str,
    labels: &BTreeSet<String>,
    max: u32,
    replace_existing: bool,
) -> Result<Value> {
    let mut pins = vec![offer.hub_pin.clone()];
    if let Some(next) = offer.next_pin.clone() {
        pins.push(next);
    }
    let relay_cfg = match (&offer.relay_addr, &offer.tunnel_token) {
        (Some(r_addr), Some(token))
            if !r_addr.trim().is_empty() && !token.trim().is_empty() =>
        {
            Some(RelayEndpointConfig {
                relay_addr: r_addr.clone(),
                hub_id: offer.hub_id.clone(),
                tunnel_token: token.clone(),
            })
        }
        _ => None,
    };

    let force_relay = std::env::var("QIAO_FORCE_RELAY").as_deref() == Ok("1");
    let mut last_err = None;
    if !force_relay {
        for addr in &offer.direct_addrs {
            if addr.trim().is_empty() {
                continue;
            }
            if !tcp_reachable(addr, DIRECT_PROBE_TIMEOUT) {
                continue;
            }
            let ep = Endpoint {
                addr: addr.clone(),
                pins: pins.clone(),
                local_key: offer.local_key.clone(),
                next_local_key: offer.next_local_key.clone(),
                relay: relay_cfg.clone(),
            };
            match pair_endpoint_with(
                dir,
                &ep,
                ep.clone(),
                &offer.enroll_token,
                name,
                labels.clone(),
                max,
                replace_existing,
                network::exchange,
            ) {
                Ok(val) => return Ok(val),
                Err(err) => last_err = Some(err),
            }
        }
    }

    if let Some(rcfg) = relay_cfg {
        let proxy = LocalRelayProxy::from_config(&rcfg)?;
        let transport_ep = Endpoint {
            addr: proxy.local_addr(),
            pins: pins.clone(),
            local_key: None,
            next_local_key: None,
            relay: Some(rcfg.clone()),
        };
        let persist_ep = Endpoint {
            addr: offer.direct_addrs.first().cloned().unwrap_or_default(),
            pins,
            local_key: None,
            next_local_key: None,
            relay: Some(rcfg),
        };
        return pair_endpoint_with(
            dir,
            &transport_ep,
            persist_ep,
            &offer.enroll_token,
            name,
            labels.clone(),
            max,
            replace_existing,
            network::exchange,
        );
    }

    if let Some(err) = last_err {
        return Err(err);
    }
    bail!("no reachable Hub direct address or Relay endpoint in assist offer")
}

#[allow(clippy::too_many_arguments)]
pub fn pair_endpoint_with(
    dir: &Path,
    transport_endpoint: &Endpoint,
    mut persist_endpoint: Endpoint,
    token: &str,
    name: &str,
    labels: BTreeSet<String>,
    max: u32,
    replace_existing: bool,
    mut exchange: impl FnMut(&Endpoint, &str, &str, &Value) -> Result<Value>,
) -> Result<Value> {
    transport_endpoint.validate()?;
    persist_endpoint.validate()?;
    let caps = capabilities(&labels, max)?;
    let file = dir.join("worker.json");
    network::private_directory(dir)?;
    // Serialize concurrent pair attempts before either consumes its one-time enrollment.
    let mut lock = std::fs::OpenOptions::new();
    lock.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock.mode(0o600).custom_flags(nix::libc::O_NOFOLLOW);
    }
    let lock = lock.open(dir.join("pair.lock"))?;
    lock.lock()?;
    if !replace_existing {
        ensure!(
            !file.try_exists()?,
            "worker already paired in this state directory"
        );
    }
    let reply = exchange(
        transport_endpoint,
        "/v1/pair",
        token,
        &json!({"token":token,"name":name,"capabilities":caps}),
    )?;
    let node_id = reply["node_id"]
        .as_str()
        .filter(|s| valid_label(s))
        .context("invalid paired node ID")?
        .to_owned();
    let bearer = reply["bearer"]
        .as_str()
        .filter(|s| s.strip_prefix("qnode_").is_some_and(|h| hex_of_len(h, 64)))
        .context("invalid node credential")?
        .to_owned();
    if transport_endpoint.local_key.is_some() {
        let active = reply["pin"].as_str().context("missing loopback pin")?;
        ensure!(
            persist_endpoint.pins.iter().any(|p| p == active),
            "unknown loopback identity"
        );
        let second = reply["next_pin"]
            .as_str()
            .filter(|p| persist_endpoint.pins.iter().any(|known| known == p));
        persist_endpoint.pins = std::iter::once(active)
            .chain(second)
            .map(str::to_owned)
            .collect();
        persist_endpoint.next_local_key = second
            .map(|_| {
                reply["next_local_key"]
                    .as_str()
                    .filter(|s| hex_of_len(s, 64))
                    .map(str::to_owned)
                    .context("invalid staged node proof key")
            })
            .transpose()?;
        persist_endpoint.local_key = Some(
            reply["local_key"]
                .as_str()
                .filter(|s| hex_of_len(s, 64))
                .context("invalid node proof key")?
                .into(),
        );
    }
    let cred = Credential {
        endpoint: persist_endpoint,
        node_id,
        bearer,
        labels,
        max_concurrency: max,
    };
    network::save_json(&file, &cred, replace_existing)?;
    Ok(json!({"node_id":cred.node_id,"name":name,"pins":cred.endpoint.pins,"paired":true}))
}

pub fn pair_with(
    dir: &Path,
    uri: &str,
    name: &str,
    labels: BTreeSet<String>,
    max: u32,
    exchange: impl FnMut(&Endpoint, &str, &str, &Value) -> Result<Value>,
) -> Result<Value> {
    let (endpoint, token) = network::parse_uri(uri)?;
    pair_endpoint_with(
        dir,
        &endpoint,
        endpoint.clone(),
        &token,
        name,
        labels,
        max,
        false,
        exchange,
    )
}

pub struct Session {
    credential: Credential,
    seq: u64,
    rtt_ms: Option<u32>,
    cached_models: BTreeMap<String, Vec<String>>,
    models_probed_at: Option<Instant>,
    active_relay_proxy: Option<LocalRelayProxy>,
    direct_reachable: Option<bool>,
}

impl Session {
    pub fn load(dir: &Path, pins: &[String]) -> Result<Self> {
        let mut credential: Credential = network::read_json(&dir.join("worker.json"))?;
        for pin in pins {
            ensure!(valid_pin(pin), "invalid rotation pin");
            if !credential.endpoint.pins.contains(pin) {
                credential.endpoint.pins.push(pin.clone());
            }
        }
        credential.endpoint.validate()?;
        ensure!(
            valid_label(&credential.node_id)
                && credential
                    .bearer
                    .strip_prefix("qnode_")
                    .is_some_and(|h| hex_of_len(h, 64)),
            "invalid stored node credential"
        );
        Ok(Self {
            credential,
            seq: 0,
            rtt_ms: None,
            cached_models: BTreeMap::new(),
            models_probed_at: None,
            active_relay_proxy: None,
            direct_reachable: None,
        })
    }

    pub fn node_id(&self) -> &str {
        &self.credential.node_id
    }

    pub fn first_pin(&self) -> Option<&str> {
        self.credential.endpoint.pins.first().map(String::as_str)
    }

    pub fn relay_addr(&self) -> Option<&str> {
        self.credential
            .endpoint
            .relay
            .as_ref()
            .map(|r| r.relay_addr.as_str())
    }

    pub fn rtt_ms(&self) -> Option<u32> {
        self.rtt_ms
    }

    pub fn is_using_relay(&self) -> bool {
        self.active_relay_proxy.is_some()
    }

    /// Resolve the active transport `Endpoint` for this session.
    ///
    /// When a Relay config is persisted and either no direct address is configured, direct TCP
    /// reachability fails within 500ms, or `QIAO_FORCE_RELAY=1` is set, this lazily starts a
    /// local loopback [`LocalRelayProxy`] and returns a cloned `Endpoint` pointed at the proxy
    /// while preserving the exact Hub SPKI pins for end-to-end TLS authentication.
    pub fn effective_endpoint(&mut self) -> Result<Endpoint> {
        let Some(rcfg) = self.credential.endpoint.relay.clone() else {
            return Ok(self.credential.endpoint.clone());
        };
        let force_relay = std::env::var("QIAO_FORCE_RELAY").as_deref() == Ok("1");
        if self.active_relay_proxy.is_none()
            && !force_relay
            && !self.credential.endpoint.addr.is_empty()
        {
            let reachable = match self.direct_reachable {
                Some(ok) => ok,
                None => {
                    let ok = tcp_reachable(&self.credential.endpoint.addr, DIRECT_PROBE_TIMEOUT);
                    self.direct_reachable = Some(ok);
                    ok
                }
            };
            if reachable {
                return Ok(self.credential.endpoint.clone());
            }
        }
        if self.active_relay_proxy.is_none() {
            self.active_relay_proxy = Some(LocalRelayProxy::from_config(&rcfg)?);
        }
        let proxy_addr = self
            .active_relay_proxy
            .as_ref()
            .expect("relay proxy initialized")
            .local_addr();
        let mut proxied = self.credential.endpoint.clone();
        proxied.addr = proxy_addr;
        Ok(proxied)
    }

    fn refresh_models_if_stale(&mut self, caps: &Capabilities) {
        let stale = self
            .models_probed_at
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(300));
        if stale {
            self.cached_models = exec::discover_tool_models(caps);
            self.models_probed_at = Some(Instant::now());
        }
    }

    pub fn heartbeat_with(
        &mut self,
        exchange: impl FnMut(&Endpoint, &str, &str, &Value) -> Result<Value>,
    ) -> Result<(Value, Duration)> {
        self.heartbeat_active_with(&[], exchange)
    }

    pub fn heartbeat_active_with(
        &mut self,
        active_reservations: &[String],
        mut exchange: impl FnMut(&Endpoint, &str, &str, &Value) -> Result<Value>,
    ) -> Result<(Value, Duration)> {
        let caps = capabilities(&self.credential.labels, self.credential.max_concurrency)?;
        self.refresh_models_if_stale(&caps);
        let endpoint = self.effective_endpoint()?;
        let node_id = self.credential.node_id.clone();
        let bearer = self.credential.bearer.clone();
        self.seq += 1;
        let mut body = json!({
            "node_id": node_id,
            "capabilities": caps,
            "hb_seq": self.seq,
            "rtt_ms": self.rtt_ms,
            "active_reservations": active_reservations,
        });
        if !self.cached_models.is_empty() {
            body["tool_models"] = serde_json::to_value(&self.cached_models)?;
        }
        let sent = Instant::now();
        let reply = match exchange(&endpoint, "/v1/nodes/heartbeat", &bearer, &body) {
            Ok(r) => r,
            Err(err)
                if self.credential.endpoint.relay.is_some() && self.active_relay_proxy.is_none() =>
            {
                // Direct path failed; immediately fail over to LocalRelayProxy.
                self.direct_reachable = Some(false);
                let relay_ep = self.effective_endpoint()?;
                exchange(&relay_ep, "/v1/nodes/heartbeat", &bearer, &body).or(Err(err))?
            }
            Err(err) => return Err(err),
        };
        ensure!(
            reply["hb_seq"].as_u64() == Some(self.seq)
                && reply["node_id"].as_str() == Some(&node_id),
            "stale heartbeat response"
        );
        let ttl = reply["ttl_remaining_ms"]
            .as_u64()
            .context("missing heartbeat TTL")?;
        let elapsed = sent.elapsed();
        self.rtt_ms = Some(elapsed.as_millis().min(u128::from(u32::MAX)) as u32);
        let remaining = Duration::from_millis(ttl.saturating_sub(1000)).saturating_sub(elapsed);
        ensure!(!remaining.is_zero(), "heartbeat expired in transit");
        Ok((
            json!({"online":true,"node_id":node_id,"hb_seq":self.seq,"rtt_ms":self.rtt_ms}),
            remaining / 3,
        ))
    }

    pub fn poll_job<C: HubClient>(&mut self, client: &C) -> Result<Option<RemoteJobAssignment>> {
        let endpoint = self.effective_endpoint()?;
        let node_id = self.credential.node_id.clone();
        let bearer = self.credential.bearer.clone();
        let payload = json!({"node_id": node_id});
        let reply = match client.post_json(&endpoint, "/v1/jobs/poll", &bearer, &payload) {
            Ok(r) => r,
            Err(err)
                if self.credential.endpoint.relay.is_some() && self.active_relay_proxy.is_none() =>
            {
                self.direct_reachable = Some(false);
                let relay_ep = self.effective_endpoint()?;
                client
                    .post_json(&relay_ep, "/v1/jobs/poll", &bearer, &payload)
                    .or(Err(err))?
            }
            Err(err) => return Err(err),
        };
        let Some(job_val) = reply.get("job").filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_value(job_val.clone())?))
    }

    /// Poll for one queued job assigned to this node and execute it synchronously.
    pub fn poll_and_execute_once<C: HubClient + 'static>(
        &mut self,
        client: Arc<C>,
    ) -> Result<Option<RemoteJobResult>> {
        let Some(assignment) = self.poll_job(client.as_ref())? else {
            return Ok(None);
        };
        let endpoint = self.effective_endpoint()?;
        let res = exec::execute_assignment(
            client,
            endpoint,
            self.credential.node_id.clone(),
            self.credential.bearer.clone(),
            assignment,
        )?;
        Ok(Some(res))
    }

    /// Continuous Worker daemon loop: sends node heartbeats, polls for jobs up to
    /// `max_concurrency`, and runs each job concurrently in its own supervised thread.
    pub fn serve_forever<C: HubClient + 'static>(&mut self, client: Arc<C>) -> Result<Value> {
        self.serve_forever_with_emitter(client, EventEmitter::new(false))
    }

    fn serve_forever_with_emitter<C: HubClient + 'static>(
        &mut self,
        client: Arc<C>,
        emitter: EventEmitter,
    ) -> Result<Value> {
        let active: Arc<Mutex<BTreeSet<String>>> = Arc::new(Mutex::new(BTreeSet::new()));
        let max_slots = self.credential.max_concurrency as usize;
        let mut next_hb = Instant::now();
        let mut last_online = false;
        loop {
            let active_list: Vec<String> = active
                .lock()
                .map(|g| g.iter().cloned().collect())
                .unwrap_or_default();
            if Instant::now() >= next_hb {
                let c_ref = client.as_ref();
                match self.heartbeat_active_with(&active_list, |ep, path, tok, body| {
                    c_ref.post_json(ep, path, tok, body)
                }) {
                    Ok((_, delay)) => {
                        last_online = true;
                        emitter.emit(&json!({
                            "event": "connected",
                            "node_id": self.node_id(),
                            "online": true,
                            "rtt_ms": self.rtt_ms(),
                            "relayed": self.is_using_relay(),
                        }));
                        next_hb = Instant::now() + delay.min(Duration::from_secs(8));
                    }
                    Err(e) => {
                        if last_online {
                            last_online = false;
                            emitter.emit(&json!({
                                "event": "connected",
                                "node_id": self.node_id(),
                                "online": false,
                                "rtt_ms": Value::Null,
                                "relayed": self.is_using_relay(),
                            }));
                        }
                        emitter.emit_error(format!("worker heartbeat: {e}"));
                        next_hb = Instant::now() + Duration::from_secs(2);
                    }
                }
            }
            if active_list.len() < max_slots {
                match self.poll_job(client.as_ref()) {
                    Ok(Some(assignment)) => {
                        let ep = match self.effective_endpoint() {
                            Ok(ep) => ep,
                            Err(e) => {
                                emitter.emit_error(format!("worker endpoint error: {e}"));
                                thread::sleep(Duration::from_millis(250));
                                continue;
                            }
                        };
                        let res_id = assignment.reservation_id.clone();
                        if let Ok(mut g) = active.lock() {
                            g.insert(res_id.clone());
                            emitter.emit_jobs(g.len(), None);
                        }
                        let c = Arc::clone(&client);
                        let nid = self.credential.node_id.clone();
                        let bearer = self.credential.bearer.clone();
                        let active_clone = Arc::clone(&active);
                        let emitter_job = emitter.clone();
                        thread::spawn(move || {
                            let result = exec::execute_assignment(c, ep, nid, bearer, assignment);
                            if let Err(e) = &result {
                                emitter_job.emit_error(format!("worker job execution error: {e:#}"));
                            }
                            if let Ok(mut g) = active_clone.lock() {
                                g.remove(&res_id);
                                emitter_job.emit_jobs(g.len(), Some(result.is_ok_and(|r| r.ok)));
                            }
                        });
                        continue;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        emitter.emit_error(format!("worker job poll: {e}"));
                    }
                }
            }
            thread::sleep(Duration::from_millis(250));
        }
    }
}

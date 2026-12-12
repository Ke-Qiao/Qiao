//! Local control plane. Every authenticated handler receives a principal looked up from the
//! bearer; request bodies can only assert consistency with that principal.
mod identity;
use crate::{
    lan,
    network::{self, http, now_ms, state_dir},
    relay::{self, HubRelayBridge},
};
use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use identity::Pins;
use qiao_core::hub_store::HubStore;
use qiao_protocol::{
    activity::Observation,
    crypto::{random_hex, sha256_hex},
    discovery::{
        ASSIST_PROTOCOL_VERSION, AssistOffer, LAN_DISCOVERY_PORT, LAN_PROTOCOL_VERSION, LanOffer,
        ParsedAssistInput, assist_passcode_verifier, compute_sas_code, parse_assist_input,
        sign_assist_offer,
    },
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
    net::{SocketAddr, TcpListener, TcpStream},
    os::fd::AsRawFd,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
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
        /// Optional Relay server address (`host:port`) for cross-LAN workers.
        #[arg(long)]
        relay: Option<String>,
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
    /// Scan the local network (UDP multicast/broadcast) for ready Qiao Workers.
    Scan {
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long, default_value_t = 2000)]
        timeout_ms: u64,
        #[arg(long, default_value_t = LAN_DISCOVERY_PORT)]
        discovery_port: u16,
    },
    /// Push a one-time pairing offer to a LAN-discovered Worker with SAS verification.
    ConnectLan {
        #[arg(long)]
        state_dir: Option<PathBuf>,
        ip: String,
        offer_port: u16,
        #[arg(long)]
        device_id: Option<String>,
        #[arg(long)]
        hub_host: Option<String>,
    },
    /// Pair a remote Worker using a Relay Assist Code or Direct Assist Code (`QIAO-D1-...`).
    ConnectAssist {
        #[arg(long)]
        state_dir: Option<PathBuf>,
        assist_code: String,
        #[arg(long)]
        passcode: Option<String>,
        #[arg(long)]
        relay: Option<String>,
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
                relay,
            } => {
                if background {
                    start_background(dir.as_deref(), bind, advertise_mdns, relay.as_deref())
                } else {
                    start(
                        &state_dir(dir.as_deref(), "Hub")?,
                        bind,
                        advertise_mdns,
                        relay.as_deref(),
                    )
                }
            }
            Self::Status { state_dir } => status(state_dir.as_deref()),
            Self::Stop { state_dir } => stop_background(state_dir.as_deref()),
            Self::Scan {
                state_dir,
                timeout_ms,
                discovery_port,
            } => scan(state_dir.as_deref(), timeout_ms, discovery_port),
            Self::ConnectLan {
                state_dir,
                ip,
                offer_port,
                device_id,
                hub_host,
            } => connect_lan(
                state_dir.as_deref(),
                &ip,
                offer_port,
                device_id.as_deref(),
                hub_host.as_deref(),
            ),
            Self::ConnectAssist {
                state_dir,
                assist_code,
                passcode,
                relay,
            } => connect_assist(
                state_dir.as_deref(),
                &assist_code,
                passcode.as_deref(),
                relay.as_deref(),
            ),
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
pub struct HubRelayIdentity {
    pub hub_id: String,
    pub hub_secret: String,
    pub tunnel_token: String,
}

pub fn load_or_create_relay_identity(dir: &Path, pin: &str) -> Result<HubRelayIdentity> {
    network::private_directory(dir)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(dir.join("relay_identity.lock"))?;
    lock.lock()?;
    let path = dir.join("relay_identity.json");
    if path.try_exists()? {
        let existing: HubRelayIdentity = network::read_json(&path)?;
        ensure!(
            !existing.hub_id.trim().is_empty()
                && !existing.hub_secret.trim().is_empty()
                && !existing.tunnel_token.trim().is_empty(),
            "corrupted Hub relay_identity.json"
        );
        return Ok(existing);
    }
    let pin_hash = sha256_hex(pin.as_bytes());
    let identity = HubRelayIdentity {
        hub_id: pin_hash[..24].to_owned(),
        hub_secret: random_hex(32)?,
        tunnel_token: random_hex(32)?,
    };
    network::save_json(&path, &identity, true)?;
    Ok(identity)
}

#[derive(Clone, Serialize, Deserialize)]
struct HubRuntimePid {
    pid: i32,
    addr: String,
    pin: String,
    advertise_mdns: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay_addr: Option<String>,
    #[serde(default)]
    relay_connected: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct RelayStatusFile {
    pid: i32,
    relay_addr: String,
    relay_connected: bool,
}

fn resolve_relay_arg(relay: Option<&str>) -> Option<String> {
    relay
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            std::env::var("QIAO_RELAY_ADDR")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
}

fn hub_display_name() -> String {
    if let Ok(name) = std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME")) {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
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
    "Qiao Hub".to_owned()
}

fn pid_alive(pid: i32) -> bool {
    pid > 0 && nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

fn live_relay_connected(dir: &Path, runtime: &HubRuntimePid) -> bool {
    let status_path = dir.join("relay_status.json");
    if status_path.try_exists().unwrap_or(false)
        && let Ok(file) = network::read_json::<RelayStatusFile>(&status_path)
        && file.pid == runtime.pid
    {
        return file.relay_connected;
    }
    runtime.relay_connected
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
    let relay_addr = runtime.as_ref().and_then(|r| r.relay_addr.clone());
    let relay_connected = runtime
        .as_ref()
        .is_some_and(|r| r.relay_addr.is_some() && live_relay_connected(&dir, r));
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
        "relay_addr": relay_addr,
        "relay_connected": relay_connected,
    }))
}

pub fn start_background(
    dir: Option<&Path>,
    bind: SocketAddr,
    advertise_mdns: bool,
    relay: Option<&str>,
) -> Result<Value> {
    let dir = state_dir(dir, "Hub")?;
    let explicit_relay = relay.map(str::trim).filter(|s| !s.is_empty());
    let effective_relay = resolve_relay_arg(relay);
    if dir.join("hub.pid").try_exists()?
        && let Ok(existing) = network::read_json::<HubRuntimePid>(&dir.join("hub.pid"))
        && pid_alive(existing.pid)
    {
        if explicit_relay.is_some() && existing.relay_addr != effective_relay {
            let _ = stop_background(Some(&dir));
        } else {
            return status(Some(&dir));
        }
    }
    let pins = Pins::init(&dir, false, false)?;
    // Ensure hub.sqlite exists so nodes/enroll calls succeed immediately.
    let _ = HubStore::open(&dir)?;
    ensure!(
        pins.active.loopback_seed.is_none() || bind.ip().is_loopback(),
        "HMAC identity cannot bind to a network interface"
    );
    ensure!(
        effective_relay.is_none() || pins.active.loopback_seed.is_none(),
        "Relay mode requires a TLS Hub identity (install OpenSSL 3)"
    );
    let exe = std::env::current_exe().context("locate qiao executable")?;
    let mut cmd = Command::new(exe);
    cmd.args(["hub", "start", "--state-dir"])
        .arg(&dir)
        .args(["--bind", &bind.to_string()]);
    if advertise_mdns {
        cmd.arg("--advertise-mdns");
    }
    if let Some(ref r_addr) = effective_relay {
        cmd.args(["--relay", r_addr]);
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
    let relay_addr = ready["relay_addr"]
        .as_str()
        .map(str::to_owned)
        .or(effective_relay);
    let relay_connected = ready["relay_connected"].as_bool().unwrap_or(false);
    let record = HubRuntimePid {
        pid: child.id() as i32,
        addr,
        pin,
        advertise_mdns,
        relay_addr,
        relay_connected,
    };
    network::save_json(&dir.join("hub.pid"), &record, true)?;
    // Detach stdio handles and reap the child if the caller is a long-lived process (e.g. `qiao api`)
    // so `hub stop` does not leave a zombie that `kill(pid, 0)` still reports as alive.
    drop(reader);
    thread::spawn(move || {
        let _ = child.wait();
    });
    status(Some(&dir))
}

pub fn stop_background(dir: Option<&Path>) -> Result<Value> {
    let dir = state_dir(dir, "Hub")?;
    let pid_file = dir.join("hub.pid");
    if !pid_file.try_exists()? {
        let _ = fs::remove_file(dir.join("relay_status.json"));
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
    let _ = fs::remove_file(dir.join("relay_status.json"));
    Ok(json!({"stopped": true, "running": pid_alive(record.pid)}))
}

fn ensure_hub_running(dir: &Path, required_relay: Option<&str>) -> Result<(HubRuntimePid, Pins)> {
    let required_relay = required_relay.map(str::trim).filter(|s| !s.is_empty());
    let existing = if dir.join("hub.pid").try_exists()? {
        network::read_json::<HubRuntimePid>(&dir.join("hub.pid"))
            .ok()
            .filter(|r| pid_alive(r.pid))
    } else {
        None
    };

    if let Some(runtime) = existing {
        let relay_matches = match required_relay {
            None => true,
            Some(req) => runtime.relay_addr.as_deref() == Some(req),
        };
        if relay_matches {
            if required_relay.is_some() {
                let deadline = Instant::now() + Duration::from_secs(3);
                while !live_relay_connected(dir, &runtime) && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            return Ok((runtime, Pins::load(dir)?));
        }
        // Running Hub lacks the requested Relay (or points to a different Relay): restart it cleanly.
        let bind_addr: SocketAddr = runtime
            .addr
            .parse()
            .unwrap_or_else(|_| "0.0.0.0:7443".parse().expect("default bind"));
        let _ = stop_background(Some(dir));
        start_background(Some(dir), bind_addr, runtime.advertise_mdns, required_relay)?;
    } else {
        let bind_addr: SocketAddr = "0.0.0.0:7443".parse().expect("default LAN bind");
        if start_background(Some(dir), bind_addr, true, required_relay).is_err() {
            start_background(Some(dir), bind_addr, false, required_relay)?;
        }
    }

    let runtime: HubRuntimePid =
        network::read_json(&dir.join("hub.pid")).context("Hub failed to record runtime PID")?;
    ensure!(pid_alive(runtime.pid), "Hub is not running");
    Ok((runtime, Pins::load(dir)?))
}

pub fn scan(dir: Option<&Path>, timeout_ms: u64, discovery_port: u16) -> Result<Value> {
    let dir = state_dir(dir, "Hub")?;
    let hub_pin = if dir.join("identity.json").try_exists()? {
        Pins::load(&dir).ok().map(|p| p.active.pin)
    } else {
        None
    };
    let hub_name = hub_display_name();
    let timeout = Duration::from_millis(timeout_ms.clamp(100, 15_000));
    let peers = lan::scan_lan_peers(Some(&hub_name), hub_pin.as_deref(), timeout, discovery_port)?;
    Ok(json!({ "peers": peers }))
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn extract_port_from_addr(addr: &str) -> u16 {
    addr.parse::<SocketAddr>()
        .map(|s| s.port())
        .or_else(|_| {
            addr.rsplit_once(':')
                .and_then(|(_, p)| p.parse::<u16>().ok())
                .ok_or(())
        })
        .unwrap_or(DEFAULT_PORT)
}

pub fn connect_lan(
    dir: Option<&Path>,
    ip: &str,
    offer_port: u16,
    device_id: Option<&str>,
    hub_host: Option<&str>,
) -> Result<Value> {
    let ip = ip.trim();
    ensure!(!ip.is_empty(), "worker IP must not be empty");
    ensure!(offer_port != 0, "worker offer_port must be nonzero");
    let dir = state_dir(dir, "Hub")?;
    let (runtime, pins) = ensure_hub_running(&dir, None)?;

    let worker_offer_addr = format_host_port(ip, offer_port);
    let beacon = lan::fetch_worker_beacon(&worker_offer_addr)?;
    if let Some(expected) = device_id.map(str::trim).filter(|s| !s.is_empty()) {
        ensure!(
            beacon.device_id == expected,
            "worker device_id mismatch (expected {expected}, got {})",
            beacon.device_id
        );
    }
    ensure!(!beacon.nonce.trim().is_empty(), "worker beacon missing nonce");

    let hub_port = extract_port_from_addr(&runtime.addr);
    let resolved_host = if let Some(h) = hub_host.map(str::trim).filter(|s| !s.is_empty()) {
        h.to_owned()
    } else if let Ok(bound) = runtime.addr.parse::<SocketAddr>()
        && !bound.ip().is_unspecified()
    {
        bound.ip().to_string()
    } else {
        lan::detect_lan_ip_for(ip)
            .or_else(|| lan::detect_lan_ip_for(""))
            .context("unable to determine Hub LAN IP; pass --hub-host explicitly")?
    };

    let hub_addr = network::address(&resolved_host, hub_port)?;
    if pins.active.loopback_seed.is_some() {
        ensure!(
            hub_addr
                .parse::<SocketAddr>()
                .is_ok_and(|a| a.ip().is_loopback()),
            "local identity requires a literal loopback address"
        );
    }

    let (enroll_token, expires_at_ms) = HubStore::open(&dir)?.enroll(DEFAULT_TTL, now_ms())?;
    let sas_code = compute_sas_code(&pins.active.pin, &beacon.nonce, &enroll_token);
    let offer = LanOffer {
        version: LAN_PROTOCOL_VERSION.to_owned(),
        hub_name: hub_display_name(),
        hub_addr: hub_addr.clone(),
        hub_pin: pins.active.pin.clone(),
        next_pin: pins.staged.as_ref().map(|p| p.pin.clone()),
        local_key: pins.active.proof_key(&enroll_token),
        next_local_key: pins
            .staged
            .as_ref()
            .and_then(|p| p.proof_key(&enroll_token)),
        enroll_token,
        sas_code: sas_code.clone(),
        expires_at_ms,
    };

    let reply = lan::send_lan_offer(&worker_offer_addr, &offer)?;
    ensure!(
        reply.accepted,
        "worker rejected LAN pairing offer: {}",
        reply.reason.as_deref().unwrap_or("declined by worker")
    );

    Ok(json!({
        "connected": true,
        "node_id": reply.node_id,
        "name": reply.name.or(Some(beacon.name)),
        "sas_code": sas_code,
        "addr": hub_addr,
        "mode": "lan",
    }))
}

pub fn connect_assist(
    dir: Option<&Path>,
    assist_code: &str,
    passcode: Option<&str>,
    relay_arg: Option<&str>,
) -> Result<Value> {
    let dir = state_dir(dir, "Hub")?;
    let parsed = parse_assist_input(assist_code, passcode)?;

    match parsed {
        ParsedAssistInput::Relay { code, passcode } => {
            let passcode = passcode.filter(|s| !s.is_empty()).context(
                "missing assist passcode (provide --passcode or combined format QIAO-XXXXXXXXX-YYYYYY)",
            )?;

            let running_relay = if dir.join("hub.pid").try_exists()? {
                network::read_json::<HubRuntimePid>(&dir.join("hub.pid"))
                    .ok()
                    .filter(|r| pid_alive(r.pid))
                    .and_then(|r| r.relay_addr)
            } else {
                None
            };
            let relay_addr = relay_arg
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or(running_relay)
                .or_else(|| {
                    std::env::var("QIAO_RELAY_ADDR")
                        .ok()
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                })
                .context(
                    "missing Relay server address (pass --relay, configure Relay on Hub, or set QIAO_RELAY_ADDR)",
                )?;

            let (runtime, pins) = ensure_hub_running(&dir, Some(&relay_addr))?;
            ensure!(
                pins.active.loopback_seed.is_none(),
                "Relay mode requires a TLS Hub identity (install OpenSSL 3)"
            );
            let relay_id = load_or_create_relay_identity(&dir, &pins.active.pin)?;
            let (enroll_token, expires_at_ms) =
                HubStore::open(&dir)?.enroll(DEFAULT_TTL, now_ms())?;

            // Only advertise a non-loopback LAN direct address when Hub is bound to a LAN interface.
            let mut direct_addrs = Vec::new();
            if let Ok(bound) = runtime.addr.parse::<SocketAddr>() {
                if bound.ip().is_unspecified() {
                    if let Some(lan_ip) = lan::detect_lan_ip_for("")
                        && let Ok(addr) = network::address(&lan_ip, bound.port())
                    {
                        direct_addrs.push(addr);
                    }
                } else if !bound.ip().is_loopback() {
                    direct_addrs.push(bound.to_string());
                }
            }

            let sas_code = compute_sas_code(&pins.active.pin, &code, &enroll_token);
            let offer = AssistOffer {
                version: ASSIST_PROTOCOL_VERSION.to_owned(),
                hub_id: relay_id.hub_id,
                hub_name: hub_display_name(),
                hub_pin: pins.active.pin.clone(),
                next_pin: pins.staged.as_ref().map(|p| p.pin.clone()),
                local_key: None,
                next_local_key: None,
                enroll_token,
                relay_addr: Some(relay_addr.clone()),
                tunnel_token: Some(relay_id.tunnel_token),
                direct_addrs,
                sas_code: sas_code.clone(),
                expires_at_ms,
            };
            let signed = sign_assist_offer(&passcode, &offer)?;
            let verifier = assist_passcode_verifier(&code, &passcode);
            let reply = relay::send_assist_offer(&relay_addr, &code, &verifier, &signed)?;
            ensure!(
                reply.accepted,
                "worker rejected assist pairing offer: {}",
                reply.reason.as_deref().unwrap_or("declined by worker")
            );

            Ok(json!({
                "connected": true,
                "mode": "relay",
                "node_id": reply.node_id,
                "name": reply.name,
                "sas_code": sas_code,
                "relay_addr": relay_addr,
            }))
        }
        ParsedAssistInput::Direct(payload) => {
            let (runtime, pins) = ensure_hub_running(&dir, None)?;
            let hub_port = extract_port_from_addr(&runtime.addr);
            let resolved_host = if let Ok(bound) = runtime.addr.parse::<SocketAddr>()
                && !bound.ip().is_unspecified()
            {
                bound.ip().to_string()
            } else {
                lan::detect_lan_ip_for(&payload.addr)
                    .or_else(|| lan::detect_lan_ip_for(""))
                    .context("unable to determine Hub IP reachable from Direct Assist peer")?
            };
            let hub_addr = network::address(&resolved_host, hub_port)?;
            if pins.active.loopback_seed.is_some() {
                ensure!(
                    hub_addr
                        .parse::<SocketAddr>()
                        .is_ok_and(|a| a.ip().is_loopback()),
                    "local identity requires a literal loopback address"
                );
            }
            let hub_id = sha256_hex(pins.active.pin.as_bytes())[..24].to_owned();
            let (enroll_token, expires_at_ms) =
                HubStore::open(&dir)?.enroll(DEFAULT_TTL, now_ms())?;
            let sas_code = compute_sas_code(&pins.active.pin, &payload.nonce, &enroll_token);
            let offer = AssistOffer {
                version: ASSIST_PROTOCOL_VERSION.to_owned(),
                hub_id,
                hub_name: hub_display_name(),
                hub_pin: pins.active.pin.clone(),
                next_pin: pins.staged.as_ref().map(|p| p.pin.clone()),
                local_key: pins.active.proof_key(&enroll_token),
                next_local_key: pins
                    .staged
                    .as_ref()
                    .and_then(|p| p.proof_key(&enroll_token)),
                enroll_token,
                relay_addr: None,
                tunnel_token: None,
                direct_addrs: vec![hub_addr.clone()],
                sas_code: sas_code.clone(),
                expires_at_ms,
            };
            let signed = sign_assist_offer(&payload.passcode, &offer)?;
            let reply = lan::send_direct_assist_offer(&payload.addr, &signed)?;
            ensure!(
                reply.accepted,
                "worker rejected direct assist pairing offer: {}",
                reply.reason.as_deref().unwrap_or("declined by worker")
            );

            Ok(json!({
                "connected": true,
                "mode": "direct",
                "node_id": reply.node_id,
                "name": reply.name,
                "sas_code": sas_code,
                "addr": hub_addr,
            }))
        }
    }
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

fn start(dir: &Path, bind: SocketAddr, mdns: bool, relay_arg: Option<&str>) -> Result<Value> {
    let pins = Pins::load(dir)?;
    let effective_relay = resolve_relay_arg(relay_arg);
    ensure!(
        pins.active.loopback_seed.is_none() || bind.ip().is_loopback(),
        "HMAC identity cannot bind to a network interface"
    );
    ensure!(
        effective_relay.is_none() || pins.active.loopback_seed.is_none(),
        "Relay mode requires a TLS Hub identity (install OpenSSL 3)"
    );
    let listener = TcpListener::bind(bind).context("bind Hub listener")?;
    let addr = listener.local_addr()?;
    let _advertisement = mdns.then(|| advertise(addr)).transpose()?;
    network::save_json(&dir.join("listen.json"), &addr, true)?;

    let (sender, receiver) = mpsc::sync_channel::<TcpStream>(64);
    let my_pid = std::process::id() as i32;

    let bridge = if let Some(ref r_addr) = effective_relay {
        let relay_id = load_or_create_relay_identity(dir, &pins.active.pin)?;
        let relay_sender = sender.clone();
        let on_stream: Arc<dyn Fn(TcpStream) + Send + Sync> = Arc::new(move |socket| {
            let _ = socket.set_read_timeout(Some(Duration::from_secs(60)));
            let _ = socket.set_write_timeout(Some(Duration::from_secs(60)));
            let _ = relay_sender.try_send(socket);
        });
        let b = HubRelayBridge::start(
            r_addr.clone(),
            relay_id.hub_id,
            relay_id.hub_secret,
            relay_id.tunnel_token,
            on_stream,
        )?;
        let initial_connected = b.wait_connected(Duration::from_secs(2));
        let _ = network::save_json(
            &dir.join("relay_status.json"),
            &RelayStatusFile {
                pid: my_pid,
                relay_addr: r_addr.clone(),
                relay_connected: initial_connected,
            },
            true,
        );
        Some(b)
    } else {
        let _ = fs::remove_file(dir.join("relay_status.json"));
        None
    };

    let initial_connected = bridge.as_ref().is_some_and(|b| b.is_connected());
    let _ = network::save_json(
        &dir.join("hub.pid"),
        &HubRuntimePid {
            pid: my_pid,
            addr: addr.to_string(),
            pin: pins.active.pin.clone(),
            advertise_mdns: mdns,
            relay_addr: effective_relay.clone(),
            relay_connected: initial_connected,
        },
        true,
    );
    println!(
        "{}",
        json!({
            "addr": addr,
            "pin": pins.active.pin,
            "advertise_mdns": mdns,
            "relay_addr": effective_relay,
            "relay_connected": initial_connected,
        })
    );
    std::io::stdout().flush()?;

    let receiver = Mutex::new(receiver);
    thread::scope(|outer| -> Result<()> {
        for _ in 0..16 {
            outer.spawn(|| {
                loop {
                    let next = receiver.lock().expect("Hub connection queue").recv();
                    let Ok(socket) = next else { break };
                    let _ = serve_connection(dir, socket);
                }
            });
        }
        {
            let monitor_stop = AtomicBool::new(false);
            thread::scope(|inner| -> Result<()> {
                if let Some(ref b) = bridge
                    && let Some(ref r_addr) = effective_relay
                {
                    let stop_ref = &monitor_stop;
                    inner.spawn(move || {
                        let mut last = initial_connected;
                        while !stop_ref.load(Ordering::SeqCst) {
                            let now_conn = b.is_connected();
                            if now_conn != last {
                                last = now_conn;
                                let _ = network::save_json(
                                    &dir.join("relay_status.json"),
                                    &RelayStatusFile {
                                        pid: my_pid,
                                        relay_addr: r_addr.clone(),
                                        relay_connected: now_conn,
                                    },
                                    true,
                                );
                            }
                            thread::sleep(Duration::from_millis(400));
                        }
                    });
                }
                for socket in listener.incoming() {
                    let socket = socket?;
                    socket.set_read_timeout(Some(Duration::from_secs(60)))?;
                    socket.set_write_timeout(Some(Duration::from_secs(60)))?;
                    let _ = sender.try_send(socket);
                }
                monitor_stop.store(true, Ordering::SeqCst);
                Ok(())
            })?;
            drop(bridge);
            drop(sender);
        }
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

//! Zero-trust Blind TCP/TLS Relay server (Unix) and cross-platform Relay client,
//! `LocalRelayProxy`, and Assist Code rendezvous client (Unix + Windows).
//!
//! Security boundary:
//! - The Relay server NEVER terminates TLS, NEVER inspects spliced tunnel bytes,
//!   and NEVER receives a plaintext Assist Code passcode.
//! - Hub control registration stores only `sha256(hub_secret)` and `sha256(tunnel_token)`.
//! - Assist rendezvous checks only `passcode_verifier` (constant-time, 5-attempt lockout,
//!   single-use on match), while the `SignedAssistOffer` itself is HMAC-authenticated
//!   end-to-end with the plaintext passcode shared out-of-band between Worker and Hub.

use anyhow::{Context, Result, anyhow, bail, ensure};
use qiao_protocol::discovery::{
    AssistOfferReply, AssistWorkerMeta, RelayEndpointConfig, SignedAssistOffer,
    normalize_assist_code,
};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_HEADER_LINE_BYTES: usize = 64 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_HUB_REPLY_TIMEOUT: Duration = Duration::from_secs(20);
const ASSIST_OFFER_CLIENT_TIMEOUT: Duration = Duration::from_secs(50);
const POLL_INTERVAL: Duration = Duration::from_millis(200);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// Zero-overread, length-bounded line reader for newline-delimited JSON control headers.
///
/// Unlike `BufReader::read_line`, this reads one byte at a time so no bytes past `\n`
/// (such as a pipelined TLS ClientHello) are ever consumed out of the underlying `TcpStream`
/// before switching to raw byte splicing. Partial bytes are retained across short
/// `WouldBlock`/`TimedOut` poll timeouts.
struct LineAccumulator {
    buf: Vec<u8>,
    max_len: usize,
}

impl LineAccumulator {
    fn new(max_len: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_len,
        }
    }

    fn read_line<R: Read>(&mut self, stream: &mut R) -> io::Result<Option<String>> {
        let mut byte = [0u8; 1];
        loop {
            match stream.read(&mut byte) {
                Ok(0) => {
                    if self.buf.is_empty() {
                        return Ok(None);
                    }
                    self.buf.clear();
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unexpected EOF before newline in relay control frame",
                    ));
                }
                Ok(_) => {
                    if byte[0] == b'\n' {
                        if self.buf.last() == Some(&b'\r') {
                            self.buf.pop();
                        }
                        let raw = std::mem::take(&mut self.buf);
                        let line = String::from_utf8(raw).map_err(|err| {
                            io::Error::new(io::ErrorKind::InvalidData, err.to_string())
                        })?;
                        return Ok(Some(line));
                    }
                    if self.buf.len() >= self.max_len {
                        self.buf.clear();
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "relay control line exceeded maximum of {} bytes",
                                self.max_len
                            ),
                        ));
                    }
                    self.buf.push(byte[0]);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
    }

    fn read_line_with_timeout(
        &mut self,
        stream: &mut TcpStream,
        timeout: Duration,
    ) -> Result<Option<String>> {
        let deadline = Instant::now() + timeout;
        loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                bail!("timed out waiting for relay control frame");
            };
            let step = remaining.min(Duration::from_secs(1));
            stream.set_read_timeout(Some(step))?;
            match self.read_line(stream) {
                Ok(opt) => return Ok(opt),
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(err) => return Err(err.into()),
            }
        }
    }
}

fn write_json_line(stream: &mut TcpStream, value: &Value) -> Result<()> {
    let mut payload = serde_json::to_vec(value)?;
    payload.push(b'\n');
    stream.write_all(&payload)?;
    stream.flush()?;
    Ok(())
}

fn connect_tcp(addr: &str, timeout: Duration) -> Result<TcpStream> {
    let mut last_err = None;
    let addrs: Vec<SocketAddr> = addr
        .to_socket_addrs()
        .with_context(|| format!("resolve relay address {addr}"))?
        .collect();
    ensure!(!addrs.is_empty(), "relay address {addr} resolved to no sockets");
    for socket in addrs {
        match TcpStream::connect_timeout(&socket, timeout) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                stream.set_read_timeout(Some(timeout))?;
                stream.set_write_timeout(Some(timeout))?;
                return Ok(stream);
            }
            Err(err) => last_err = Some(err),
        }
    }
    Err(anyhow!(
        "cannot connect to relay at {addr}: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "no reachable address".into())
    ))
}

/// Blindly splice two TCP streams bidirectionally without inspecting or buffering payload bytes.
fn splice_streams(a: TcpStream, b: TcpStream) -> Result<()> {
    let _ = a.set_nodelay(true);
    let _ = b.set_nodelay(true);
    let _ = a.set_read_timeout(None);
    let _ = a.set_write_timeout(None);
    let _ = b.set_read_timeout(None);
    let _ = b.set_write_timeout(None);

    let mut a_read = a.try_clone()?;
    let mut b_write = b.try_clone()?;
    let mut b_read = b;
    let mut a_write = a;

    let forward = thread::spawn(move || {
        let _ = io::copy(&mut a_read, &mut b_write);
        let _ = b_write.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut b_read, &mut a_write);
    let _ = a_write.shutdown(Shutdown::Write);
    let _ = forward.join();
    Ok(())
}

/// Cross-platform loopback TCP proxy used by Workers (macOS, Linux, Windows) so the
/// existing SPKI-pinned TLS client can connect to `127.0.0.1:<ephemeral>` while traffic
/// flows end-to-end encrypted through an untrusted Relay to the target Hub.
pub struct LocalRelayProxy {
    local_addr: SocketAddr,
    relay_addr: String,
    hub_id: String,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl LocalRelayProxy {
    pub fn start(
        relay_addr: impl Into<String>,
        hub_id: impl Into<String>,
        tunnel_token: impl Into<String>,
    ) -> Result<Self> {
        let relay_addr = relay_addr.into();
        let hub_id = hub_id.into();
        let tunnel_token = tunnel_token.into();
        ensure!(!relay_addr.trim().is_empty(), "relay_addr must not be empty");
        ensure!(!hub_id.trim().is_empty(), "hub_id must not be empty");
        ensure!(
            !tunnel_token.trim().is_empty(),
            "tunnel_token must not be empty"
        );

        let listener =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("bind LocalRelayProxy listener")?;
        listener
            .set_nonblocking(true)
            .context("configure nonblocking LocalRelayProxy listener")?;
        let local_addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));

        let stop_bg = Arc::clone(&stop);
        let relay_bg = relay_addr.clone();
        let hub_bg = hub_id.clone();
        let worker = thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((local_stream, _)) => {
                        if stop_bg.load(Ordering::SeqCst) {
                            break;
                        }
                        let _ = local_stream.set_nonblocking(false);
                        let relay_target = relay_bg.clone();
                        let hub_target = hub_bg.clone();
                        let token_target = tunnel_token.clone();
                        thread::spawn(move || {
                            let _ = proxy_single_connection(
                                local_stream,
                                &relay_target,
                                &hub_target,
                                &token_target,
                            );
                        });
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => {
                        if stop_bg.load(Ordering::SeqCst) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        });

        Ok(Self {
            local_addr,
            relay_addr,
            hub_id,
            stop,
            worker: Some(worker),
        })
    }

    pub fn from_config(config: &RelayEndpointConfig) -> Result<Self> {
        Self::start(
            config.relay_addr.clone(),
            config.hub_id.clone(),
            config.tunnel_token.clone(),
        )
    }

    pub fn local_addr(&self) -> String {
        self.local_addr.to_string()
    }

    pub fn socket_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn relay_addr(&self) -> &str {
        &self.relay_addr
    }

    pub fn hub_id(&self) -> &str {
        &self.hub_id
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for LocalRelayProxy {
    fn drop(&mut self) {
        self.stop();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn proxy_single_connection(
    local_stream: TcpStream,
    relay_addr: &str,
    hub_id: &str,
    tunnel_token: &str,
) -> Result<()> {
    let mut relay_stream = connect_tcp(relay_addr, HANDSHAKE_TIMEOUT)?;
    write_json_line(
        &mut relay_stream,
        &json!({
            "op": "connect_hub",
            "hub_id": hub_id,
            "tunnel_token": tunnel_token,
        }),
    )?;
    let mut acc = LineAccumulator::new(MAX_HEADER_LINE_BYTES);
    let line = acc
        .read_line_with_timeout(&mut relay_stream, CONNECT_HUB_REPLY_TIMEOUT)?
        .context("relay closed connection before connect_hub reply")?;
    let resp: Value = serde_json::from_str(&line).context("parse connect_hub reply")?;
    if !resp["ok"].as_bool().unwrap_or(false) {
        let err = resp["error"].as_str().unwrap_or("relay refused tunnel");
        bail!("relay connect_hub failed: {err}");
    }
    splice_streams(local_stream, relay_stream)
}

/// Register a Worker's Assist Code session with the Relay (having the Relay assign a unique
/// 9-digit assist code) and wait until either a matching signed offer arrives, the TTL expires,
/// the session is invalidated, or `stop` is signaled.
pub fn register_assist_and_wait(
    relay_addr: &str,
    passcode_verifier: &str,
    meta: &AssistWorkerMeta,
    on_registered: impl FnOnce(&str, i64),
    on_offer: impl FnOnce(SignedAssistOffer) -> Result<AssistOfferReply>,
    stop: &AtomicBool,
) -> Result<Option<AssistOfferReply>> {
    register_assist_inner(
        relay_addr,
        None,
        passcode_verifier,
        meta,
        on_registered,
        on_offer,
        stop,
    )
}

/// Register a Worker's Assist Code session with a caller-chosen 9-digit assist code so that
/// `passcode_verifier` can be cryptographically bound to `assist_code` via
/// [`qiao_protocol::discovery::assist_passcode_verifier`].
pub fn register_assist_with_code_and_wait(
    relay_addr: &str,
    assist_code: &str,
    passcode_verifier: &str,
    meta: &AssistWorkerMeta,
    on_registered: impl FnOnce(&str, i64),
    on_offer: impl FnOnce(SignedAssistOffer) -> Result<AssistOfferReply>,
    stop: &AtomicBool,
) -> Result<Option<AssistOfferReply>> {
    let normalized = normalize_assist_code(assist_code).context("invalid 9-digit assist code")?;
    register_assist_inner(
        relay_addr,
        Some(&normalized),
        passcode_verifier,
        meta,
        on_registered,
        on_offer,
        stop,
    )
}

fn register_assist_inner(
    relay_addr: &str,
    requested_code: Option<&str>,
    passcode_verifier: &str,
    meta: &AssistWorkerMeta,
    on_registered: impl FnOnce(&str, i64),
    on_offer: impl FnOnce(SignedAssistOffer) -> Result<AssistOfferReply>,
    stop: &AtomicBool,
) -> Result<Option<AssistOfferReply>> {
    ensure!(
        !passcode_verifier.trim().is_empty(),
        "passcode_verifier must not be empty"
    );
    let mut stream = connect_tcp(relay_addr, HANDSHAKE_TIMEOUT)?;
    let mut req = json!({
        "op": "register_assist",
        "passcode_verifier": passcode_verifier,
        "meta": meta,
    });
    if let Some(code) = requested_code {
        req["assist_code"] = json!(code);
    }
    write_json_line(&mut stream, &req)?;

    let mut acc = LineAccumulator::new(MAX_HEADER_LINE_BYTES);
    let line = acc
        .read_line_with_timeout(&mut stream, HANDSHAKE_TIMEOUT)?
        .context("relay closed connection before register_assist reply")?;
    let resp: Value = serde_json::from_str(&line).context("parse register_assist reply")?;
    if !resp["ok"].as_bool().unwrap_or(false) {
        let err = resp["error"]
            .as_str()
            .unwrap_or("assist registration rejected");
        bail!("relay register_assist failed: {err}");
    }
    let assist_code = resp["assist_code"]
        .as_str()
        .context("missing assist_code in relay reply")?
        .to_owned();
    let expires_at_ms = resp["expires_at_ms"]
        .as_i64()
        .context("missing expires_at_ms in relay reply")?;

    on_registered(&assist_code, expires_at_ms);

    stream.set_read_timeout(Some(POLL_INTERVAL))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let mut last_ping = Instant::now();

    while !stop.load(Ordering::SeqCst) {
        if now_ms() >= expires_at_ms {
            return Ok(None);
        }
        match acc.read_line(&mut stream) {
            Ok(Some(msg_line)) => {
                let msg: Value =
                    serde_json::from_str(&msg_line).context("parse relay assist event")?;
                match msg["op"].as_str() {
                    Some("offer") => {
                        let signed_offer: SignedAssistOffer =
                            serde_json::from_value(msg["signed_offer"].clone())
                                .context("parse signed_offer from relay")?;
                        let reply = match on_offer(signed_offer) {
                            Ok(reply) => reply,
                            Err(err) => AssistOfferReply {
                                accepted: false,
                                node_id: None,
                                name: None,
                                reason: Some(err.to_string()),
                            },
                        };
                        write_json_line(
                            &mut stream,
                            &json!({
                                "op": "offer_reply",
                                "reply": reply,
                            }),
                        )?;
                        return Ok(Some(reply));
                    }
                    Some("expired") => return Ok(None),
                    Some("ping") => {
                        let _ = write_json_line(&mut stream, &json!({ "op": "pong" }));
                    }
                    Some("pong") => {}
                    other => {
                        bail!("unexpected relay assist op: {other:?}");
                    }
                }
            }
            Ok(None) => return Ok(None),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if last_ping.elapsed() >= KEEPALIVE_INTERVAL {
                    write_json_line(&mut stream, &json!({ "op": "ping" }))?;
                    last_ping = Instant::now();
                }
            }
            Err(err) => return Err(err.into()),
        }
    }

    Ok(None)
}

/// Submit a signed Assist Offer from a Hub to a Worker waiting on the Relay under `assist_code`.
pub fn send_assist_offer(
    relay_addr: &str,
    assist_code: &str,
    passcode_verifier: &str,
    signed_offer: &SignedAssistOffer,
) -> Result<AssistOfferReply> {
    let normalized = normalize_assist_code(assist_code).context("invalid 9-digit assist code")?;
    ensure!(
        !passcode_verifier.trim().is_empty(),
        "passcode_verifier must not be empty"
    );

    let mut stream = connect_tcp(relay_addr, HANDSHAKE_TIMEOUT)?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    write_json_line(
        &mut stream,
        &json!({
            "op": "offer_assist",
            "assist_code": normalized,
            "passcode_verifier": passcode_verifier,
            "signed_offer": signed_offer,
        }),
    )?;

    let mut acc = LineAccumulator::new(MAX_HEADER_LINE_BYTES);
    let line = acc
        .read_line_with_timeout(&mut stream, ASSIST_OFFER_CLIENT_TIMEOUT)?
        .context("relay closed connection before offer_assist reply")?;
    let resp: Value = serde_json::from_str(&line).context("parse offer_assist reply")?;
    if !resp["ok"].as_bool().unwrap_or(false) {
        let err = resp["error"].as_str().unwrap_or("assist offer rejected");
        bail!("{err}");
    }
    let reply: AssistOfferReply =
        serde_json::from_value(resp["reply"].clone()).context("parse AssistOfferReply")?;
    Ok(reply)
}

#[cfg(unix)]
mod server {
    use super::{
        HANDSHAKE_TIMEOUT, KEEPALIVE_INTERVAL, LineAccumulator, MAX_HEADER_LINE_BYTES,
        POLL_INTERVAL, connect_tcp, now_ms, splice_streams, write_json_line,
    };
    use crate::network;
    use anyhow::{Context, Result, bail, ensure};
    use clap::Subcommand;
    use qiao_protocol::{
        crypto::{constant_time_eq, random_hex, sha256_hex},
        discovery::{
            ASSIST_TTL_MS, AssistOfferReply, AssistWorkerMeta, RelayEndpointConfig,
            SignedAssistOffer, generate_assist_code, normalize_assist_code,
        },
        hub::hex_of_len,
    };
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};
    use std::{
        collections::HashMap,
        fs,
        io::{self, BufRead, BufReader, Write},
        net::{Shutdown, SocketAddr, TcpListener, TcpStream},
        path::{Path, PathBuf},
        process::{Command, Stdio},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicU64, Ordering},
            mpsc,
        },
        thread,
        time::{Duration, Instant},
    };

    const STREAM_ACCEPT_TIMEOUT: Duration = Duration::from_secs(15);
    const ASSIST_REPLY_TIMEOUT: Duration = Duration::from_secs(45);
    const HUB_IDLE_TIMEOUT: Duration = Duration::from_secs(65);
    const MAX_PASSCODE_FAILURES: u32 = 5;
    const MAX_PENDING_STREAMS: usize = 512;
    const MAX_ACTIVE_ASSISTS: usize = 2048;

    #[derive(Subcommand)]
    pub enum CommandLine {
        /// Start the zero-trust blind TCP/TLS Relay server.
        Start {
            #[arg(long)]
            state_dir: Option<PathBuf>,
            #[arg(long, default_value = "127.0.0.1:7445")]
            bind: SocketAddr,
            /// Start the Relay server detached in the background and return its status.
            #[arg(long)]
            background: bool,
        },
        /// Report whether the Relay server is running.
        Status {
            #[arg(long)]
            state_dir: Option<PathBuf>,
        },
        /// Stop a background Relay server recorded in the state directory.
        Stop {
            #[arg(long)]
            state_dir: Option<PathBuf>,
        },
    }

    impl CommandLine {
        pub fn run(self) -> Result<Value> {
            match self {
                Self::Start {
                    state_dir,
                    bind,
                    background,
                } => {
                    if background {
                        start_background(state_dir.as_deref(), bind)
                    } else {
                        start_foreground(&network::state_dir(state_dir.as_deref(), "Relay")?, bind)
                    }
                }
                Self::Status { state_dir } => status(state_dir.as_deref()),
                Self::Stop { state_dir } => stop_background(state_dir.as_deref()),
            }
        }
    }

    #[derive(Clone, Serialize, Deserialize)]
    struct RelayRuntimePid {
        pid: i32,
        addr: String,
    }

    fn pid_alive(pid: i32) -> bool {
        pid > 0 && nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
    }

    pub fn status(dir: Option<&Path>) -> Result<Value> {
        let dir = network::state_dir(dir, "Relay")?;
        let pid_file = dir.join("relay.pid");
        let runtime = if pid_file.try_exists()? {
            network::read_json::<RelayRuntimePid>(&pid_file)
                .ok()
                .filter(|r| pid_alive(r.pid))
        } else {
            None
        };
        Ok(json!({
            "running": runtime.is_some(),
            "pid": runtime.as_ref().map(|r| r.pid),
            "addr": runtime.as_ref().map(|r| r.addr.clone()),
        }))
    }

    pub fn start_background(dir: Option<&Path>, bind: SocketAddr) -> Result<Value> {
        let dir = network::state_dir(dir, "Relay")?;
        let pid_file = dir.join("relay.pid");
        if pid_file.try_exists()?
            && let Ok(existing) = network::read_json::<RelayRuntimePid>(&pid_file)
            && pid_alive(existing.pid)
        {
            return status(Some(&dir));
        }

        let exe = std::env::current_exe().context("locate qiao executable")?;
        let mut cmd = Command::new(exe);
        cmd.args(["relay", "start", "--state-dir"])
            .arg(&dir)
            .args(["--bind", &bind.to_string()]);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().context("spawn background Relay process")?;
        let stdout = child.stdout.take().context("capture Relay startup output")?;
        let mut reader = BufReader::new(stdout);
        let mut first_line = String::new();
        let n = reader.read_line(&mut first_line)?;
        if n == 0 {
            let out = child.wait_with_output()?;
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            bail!(
                "background Relay exited before listening: {}",
                if err.is_empty() { "unknown error" } else { &err }
            );
        }
        let ready: Value = serde_json::from_str(first_line.trim())
            .context("unexpected Relay startup handshake")?;
        let addr = ready["addr"]
            .as_str()
            .context("missing Relay listen address")?
            .to_owned();
        let record = RelayRuntimePid {
            pid: child.id() as i32,
            addr,
        };
        network::save_json(&pid_file, &record, true)?;
        drop(reader);
        drop(child);
        status(Some(&dir))
    }

    pub fn stop_background(dir: Option<&Path>) -> Result<Value> {
        let dir = network::state_dir(dir, "Relay")?;
        let pid_file = dir.join("relay.pid");
        if !pid_file.try_exists()? {
            return Ok(json!({"stopped": false, "running": false}));
        }
        let record: RelayRuntimePid = network::read_json(&pid_file)?;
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

    fn start_foreground(dir: &Path, bind: SocketAddr) -> Result<Value> {
        let mut handle = spawn_relay_server(bind)?;
        let addr = handle.addr_string();
        let pid = std::process::id() as i32;
        let _ = network::save_json(
            &dir.join("relay.pid"),
            &RelayRuntimePid {
                pid,
                addr: addr.clone(),
            },
            true,
        );
        println!("{}", json!({"addr": addr, "pid": pid}));
        io::stdout().flush()?;
        if let Some(worker) = handle.worker.take() {
            let _ = worker.join();
        }
        Ok(json!({"stopped": true}))
    }

    enum HubControlMsg {
        OpenStream(String),
        Pong,
        Close,
    }

    struct RegisteredHub {
        generation: u64,
        secret_hash: String,
        tunnel_token_hash: String,
        control_tx: mpsc::SyncSender<HubControlMsg>,
    }

    struct PendingStream {
        hub_id: String,
        secret_hash: String,
        sender: mpsc::SyncSender<TcpStream>,
    }

    struct AssistOfferExchange {
        signed_offer: SignedAssistOffer,
        reply_tx: mpsc::SyncSender<std::result::Result<AssistOfferReply, String>>,
    }

    struct PendingAssist {
        generation: u64,
        passcode_verifier: String,
        #[allow(dead_code)]
        meta: AssistWorkerMeta,
        expires_at_ms: i64,
        failed_attempts: u32,
        offer_tx: mpsc::SyncSender<AssistOfferExchange>,
    }

    struct RelayState {
        stop: AtomicBool,
        next_gen: AtomicU64,
        hubs: Mutex<HashMap<String, RegisteredHub>>,
        pending_streams: Mutex<HashMap<String, PendingStream>>,
        assists: Mutex<HashMap<String, PendingAssist>>,
    }

    impl RelayState {
        fn new() -> Self {
            Self {
                stop: AtomicBool::new(false),
                next_gen: AtomicU64::new(1),
                hubs: Mutex::new(HashMap::new()),
                pending_streams: Mutex::new(HashMap::new()),
                assists: Mutex::new(HashMap::new()),
            }
        }

        fn next_generation(&self) -> u64 {
            self.next_gen.fetch_add(1, Ordering::Relaxed)
        }

        fn shutdown(&self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Ok(mut hubs) = self.hubs.lock() {
                for (_, hub) in hubs.drain() {
                    let _ = hub.control_tx.try_send(HubControlMsg::Close);
                }
            }
            if let Ok(mut pending) = self.pending_streams.lock() {
                pending.clear();
            }
            if let Ok(mut assists) = self.assists.lock() {
                assists.clear();
            }
        }
    }

    /// Cleanly stoppable handle to an in-process zero-trust Relay server.
    pub struct RelayServerHandle {
        addr: SocketAddr,
        state: Arc<RelayState>,
        worker: Option<thread::JoinHandle<()>>,
    }

    impl RelayServerHandle {
        pub fn addr(&self) -> SocketAddr {
            self.addr
        }

        pub fn addr_string(&self) -> String {
            self.addr.to_string()
        }

        pub fn stop(&self) {
            self.state.shutdown();
        }
    }

    impl Drop for RelayServerHandle {
        fn drop(&mut self) {
            self.stop();
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    /// Spawn a zero-trust blind TCP/TLS Relay server bound to `bind`.
    pub fn spawn_relay_server(bind: SocketAddr) -> Result<RelayServerHandle> {
        let listener = TcpListener::bind(bind).context("bind Relay listener")?;
        listener
            .set_nonblocking(true)
            .context("configure nonblocking Relay listener")?;
        let addr = listener.local_addr()?;
        let state = Arc::new(RelayState::new());
        let bg_state = Arc::clone(&state);

        let worker = thread::spawn(move || {
            while !bg_state.stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if bg_state.stop.load(Ordering::SeqCst) {
                            break;
                        }
                        let _ = stream.set_nonblocking(false);
                        let conn_state = Arc::clone(&bg_state);
                        thread::spawn(move || {
                            let _ = handle_connection(conn_state, stream);
                        });
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => {
                        if bg_state.stop.load(Ordering::SeqCst) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        });

        Ok(RelayServerHandle {
            addr,
            state,
            worker: Some(worker),
        })
    }

    fn valid_hub_id(id: &str) -> bool {
        (1..=128).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    }

    fn send_error(stream: &mut TcpStream, msg: &str) {
        let _ = write_json_line(stream, &json!({ "ok": false, "error": msg }));
    }

    fn handle_connection(state: Arc<RelayState>, mut stream: TcpStream) -> Result<()> {
        let _ = stream.set_nodelay(true);
        stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
        let mut acc = LineAccumulator::new(MAX_HEADER_LINE_BYTES);
        let Some(first_line) = acc.read_line_with_timeout(&mut stream, HANDSHAKE_TIMEOUT)? else {
            return Ok(());
        };
        let trimmed = first_line.trim();

        // Support legacy text command: REGISTER_HUB <hub_id> <hub_secret_hash> [tunnel_token_hash]
        if let Some(rest) = trimmed.strip_prefix("REGISTER_HUB ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if !(2..=3).contains(&parts.len()) {
                send_error(&mut stream, "invalid REGISTER_HUB syntax");
                return Ok(());
            }
            let hub_id = parts[0].to_owned();
            let secret_hash = parts[1].to_ascii_lowercase();
            let tunnel_token_hash = parts
                .get(2)
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| secret_hash.clone());
            return handle_register_hub(state, stream, acc, hub_id, secret_hash, tunnel_token_hash);
        }

        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => {
                send_error(&mut stream, "invalid JSON control header");
                return Ok(());
            }
        };

        match req["op"].as_str() {
            Some("register_hub") => {
                let Some(hub_id) = req["hub_id"].as_str().map(str::to_owned) else {
                    send_error(&mut stream, "missing hub_id");
                    return Ok(());
                };
                let Some(secret_hash) = req["secret_hash"].as_str().map(str::to_ascii_lowercase)
                else {
                    send_error(&mut stream, "missing secret_hash");
                    return Ok(());
                };
                let tunnel_token_hash = req["tunnel_token_hash"]
                    .as_str()
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_else(|| secret_hash.clone());
                handle_register_hub(state, stream, acc, hub_id, secret_hash, tunnel_token_hash)
            }
            Some("accept_stream") => handle_accept_stream(state, stream, &req),
            Some("connect_hub") => handle_connect_hub(state, stream, &req),
            Some("register_assist") => handle_register_assist(state, stream, acc, &req),
            Some("offer_assist") => handle_offer_assist(state, stream, &req),
            _ => {
                send_error(&mut stream, "unknown relay op");
                Ok(())
            }
        }
    }

    fn handle_register_hub(
        state: Arc<RelayState>,
        mut stream: TcpStream,
        mut acc: LineAccumulator,
        hub_id: String,
        secret_hash: String,
        tunnel_token_hash: String,
    ) -> Result<()> {
        if !valid_hub_id(&hub_id)
            || !hex_of_len(&secret_hash, 64)
            || !hex_of_len(&tunnel_token_hash, 64)
        {
            send_error(&mut stream, "invalid hub_id or credential digest");
            return Ok(());
        }

        let generation = state.next_generation();
        let (tx, rx) = mpsc::sync_channel::<HubControlMsg>(128);

        {
            let mut hubs = state.hubs.lock().expect("relay hubs lock");
            if let Some(existing) = hubs.get(&hub_id)
                && !constant_time_eq(existing.secret_hash.as_bytes(), secret_hash.as_bytes())
            {
                send_error(&mut stream, "hub_id already registered with different secret");
                return Ok(());
            }
            if let Some(old) = hubs.insert(
                hub_id.clone(),
                RegisteredHub {
                    generation,
                    secret_hash,
                    tunnel_token_hash,
                    control_tx: tx.clone(),
                },
            ) {
                let _ = old.control_tx.try_send(HubControlMsg::Close);
            }
        }

        write_json_line(&mut stream, &json!({ "ok": true }))?;

        let writer_closed = Arc::new(AtomicBool::new(false));
        let writer_closed_bg = Arc::clone(&writer_closed);
        let state_writer = Arc::clone(&state);
        let mut write_stream = stream.try_clone()?;
        let writer_handle = thread::spawn(move || {
            let _ = write_stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
            loop {
                if state_writer.stop.load(Ordering::SeqCst) {
                    break;
                }
                match rx.recv_timeout(KEEPALIVE_INTERVAL) {
                    Ok(HubControlMsg::OpenStream(stream_id)) => {
                        if write_json_line(
                            &mut write_stream,
                            &json!({ "op": "open_stream", "stream_id": stream_id }),
                        )
                        .is_err()
                        {
                            break;
                        }
                    }
                    Ok(HubControlMsg::Pong) => {
                        if write_json_line(&mut write_stream, &json!({ "op": "pong" })).is_err() {
                            break;
                        }
                    }
                    Ok(HubControlMsg::Close) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if write_json_line(&mut write_stream, &json!({ "op": "ping" })).is_err() {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            writer_closed_bg.store(true, Ordering::SeqCst);
            let _ = write_stream.shutdown(Shutdown::Both);
        });

        let _ = stream.set_read_timeout(Some(POLL_INTERVAL));
        let mut last_seen = Instant::now();
        while !state.stop.load(Ordering::SeqCst) && !writer_closed.load(Ordering::SeqCst) {
            match acc.read_line(&mut stream) {
                Ok(Some(line)) => {
                    last_seen = Instant::now();
                    if let Ok(msg) = serde_json::from_str::<Value>(&line) {
                        match msg["op"].as_str() {
                            Some("ping") => {
                                let _ = tx.try_send(HubControlMsg::Pong);
                            }
                            Some("pong") => {}
                            _ => {}
                        }
                    }
                }
                Ok(None) => break,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if last_seen.elapsed() > HUB_IDLE_TIMEOUT {
                        break;
                    }
                }
                Err(_) => break,
            }
        }

        let _ = tx.try_send(HubControlMsg::Close);
        let _ = stream.shutdown(Shutdown::Both);
        let _ = writer_handle.join();

        if let Ok(mut hubs) = state.hubs.lock()
            && hubs.get(&hub_id).is_some_and(|h| h.generation == generation)
        {
            hubs.remove(&hub_id);
        }
        Ok(())
    }

    fn handle_accept_stream(
        state: Arc<RelayState>,
        mut stream: TcpStream,
        req: &Value,
    ) -> Result<()> {
        let Some(stream_id) = req["stream_id"].as_str() else {
            send_error(&mut stream, "missing stream_id");
            return Ok(());
        };
        let Some(hub_id) = req["hub_id"].as_str() else {
            send_error(&mut stream, "missing hub_id");
            return Ok(());
        };
        let Some(secret) = req["secret"].as_str() else {
            send_error(&mut stream, "missing secret");
            return Ok(());
        };

        let secret_hash = sha256_hex(secret.as_bytes());
        let pending = {
            let mut map = state.pending_streams.lock().expect("pending streams lock");
            let matches = map.get(stream_id).is_some_and(|entry| {
                entry.hub_id == hub_id
                    && constant_time_eq(entry.secret_hash.as_bytes(), secret_hash.as_bytes())
            });
            if matches {
                map.remove(stream_id)
            } else {
                None
            }
        };

        let Some(pending) = pending else {
            send_error(&mut stream, "unknown or unauthorized stream_id");
            return Ok(());
        };

        write_json_line(&mut stream, &json!({ "ok": true }))?;
        let _ = pending.sender.send(stream);
        Ok(())
    }

    fn handle_connect_hub(
        state: Arc<RelayState>,
        mut worker_stream: TcpStream,
        req: &Value,
    ) -> Result<()> {
        let Some(hub_id) = req["hub_id"].as_str() else {
            send_error(&mut worker_stream, "missing hub_id");
            return Ok(());
        };
        let Some(tunnel_token) = req["tunnel_token"].as_str() else {
            send_error(&mut worker_stream, "missing tunnel_token");
            return Ok(());
        };

        let token_hash = sha256_hex(tunnel_token.as_bytes());
        let (control_tx, secret_hash) = {
            let hubs = state.hubs.lock().expect("relay hubs lock");
            let Some(hub) = hubs.get(hub_id) else {
                send_error(&mut worker_stream, "hub not connected");
                return Ok(());
            };
            if !constant_time_eq(hub.tunnel_token_hash.as_bytes(), token_hash.as_bytes()) {
                send_error(&mut worker_stream, "unauthorized tunnel token");
                return Ok(());
            }
            (hub.control_tx.clone(), hub.secret_hash.clone())
        };

        let stream_id = random_hex(16)?;
        let (tx, rx) = mpsc::sync_channel::<TcpStream>(1);
        {
            let mut pending = state.pending_streams.lock().expect("pending streams lock");
            if pending.len() >= MAX_PENDING_STREAMS {
                send_error(&mut worker_stream, "relay busy");
                return Ok(());
            }
            pending.insert(
                stream_id.clone(),
                PendingStream {
                    hub_id: hub_id.to_owned(),
                    secret_hash,
                    sender: tx,
                },
            );
        }

        if control_tx
            .try_send(HubControlMsg::OpenStream(stream_id.clone()))
            .is_err()
        {
            state
                .pending_streams
                .lock()
                .expect("pending streams lock")
                .remove(&stream_id);
            send_error(&mut worker_stream, "hub control channel unavailable");
            return Ok(());
        }

        let deadline = Instant::now() + STREAM_ACCEPT_TIMEOUT;
        let hub_stream = loop {
            if state.stop.load(Ordering::SeqCst) {
                state
                    .pending_streams
                    .lock()
                    .expect("pending streams lock")
                    .remove(&stream_id);
                send_error(&mut worker_stream, "relay shutting down");
                return Ok(());
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                state
                    .pending_streams
                    .lock()
                    .expect("pending streams lock")
                    .remove(&stream_id);
                send_error(&mut worker_stream, "timed out waiting for hub stream");
                return Ok(());
            };
            match rx.recv_timeout(remaining.min(POLL_INTERVAL)) {
                Ok(stream) => break stream,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    state
                        .pending_streams
                        .lock()
                        .expect("pending streams lock")
                        .remove(&stream_id);
                    send_error(&mut worker_stream, "hub aborted stream");
                    return Ok(());
                }
            }
        };

        write_json_line(&mut worker_stream, &json!({ "ok": true }))?;
        splice_streams(worker_stream, hub_stream)
    }

    fn handle_register_assist(
        state: Arc<RelayState>,
        mut stream: TcpStream,
        mut acc: LineAccumulator,
        req: &Value,
    ) -> Result<()> {
        let Some(passcode_verifier) = req["passcode_verifier"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 128)
        else {
            send_error(&mut stream, "invalid passcode_verifier");
            return Ok(());
        };
        let meta: AssistWorkerMeta = match serde_json::from_value(req["meta"].clone()) {
            Ok(m) => m,
            Err(_) => {
                send_error(&mut stream, "invalid assist worker metadata");
                return Ok(());
            }
        };
        let requested_code = match req["assist_code"].as_str() {
            Some(raw) => match normalize_assist_code(raw) {
                Some(norm) => Some(norm),
                None => {
                    send_error(&mut stream, "invalid assist_code");
                    return Ok(());
                }
            },
            None => None,
        };

        let now = now_ms();
        let expires_at_ms = now + ASSIST_TTL_MS;
        let generation = state.next_generation();
        let (offer_tx, offer_rx) = mpsc::sync_channel::<AssistOfferExchange>(1);

        let assist_code = {
            let mut assists = state.assists.lock().expect("relay assists lock");
            assists.retain(|_, entry| entry.expires_at_ms > now);
            if assists.len() >= MAX_ACTIVE_ASSISTS {
                send_error(&mut stream, "relay assist capacity exceeded");
                return Ok(());
            }
            let code = if let Some(req_code) = requested_code {
                if assists.contains_key(&req_code) {
                    send_error(&mut stream, "assist code already in use");
                    return Ok(());
                }
                req_code
            } else {
                let mut chosen = None;
                for _ in 0..32 {
                    let candidate = generate_assist_code()?;
                    if !assists.contains_key(&candidate) {
                        chosen = Some(candidate);
                        break;
                    }
                }
                let Some(code) = chosen else {
                    send_error(&mut stream, "failed to allocate assist code");
                    return Ok(());
                };
                code
            };
            assists.insert(
                code.clone(),
                PendingAssist {
                    generation,
                    passcode_verifier: passcode_verifier.to_owned(),
                    meta,
                    expires_at_ms,
                    failed_attempts: 0,
                    offer_tx,
                },
            );
            code
        };

        write_json_line(
            &mut stream,
            &json!({
                "ok": true,
                "assist_code": assist_code,
                "expires_at_ms": expires_at_ms,
            }),
        )?;

        let _ = stream.set_read_timeout(Some(POLL_INTERVAL));

        let exchange = loop {
            if state.stop.load(Ordering::SeqCst) || now_ms() >= expires_at_ms {
                remove_assist_if_gen(&state, &assist_code, generation);
                let _ = write_json_line(
                    &mut stream,
                    &json!({ "op": "expired", "reason": "ttl_expired" }),
                );
                return Ok(());
            }
            match offer_rx.try_recv() {
                Ok(ex) => break ex,
                Err(mpsc::TryRecvError::Disconnected) => {
                    // Entry was removed (e.g., invalidated after 5 failed passcode attempts).
                    let _ = write_json_line(
                        &mut stream,
                        &json!({ "op": "expired", "reason": "invalidated" }),
                    );
                    return Ok(());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }

            // Poll Worker socket to detect disconnect or respond to keepalive pings.
            match acc.read_line(&mut stream) {
                Ok(Some(line)) => {
                    if let Ok(msg) = serde_json::from_str::<Value>(&line)
                        && msg["op"].as_str() == Some("ping")
                    {
                        let _ = write_json_line(&mut stream, &json!({ "op": "pong" }));
                    }
                }
                Ok(None) => {
                    remove_assist_if_gen(&state, &assist_code, generation);
                    return Ok(());
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => {
                    remove_assist_if_gen(&state, &assist_code, generation);
                    return Ok(());
                }
            }
        };

        // Forward signed offer to waiting Worker and await offer_reply (timeout 45s).
        if let Err(err) = write_json_line(
            &mut stream,
            &json!({
                "op": "offer",
                "signed_offer": exchange.signed_offer,
            }),
        ) {
            let _ = exchange
                .reply_tx
                .send(Err(format!("failed to deliver offer to worker: {err}")));
            return Ok(());
        }

        let deadline = Instant::now() + ASSIST_REPLY_TIMEOUT;
        let reply_result = loop {
            if state.stop.load(Ordering::SeqCst) {
                break Err("relay shutting down".into());
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break Err("worker offer reply timed out".into());
            };
            let _ = stream.set_read_timeout(Some(remaining.min(POLL_INTERVAL)));
            match acc.read_line(&mut stream) {
                Ok(Some(line)) => match serde_json::from_str::<Value>(&line) {
                    Ok(msg) if msg["op"].as_str() == Some("offer_reply") => {
                        match serde_json::from_value::<AssistOfferReply>(msg["reply"].clone()) {
                            Ok(reply) => break Ok(reply),
                            Err(err) => break Err(format!("invalid worker offer_reply: {err}")),
                        }
                    }
                    Ok(msg) if msg["op"].as_str() == Some("ping") => {
                        let _ = write_json_line(&mut stream, &json!({ "op": "pong" }));
                    }
                    Ok(_) => break Err("unexpected message from worker while awaiting reply".into()),
                    Err(err) => break Err(format!("malformed worker reply: {err}")),
                },
                Ok(None) => break Err("worker disconnected before replying to offer".into()),
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(err) => break Err(format!("error reading worker reply: {err}")),
            }
        };

        let _ = exchange.reply_tx.send(reply_result);
        Ok(())
    }

    fn remove_assist_if_gen(state: &RelayState, assist_code: &str, generation: u64) {
        if let Ok(mut assists) = state.assists.lock()
            && assists
                .get(assist_code)
                .is_some_and(|e| e.generation == generation)
        {
            assists.remove(assist_code);
        }
    }

    fn handle_offer_assist(
        state: Arc<RelayState>,
        mut stream: TcpStream,
        req: &Value,
    ) -> Result<()> {
        let Some(raw_code) = req["assist_code"].as_str() else {
            send_error(&mut stream, "missing assist_code");
            return Ok(());
        };
        let Some(assist_code) = normalize_assist_code(raw_code) else {
            send_error(&mut stream, "invalid assist_code");
            return Ok(());
        };
        let Some(verifier) = req["passcode_verifier"].as_str().map(str::trim) else {
            send_error(&mut stream, "missing passcode_verifier");
            return Ok(());
        };
        let signed_offer: SignedAssistOffer =
            match serde_json::from_value(req["signed_offer"].clone()) {
                Ok(o) => o,
                Err(_) => {
                    send_error(&mut stream, "invalid signed_offer");
                    return Ok(());
                }
            };

        let now = now_ms();
        let entry = {
            let mut assists = state.assists.lock().expect("relay assists lock");
            let Some(existing) = assists.get_mut(&assist_code) else {
                send_error(&mut stream, "assist code not found or expired");
                return Ok(());
            };
            if existing.expires_at_ms <= now {
                assists.remove(&assist_code);
                send_error(&mut stream, "assist code expired");
                return Ok(());
            }
            if !constant_time_eq(existing.passcode_verifier.as_bytes(), verifier.as_bytes()) {
                existing.failed_attempts += 1;
                if existing.failed_attempts >= MAX_PASSCODE_FAILURES {
                    assists.remove(&assist_code);
                }
                send_error(&mut stream, "invalid passcode");
                return Ok(());
            }
            // Single-use: consume the assist entry immediately upon verification.
            assists.remove(&assist_code).expect("entry just verified")
        };

        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if entry
            .offer_tx
            .try_send(AssistOfferExchange {
                signed_offer,
                reply_tx,
            })
            .is_err()
        {
            send_error(&mut stream, "worker disconnected");
            return Ok(());
        }

        let deadline = Instant::now() + ASSIST_REPLY_TIMEOUT;
        loop {
            if state.stop.load(Ordering::SeqCst) {
                send_error(&mut stream, "relay shutting down");
                return Ok(());
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                send_error(&mut stream, "worker offer reply timed out");
                return Ok(());
            };
            match reply_rx.recv_timeout(remaining.min(POLL_INTERVAL)) {
                Ok(Ok(reply)) => {
                    write_json_line(&mut stream, &json!({ "ok": true, "reply": reply }))?;
                    return Ok(());
                }
                Ok(Err(err)) => {
                    send_error(&mut stream, &err);
                    return Ok(());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    send_error(&mut stream, "worker disconnected");
                    return Ok(());
                }
            }
        }
    }

    /// Outbound persistent control bridge from a Control Hub to a Relay server.
    ///
    /// Auto-reconnects on transient network drops and accepts incoming tunneled TCP streams
    /// by invoking `on_stream` (typically pointing straight at the Hub's TLS `serve_connection`).
    pub struct HubRelayBridge {
        relay_addr: String,
        hub_id: String,
        tunnel_token: String,
        connected: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
        worker: Option<thread::JoinHandle<()>>,
    }

    impl HubRelayBridge {
        pub fn start(
            relay_addr: impl Into<String>,
            hub_id: impl Into<String>,
            hub_secret: impl Into<String>,
            tunnel_token: impl Into<String>,
            on_stream: Arc<dyn Fn(TcpStream) + Send + Sync>,
        ) -> Result<Self> {
            let relay_addr = relay_addr.into();
            let hub_id = hub_id.into();
            let hub_secret = hub_secret.into();
            let tunnel_token = tunnel_token.into();
            ensure!(!relay_addr.trim().is_empty(), "relay_addr must not be empty");
            ensure!(valid_hub_id(&hub_id), "invalid hub_id");
            ensure!(!hub_secret.trim().is_empty(), "hub_secret must not be empty");
            ensure!(
                !tunnel_token.trim().is_empty(),
                "tunnel_token must not be empty"
            );

            let connected = Arc::new(AtomicBool::new(false));
            let stop = Arc::new(AtomicBool::new(false));

            let bg_relay = relay_addr.clone();
            let bg_hub_id = hub_id.clone();
            let bg_secret = hub_secret;
            let bg_tunnel_token = tunnel_token.clone();
            let bg_connected = Arc::clone(&connected);
            let bg_stop = Arc::clone(&stop);

            let worker = thread::spawn(move || {
                hub_bridge_loop(
                    &bg_relay,
                    &bg_hub_id,
                    &bg_secret,
                    &bg_tunnel_token,
                    &bg_connected,
                    &bg_stop,
                    on_stream,
                );
            });

            Ok(Self {
                relay_addr,
                hub_id,
                tunnel_token,
                connected,
                stop,
                worker: Some(worker),
            })
        }

        pub fn hub_id(&self) -> &str {
            &self.hub_id
        }

        pub fn tunnel_token(&self) -> &str {
            &self.tunnel_token
        }

        pub fn relay_addr(&self) -> &str {
            &self.relay_addr
        }

        pub fn endpoint_config(&self) -> RelayEndpointConfig {
            RelayEndpointConfig {
                relay_addr: self.relay_addr.clone(),
                hub_id: self.hub_id.clone(),
                tunnel_token: self.tunnel_token.clone(),
            }
        }

        pub fn is_connected(&self) -> bool {
            self.connected.load(Ordering::SeqCst)
        }

        pub fn wait_connected(&self, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            while !self.stop.load(Ordering::SeqCst) {
                if self.is_connected() {
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
                thread::sleep(Duration::from_millis(20));
            }
            false
        }

        pub fn stop(&self) {
            self.stop.store(true, Ordering::SeqCst);
        }
    }

    impl Drop for HubRelayBridge {
        fn drop(&mut self) {
            self.stop();
            if let Some(handle) = self.worker.take() {
                let _ = handle.join();
            }
        }
    }

    fn sleep_interruptible(duration: Duration, stop: &AtomicBool) {
        let deadline = Instant::now() + duration;
        while !stop.load(Ordering::SeqCst) && Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            thread::sleep(rem.min(Duration::from_millis(50)));
        }
    }

    fn hub_bridge_loop(
        relay_addr: &str,
        hub_id: &str,
        hub_secret: &str,
        tunnel_token: &str,
        connected: &AtomicBool,
        stop: &AtomicBool,
        on_stream: Arc<dyn Fn(TcpStream) + Send + Sync>,
    ) {
        let secret_hash = sha256_hex(hub_secret.as_bytes());
        let tunnel_token_hash = sha256_hex(tunnel_token.as_bytes());
        let mut backoff = Duration::from_millis(200);

        while !stop.load(Ordering::SeqCst) {
            let mut ctrl = match connect_tcp(relay_addr, Duration::from_secs(5)) {
                Ok(s) => s,
                Err(_) => {
                    connected.store(false, Ordering::SeqCst);
                    sleep_interruptible(backoff, stop);
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                    continue;
                }
            };

            let reg_ok = (|| -> Result<bool> {
                write_json_line(
                    &mut ctrl,
                    &json!({
                        "op": "register_hub",
                        "hub_id": hub_id,
                        "secret_hash": secret_hash,
                        "tunnel_token_hash": tunnel_token_hash,
                    }),
                )?;
                let mut acc = LineAccumulator::new(MAX_HEADER_LINE_BYTES);
                let Some(line) = acc.read_line_with_timeout(&mut ctrl, Duration::from_secs(5))?
                else {
                    return Ok(false);
                };
                let resp: Value = serde_json::from_str(&line)?;
                Ok(resp["ok"].as_bool().unwrap_or(false))
            })();

            if !matches!(reg_ok, Ok(true)) {
                connected.store(false, Ordering::SeqCst);
                sleep_interruptible(backoff, stop);
                backoff = (backoff * 2).min(Duration::from_secs(5));
                continue;
            }

            connected.store(true, Ordering::SeqCst);
            backoff = Duration::from_millis(200);

            let _ = ctrl.set_read_timeout(Some(POLL_INTERVAL));
            let _ = ctrl.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
            let mut acc = LineAccumulator::new(MAX_HEADER_LINE_BYTES);
            let mut last_activity = Instant::now();
            let mut last_ping = Instant::now();

            while !stop.load(Ordering::SeqCst) {
                match acc.read_line(&mut ctrl) {
                    Ok(Some(line)) => {
                        last_activity = Instant::now();
                        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                            continue;
                        };
                        match msg["op"].as_str() {
                            Some("ping") => {
                                if write_json_line(&mut ctrl, &json!({ "op": "pong" })).is_err() {
                                    break;
                                }
                            }
                            Some("pong") => {}
                            Some("open_stream") => {
                                if let Some(stream_id) = msg["stream_id"].as_str() {
                                    let r_addr = relay_addr.to_owned();
                                    let h_id = hub_id.to_owned();
                                    let h_secret = hub_secret.to_owned();
                                    let s_id = stream_id.to_owned();
                                    let cb = Arc::clone(&on_stream);
                                    thread::spawn(move || {
                                        if let Ok(stream) =
                                            accept_relay_stream(&r_addr, &s_id, &h_id, &h_secret)
                                        {
                                            cb(stream);
                                        }
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                    Ok(None) => break,
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        if last_activity.elapsed() > HUB_IDLE_TIMEOUT {
                            break;
                        }
                        if last_ping.elapsed() >= KEEPALIVE_INTERVAL {
                            if write_json_line(&mut ctrl, &json!({ "op": "ping" })).is_err() {
                                break;
                            }
                            last_ping = Instant::now();
                        }
                    }
                    Err(_) => break,
                }
            }

            connected.store(false, Ordering::SeqCst);
            let _ = ctrl.shutdown(Shutdown::Both);
            if !stop.load(Ordering::SeqCst) {
                sleep_interruptible(backoff, stop);
                backoff = (backoff * 2).min(Duration::from_secs(5));
            }
        }
        connected.store(false, Ordering::SeqCst);
    }

    fn accept_relay_stream(
        relay_addr: &str,
        stream_id: &str,
        hub_id: &str,
        hub_secret: &str,
    ) -> Result<TcpStream> {
        let mut stream = connect_tcp(relay_addr, HANDSHAKE_TIMEOUT)?;
        write_json_line(
            &mut stream,
            &json!({
                "op": "accept_stream",
                "stream_id": stream_id,
                "hub_id": hub_id,
                "secret": hub_secret,
            }),
        )?;
        let mut acc = LineAccumulator::new(MAX_HEADER_LINE_BYTES);
        let line = acc
            .read_line_with_timeout(&mut stream, HANDSHAKE_TIMEOUT)?
            .context("relay closed stream before accept_stream reply")?;
        let resp: Value = serde_json::from_str(&line)?;
        ensure!(
            resp["ok"].as_bool().unwrap_or(false),
            "relay rejected accept_stream: {}",
            resp["error"].as_str().unwrap_or("unknown error")
        );
        let _ = stream.set_nodelay(true);
        stream.set_read_timeout(Some(Duration::from_secs(60)))?;
        stream.set_write_timeout(Some(Duration::from_secs(60)))?;
        Ok(stream)
    }
}

#[cfg(unix)]
pub use server::{
    CommandLine, HubRelayBridge, RelayServerHandle, spawn_relay_server, start_background, status,
    stop_background,
};

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use qiao_protocol::discovery::{
        ASSIST_PROTOCOL_VERSION, AssistOffer, WorkerArch, WorkerOs, assist_passcode_verifier,
        generate_assist_code, generate_passcode, sign_assist_offer, verify_assist_offer,
    };
    use std::sync::mpsc;

    fn sample_meta() -> AssistWorkerMeta {
        AssistWorkerMeta {
            device_id: "dev-win-42".into(),
            name: "WinBox".into(),
            os: WorkerOs::Windows,
            arch: WorkerArch::X86_64,
            tools: vec!["codex".into()],
            labels: vec!["msvc".into()],
            max_concurrency: 2,
        }
    }

    fn sample_offer(relay_addr: &str) -> AssistOffer {
        AssistOffer {
            version: ASSIST_PROTOCOL_VERSION.into(),
            hub_id: "hub-studio".into(),
            hub_name: "Mac Studio".into(),
            hub_pin: "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                .into(),
            next_pin: None,
            local_key: None,
            next_local_key: None,
            enroll_token:
                "qenroll_1111111111111111111111111111111111111111111111111111111111111111".into(),
            relay_addr: Some(relay_addr.to_owned()),
            tunnel_token: Some("tun-token-123".into()),
            direct_addrs: vec![],
            sas_code: "482 917".into(),
            expires_at_ms: now_ms() + 60_000,
        }
    }

    #[test]
    fn assist_register_valid_offer_and_reply_roundtrip() -> Result<()> {
        let relay = spawn_relay_server("127.0.0.1:0".parse()?)?;
        let relay_addr = relay.addr_string();
        let passcode = generate_passcode()?;
        let code = generate_assist_code()?;
        let verifier = assist_passcode_verifier(&code, &passcode);

        let (code_tx, code_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let worker_relay = relay_addr.clone();
        let worker_code = code.clone();
        let worker_verifier = verifier.clone();
        let worker_passcode = passcode.clone();

        let worker_handle = thread::spawn(move || {
            register_assist_with_code_and_wait(
                &worker_relay,
                &worker_code,
                &worker_verifier,
                &sample_meta(),
                |registered_code, expires_at_ms| {
                    let _ = code_tx.send((registered_code.to_owned(), expires_at_ms));
                },
                |signed| {
                    ensure!(
                        verify_assist_offer(&worker_passcode, &signed)?,
                        "invalid signed assist offer"
                    );
                    Ok(AssistOfferReply {
                        accepted: true,
                        node_id: Some("node-win-42".into()),
                        name: Some("WinBox".into()),
                        reason: None,
                    })
                },
                &stop_worker,
            )
        });

        let (registered_code, expires_at_ms) = code_rx.recv_timeout(Duration::from_secs(5))?;
        assert_eq!(registered_code, code);
        assert!(expires_at_ms > now_ms());

        let offer = sample_offer(&relay_addr);
        let signed = sign_assist_offer(&passcode, &offer)?;
        let reply = send_assist_offer(&relay_addr, &registered_code, &verifier, &signed)?;
        assert!(reply.accepted);
        assert_eq!(reply.node_id.as_deref(), Some("node-win-42"));
        assert_eq!(reply.name.as_deref(), Some("WinBox"));

        let worker_reply = worker_handle
            .join()
            .expect("worker thread")?
            .expect("worker received offer");
        assert_eq!(worker_reply, reply);

        // Assist code is single-use: replaying the exact same offer must fail.
        let replay = send_assist_offer(&relay_addr, &registered_code, &verifier, &signed);
        assert!(replay.is_err());
        Ok(())
    }

    #[test]
    fn assist_wrong_passcode_locks_out_after_five_attempts() -> Result<()> {
        let relay = spawn_relay_server("127.0.0.1:0".parse()?)?;
        let relay_addr = relay.addr_string();
        let real_passcode = "K7M4P9";
        let good_verifier = assist_passcode_verifier("", real_passcode);
        let bad_verifier = assist_passcode_verifier("", "WRONG9");

        let (code_tx, code_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let worker_relay = relay_addr.clone();
        let worker_verifier = good_verifier.clone();

        let worker_handle = thread::spawn(move || {
            register_assist_and_wait(
                &worker_relay,
                &worker_verifier,
                &sample_meta(),
                |registered_code, _| {
                    let _ = code_tx.send(registered_code.to_owned());
                },
                |_| {
                    Ok(AssistOfferReply {
                        accepted: true,
                        node_id: Some("unexpected".into()),
                        name: None,
                        reason: None,
                    })
                },
                &stop_worker,
            )
        });

        let assigned_code = code_rx.recv_timeout(Duration::from_secs(5))?;
        let signed_bad = sign_assist_offer("WRONG9", &sample_offer(&relay_addr))?;

        for attempt in 1..=5 {
            let err = send_assist_offer(&relay_addr, &assigned_code, &bad_verifier, &signed_bad)
                .expect_err(&format!("attempt {attempt} should fail"));
            assert!(
                err.to_string().contains("invalid passcode"),
                "unexpected error on attempt {attempt}: {err}"
            );
        }

        // After 5 failures, the assist entry is invalidated so even the real passcode fails.
        let signed_good = sign_assist_offer(real_passcode, &sample_offer(&relay_addr))?;
        let after_lockout =
            send_assist_offer(&relay_addr, &assigned_code, &good_verifier, &signed_good)
                .expect_err("assist code must be invalidated after 5 failed attempts");
        assert!(
            after_lockout.to_string().contains("not found"),
            "unexpected error after lockout: {after_lockout}"
        );

        // Waiting worker should exit cleanly with Ok(None) upon invalidation.
        let worker_result = worker_handle.join().expect("worker thread")?;
        assert!(worker_result.is_none());
        Ok(())
    }

    #[test]
    fn blind_tcp_splice_works_through_hub_bridge_and_local_relay_proxy() -> Result<()> {
        let relay = spawn_relay_server("127.0.0.1:0".parse()?)?;
        let relay_addr = relay.addr_string();

        // Echo server callback simulating Hub TLS serve_connection over raw binary bytes.
        let bridge = HubRelayBridge::start(
            &relay_addr,
            "hub-test-1",
            "super-secret-hub-key",
            "tunnel-token-xyz",
            Arc::new(|mut stream: TcpStream| {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    // Transform bytes slightly to prove end-to-end Hub execution.
                    let mut reply = Vec::with_capacity(n + 5);
                    reply.extend_from_slice(b"ECHO:");
                    reply.extend_from_slice(&buf[..n]);
                    if stream.write_all(&reply).is_err() {
                        break;
                    }
                    let _ = stream.flush();
                }
            }),
        )?;
        assert!(
            bridge.wait_connected(Duration::from_secs(5)),
            "HubRelayBridge failed to register with Relay"
        );
        assert_eq!(bridge.hub_id(), "hub-test-1");
        assert_eq!(bridge.tunnel_token(), "tunnel-token-xyz");
        assert_eq!(bridge.relay_addr(), relay_addr);

        let proxy = LocalRelayProxy::from_config(&bridge.endpoint_config())?;

        // Test arbitrary binary payload including 0x00, 0x0a ('\n'), and 0xff bytes
        // to prove zero-overread and completely blind raw-byte splicing.
        let payload: Vec<u8> = (0u8..=255).collect();
        for round in 0..3 {
            let mut client = TcpStream::connect(proxy.local_addr())?;
            client.set_read_timeout(Some(Duration::from_secs(5)))?;
            client.set_write_timeout(Some(Duration::from_secs(5)))?;
            client.write_all(&payload)?;
            client.flush()?;
            client.shutdown(Shutdown::Write)?;

            let mut received = Vec::new();
            client.read_to_end(&mut received)?;
            let mut expected = Vec::with_capacity(payload.len() + 5);
            expected.extend_from_slice(b"ECHO:");
            expected.extend_from_slice(&payload);
            assert_eq!(received, expected, "mismatch on round {round}");
        }

        // Wrong tunnel token must be rejected by the Relay.
        let bad_proxy = LocalRelayProxy::start(&relay_addr, "hub-test-1", "wrong-tunnel-token")?;
        let mut bad_client = TcpStream::connect(bad_proxy.local_addr())?;
        bad_client.set_read_timeout(Some(Duration::from_secs(5)))?;
        let _ = bad_client.write_all(b"hello");
        let _ = bad_client.shutdown(Shutdown::Write);
        let mut out = Vec::new();
        let _ = bad_client.read_to_end(&mut out);
        assert!(out.is_empty(), "unauthorized tunnel must not reach Hub");

        drop(bad_proxy);
        drop(proxy);
        drop(bridge);
        drop(relay);
        Ok(())
    }

    #[test]
    fn hub_bridge_rejects_hijack_and_survives_same_secret_reconnect() -> Result<()> {
        let relay = spawn_relay_server("127.0.0.1:0".parse()?)?;
        let relay_addr = relay.addr_string();

        let bridge1 = HubRelayBridge::start(
            &relay_addr,
            "hub-protected",
            "secret-A",
            "token-A",
            Arc::new(|mut s: TcpStream| {
                let _ = s.write_all(b"v1");
            }),
        )?;
        assert!(bridge1.wait_connected(Duration::from_secs(5)));

        // Different secret for same hub_id must NOT hijack registration.
        let mut attacker = connect_tcp(&relay_addr, Duration::from_secs(5))?;
        write_json_line(
            &mut attacker,
            &json!({
                "op": "register_hub",
                "hub_id": "hub-protected",
                "secret_hash": qiao_protocol::crypto::sha256_hex(b"wrong-secret"),
                "tunnel_token_hash": qiao_protocol::crypto::sha256_hex(b"evil-token"),
            }),
        )?;
        let mut acc = LineAccumulator::new(MAX_HEADER_LINE_BYTES);
        let reply_line = acc
            .read_line_with_timeout(&mut attacker, Duration::from_secs(5))?
            .context("expected hijack rejection")?;
        let reply: Value = serde_json::from_str(&reply_line)?;
        assert_eq!(reply["ok"], json!(false));

        drop(bridge1);

        // Stale connection registered via legacy `REGISTER_HUB` text command can be cleanly
        // replaced by a new HubRelayBridge presenting the same secret.
        let secret_hash = qiao_protocol::crypto::sha256_hex(b"secret-A");
        let mut stale = connect_tcp(&relay_addr, Duration::from_secs(5))?;
        stale.write_all(format!("REGISTER_HUB hub-protected {secret_hash}\n").as_bytes())?;
        stale.flush()?;
        let stale_reply = acc
            .read_line_with_timeout(&mut stale, Duration::from_secs(5))?
            .context("expected legacy REGISTER_HUB reply")?;
        assert_eq!(serde_json::from_str::<Value>(&stale_reply)?["ok"], json!(true));

        let bridge2 = HubRelayBridge::start(
            &relay_addr,
            "hub-protected",
            "secret-A",
            "token-B",
            Arc::new(|mut s: TcpStream| {
                let _ = s.write_all(b"v2");
            }),
        )?;
        assert!(bridge2.wait_connected(Duration::from_secs(5)));

        let proxy = LocalRelayProxy::start(&relay_addr, "hub-protected", "token-B")?;
        let mut client = TcpStream::connect(proxy.local_addr())?;
        client.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut out = Vec::new();
        client.read_to_end(&mut out)?;
        assert_eq!(out, b"v2");

        drop(proxy);
        drop(bridge2);
        drop(stale);
        drop(relay);
        Ok(())
    }
}

#[cfg(test)]
mod client_tests {
    use super::*;

    struct SplitWouldBlockReader {
        chunks: Vec<io::Result<Vec<u8>>>,
        idx: usize,
        offset: usize,
    }

    impl Read for SplitWouldBlockReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            while self.idx < self.chunks.len() {
                match &self.chunks[self.idx] {
                    Ok(bytes) => {
                        if self.offset < bytes.len() {
                            let n = (bytes.len() - self.offset).min(buf.len());
                            buf[..n].copy_from_slice(&bytes[self.offset..self.offset + n]);
                            self.offset += n;
                            if self.offset >= bytes.len() {
                                self.idx += 1;
                                self.offset = 0;
                            }
                            return Ok(n);
                        }
                        self.idx += 1;
                        self.offset = 0;
                    }
                    Err(err) => {
                        let kind = err.kind();
                        self.idx += 1;
                        return Err(io::Error::new(kind, "injected"));
                    }
                }
            }
            Ok(0)
        }
    }

    #[test]
    fn line_accumulator_never_overreads_and_preserves_partial_bytes() -> Result<()> {
        let mut reader = SplitWouldBlockReader {
            chunks: vec![
                Ok(b"{\"ok\":".to_vec()),
                Err(io::Error::new(io::ErrorKind::WouldBlock, "pause")),
                Ok(b"true}\r\n\x16\x03\x01RAW_TLS".to_vec()),
            ],
            idx: 0,
            offset: 0,
        };
        let mut acc = LineAccumulator::new(64);
        let first = acc.read_line(&mut reader);
        assert_eq!(first.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        let line = acc.read_line(&mut reader)?.expect("complete line");
        assert_eq!(line, "{\"ok\":true}");

        // Remaining raw binary bytes after '\n' must still be untouched in the reader.
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail)?;
        assert_eq!(tail, b"\x16\x03\x01RAW_TLS");

        // Enforce maximum header line length.
        let mut big = io::Cursor::new(vec![b'a'; 100]);
        let mut small_acc = LineAccumulator::new(16);
        let err = small_acc.read_line(&mut big).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        Ok(())
    }
}

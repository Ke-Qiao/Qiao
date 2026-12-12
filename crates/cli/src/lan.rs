//! Cross-platform LAN UDP discovery (multicast + broadcast) and line-oriented JSON
//! TCP offer protocol for zero-copy same-Wi-Fi pairing and Direct Assist Codes.
//!
//! Compiles and runs identically on macOS, Linux, and Windows with zero extra dependencies.

use crate::network::now_ms;
use anyhow::{Context, Result, anyhow, bail, ensure};
use qiao_protocol::{
    crypto::random_hex,
    discovery::{
        AssistOfferReply, DiscoveredLanPeer, LAN_MULTICAST_V4, LAN_PROTOCOL_VERSION, LanBeacon,
        LanOffer, LanOfferReply, LanProbe, SignedAssistOffer,
    },
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const MAX_OFFER_LINE_BYTES: usize = 64 * 1024;
const OFFER_SERVER_READ_TIMEOUT: Duration = Duration::from_secs(30);
const OFFER_SERVER_WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const OFFER_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const OFFER_HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const OFFER_LAN_REPLY_TIMEOUT: Duration = Duration::from_secs(65);
const OFFER_DIRECT_ASSIST_TIMEOUT: Duration = Duration::from_secs(45);
const RESPONDER_POLL_TIMEOUT: Duration = Duration::from_millis(200);
const UNSOLICITED_BEACON_INTERVAL: Duration = Duration::from_secs(3);
const SCAN_REPROBE_DELAY: Duration = Duration::from_millis(400);
const MAX_CONCURRENT_OFFER_CONNS: usize = 32;

/// Determine the exact local LAN interface IP used to reach `target_ip` (e.g. a peer's Wi-Fi IP),
/// falling back to probing a public route (`192.0.2.1:9` / `8.8.8.8:80`) when no specific target
/// is provided or probing `target_ip` fails.
///
/// Uses an unconnected-style UDP `connect()` routing table lookup — no packets are emitted on the wire.
pub fn detect_lan_ip_for(target_ip: &str) -> Option<String> {
    if let Some(host) = extract_target_host(target_ip)
        && let Some(ip) = probe_local_ip_toward(&host, 9)
        && !ip.is_unspecified()
    {
        return Some(ip.to_string());
    }

    for (probe_host, probe_port) in [("192.0.2.1", 9u16), ("8.8.8.8", 80u16)] {
        if let Some(ip) = probe_local_ip_toward(probe_host, probe_port)
            && !ip.is_unspecified()
            && !ip.is_loopback()
        {
            return Some(ip.to_string());
        }
    }

    None
}

fn extract_target_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        return Some(sock.ip().to_string());
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(ip.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some((host, _)) = rest.split_once("]:")
        && !host.is_empty()
    {
        return Some(host.to_owned());
    }
    if let Some((host, port)) = trimmed.rsplit_once(':')
        && !host.contains(':')
        && port.parse::<u16>().is_ok()
        && !host.is_empty()
    {
        return Some(host.to_owned());
    }
    Some(trimmed.to_owned())
}

fn probe_local_ip_toward(host: &str, port: u16) -> Option<IpAddr> {
    let bind_addr = match host.parse::<IpAddr>() {
        Ok(IpAddr::V6(_)) => "[::]:0",
        _ => "0.0.0.0:0",
    };
    let socket = UdpSocket::bind(bind_addr).ok()?;
    socket.connect((host, port)).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

#[cfg(unix)]
fn bind_udp_reuse(port: u16) -> Result<UdpSocket> {
    use nix::libc;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error()).context("create LAN discovery UDP socket");
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let raw = owned.as_raw_fd();

    unsafe {
        let flags = libc::fcntl(raw, libc::F_GETFD);
        if flags >= 0 {
            let _ = libc::fcntl(raw, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
        let one: libc::c_int = 1;
        let _ = libc::setsockopt(
            raw,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&raw const one).cast(),
            std::mem::size_of_val(&one) as libc::socklen_t,
        );
        #[cfg(any(
            target_os = "macos",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "linux"
        ))]
        {
            let _ = libc::setsockopt(
                raw,
                libc::SOL_SOCKET,
                libc::SO_REUSEPORT,
                (&raw const one).cast(),
                std::mem::size_of_val(&one) as libc::socklen_t,
            );
        }

        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_port = port.to_be();
        addr.sin_addr = libc::in_addr { s_addr: 0 };
        #[cfg(any(
            target_os = "macos",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd"
        ))]
        {
            addr.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
        }
        let rc = libc::bind(
            raw,
            (&raw const addr).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        );
        if rc != 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("bind LAN discovery UDP socket on 0.0.0.0:{port}"));
        }
    }

    Ok(UdpSocket::from(owned))
}

#[cfg(not(unix))]
fn bind_udp_reuse(port: u16) -> Result<UdpSocket> {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))
        .with_context(|| format!("bind LAN discovery UDP socket on 0.0.0.0:{port}"))
}

/// Worker-side LAN UDP responder listening for `LanProbe` datagrams on `0.0.0.0:<port>`
/// (with IPv4 multicast + broadcast support) and replying directly with fresh `LanBeacon` JSON.
pub struct LanResponder {
    port: u16,
    beacon: Arc<Mutex<LanBeacon>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl LanResponder {
    pub fn start(port: u16, beacon: LanBeacon) -> Result<Self> {
        Self::start_shared(port, Arc::new(Mutex::new(beacon)))
    }

    pub fn start_shared(port: u16, beacon: Arc<Mutex<LanBeacon>>) -> Result<Self> {
        let socket = bind_udp_reuse(port)?;
        let actual_port = socket.local_addr()?.port();
        let _ = socket.set_broadcast(true);
        let _ = socket.join_multicast_v4(&Ipv4Addr::from(LAN_MULTICAST_V4), &Ipv4Addr::UNSPECIFIED);
        let _ = socket.set_multicast_loop_v4(true);
        let _ = socket.set_multicast_ttl_v4(1);
        socket
            .set_read_timeout(Some(RESPONDER_POLL_TIMEOUT))
            .context("configure LAN responder read timeout")?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let beacon_bg = Arc::clone(&beacon);

        let worker = thread::spawn(move || {
            let multicast_dest = SocketAddr::from((Ipv4Addr::from(LAN_MULTICAST_V4), actual_port));
            let broadcast_dest = SocketAddr::from((Ipv4Addr::BROADCAST, actual_port));
            let mut buf = [0u8; 8192];
            let mut last_unsolicited = Instant::now();

            while !stop_bg.load(Ordering::SeqCst) {
                match socket.recv_from(&mut buf) {
                    Ok((n, src)) => {
                        if let Ok(probe) = serde_json::from_slice::<LanProbe>(&buf[..n])
                            && probe.version == LAN_PROTOCOL_VERSION
                        {
                            let mut snapshot =
                                beacon_bg.lock().expect("LAN beacon lock").clone();
                            snapshot.timestamp_ms = now_ms();
                            if let Ok(payload) = serde_json::to_vec(&snapshot) {
                                let _ = socket.send_to(&payload, src);
                            }
                        }
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::WouldBlock
                                | io::ErrorKind::TimedOut
                                | io::ErrorKind::Interrupted
                                | io::ErrorKind::ConnectionReset
                        ) => {}
                    Err(_) => {
                        if stop_bg.load(Ordering::SeqCst) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(50));
                    }
                }

                if last_unsolicited.elapsed() >= UNSOLICITED_BEACON_INTERVAL {
                    let mut snapshot = beacon_bg.lock().expect("LAN beacon lock").clone();
                    snapshot.timestamp_ms = now_ms();
                    if let Ok(payload) = serde_json::to_vec(&snapshot) {
                        let _ = socket.send_to(&payload, multicast_dest);
                        let _ = socket.send_to(&payload, broadcast_dest);
                    }
                    last_unsolicited = Instant::now();
                }
            }
        });

        Ok(Self {
            port: actual_port,
            beacon,
            stop,
            worker: Some(worker),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn update_beacon(&self, beacon: LanBeacon) {
        if let Ok(mut guard) = self.beacon.lock() {
            *guard = beacon;
        }
    }

    pub fn update_beacon_with(&self, f: impl FnOnce(&mut LanBeacon)) {
        if let Ok(mut guard) = self.beacon.lock() {
            f(&mut guard);
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for LanResponder {
    fn drop(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Hub-side active LAN UDP scanner: probes multicast, broadcast, and loopback (preferring
/// non-loopback IPs on duplicate `device_id`), returning deterministically sorted peers.
pub fn scan_lan_peers(
    hub_name: Option<&str>,
    hub_pin: Option<&str>,
    timeout: Duration,
    discovery_port: u16,
) -> Result<Vec<DiscoveredLanPeer>> {
    ensure!(discovery_port != 0, "LAN discovery port must be nonzero");
    let effective_timeout = if timeout.is_zero() {
        Duration::from_secs(2)
    } else {
        timeout
    };

    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .context("bind ephemeral UDP socket for LAN scan")?;
    let _ = socket.set_broadcast(true);
    let _ = socket.set_multicast_loop_v4(true);
    let _ = socket.set_multicast_ttl_v4(1);

    let probe = LanProbe {
        version: LAN_PROTOCOL_VERSION.to_owned(),
        probe_id: random_hex(8)?,
        hub_name: hub_name.map(str::to_owned),
        hub_pin: hub_pin.map(str::to_owned),
    };
    let probe_bytes = serde_json::to_vec(&probe)?;

    let targets = [
        SocketAddr::from((Ipv4Addr::from(LAN_MULTICAST_V4), discovery_port)),
        SocketAddr::from((Ipv4Addr::BROADCAST, discovery_port)),
        SocketAddr::from((Ipv4Addr::LOCALHOST, discovery_port)),
    ];

    let send_probes = |sock: &UdpSocket| {
        for dest in targets {
            let _ = sock.send_to(&probe_bytes, dest);
        }
    };

    let started = Instant::now();
    let deadline = started + effective_timeout;
    send_probes(&socket);
    let mut resent = false;

    let mut peers: HashMap<String, (DiscoveredLanPeer, i64)> = HashMap::new();
    let mut buf = [0u8; 8192];

    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if remaining.is_zero() {
            break;
        }
        if !resent && started.elapsed() >= SCAN_REPROBE_DELAY {
            send_probes(&socket);
            resent = true;
        }

        let step = remaining.min(Duration::from_millis(100));
        let _ = socket.set_read_timeout(Some(step));

        match socket.recv_from(&mut buf) {
            Ok((n, src)) => {
                if let Ok(beacon) = serde_json::from_slice::<LanBeacon>(&buf[..n])
                    && beacon.version == LAN_PROTOCOL_VERSION
                    && !beacon.device_id.trim().is_empty()
                    && (beacon.offer_port != 0 || beacon.already_paired)
                {
                    let peer = DiscoveredLanPeer {
                        device_id: beacon.device_id.clone(),
                        name: beacon.name,
                        os: beacon.os,
                        arch: beacon.arch,
                        ip: src.ip().to_string(),
                        offer_port: beacon.offer_port,
                        tools: beacon.tools,
                        labels: beacon.labels,
                        max_concurrency: beacon.max_concurrency,
                        already_paired: beacon.already_paired,
                        paired_this_hub: hub_pin.is_some()
                            && beacon.paired_hub_pin.as_deref() == hub_pin,
                        nonce: beacon.nonce,
                    };
                    let new_is_loopback = src.ip().is_loopback();
                    match peers.get(&peer.device_id) {
                        None => {
                            peers.insert(peer.device_id.clone(), (peer, beacon.timestamp_ms));
                        }
                        Some((existing, existing_ts)) => {
                            let existing_is_loopback = existing
                                .ip
                                .parse::<IpAddr>()
                                .is_ok_and(|ip| ip.is_loopback());
                            let prefer_new = (existing_is_loopback && !new_is_loopback)
                                || (existing_is_loopback == new_is_loopback
                                    && beacon.timestamp_ms >= *existing_ts);
                            if prefer_new {
                                peers.insert(peer.device_id.clone(), (peer, beacon.timestamp_ms));
                            }
                        }
                    }
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionReset
                ) => {}
            Err(_) => {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    let mut result: Vec<DiscoveredLanPeer> = peers.into_values().map(|(p, _)| p).collect();
    result.sort_by(|a, b| {
        a.already_paired
            .cmp(&b.already_paired)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.ip.cmp(&b.ip))
            .then_with(|| a.device_id.cmp(&b.device_id))
    });
    Ok(result)
}

fn read_bounded_line(reader: &mut BufReader<TcpStream>, max_bytes: usize) -> Result<Option<String>> {
    let mut raw = Vec::new();
    let n = reader
        .take((max_bytes + 1) as u64)
        .read_until(b'\n', &mut raw)?;
    if n == 0 {
        return Ok(None);
    }
    ensure!(
        raw.len() <= max_bytes,
        "offer protocol frame exceeded maximum of {max_bytes} bytes"
    );
    while matches!(raw.last(), Some(b'\n' | b'\r')) {
        raw.pop();
    }
    let line = String::from_utf8(raw).context("offer protocol line is not valid UTF-8")?;
    Ok(Some(line))
}

fn write_json_line(stream: &mut TcpStream, value: &Value) -> Result<()> {
    let mut payload = serde_json::to_vec(value)?;
    payload.push(b'\n');
    stream.write_all(&payload)?;
    stream.flush()?;
    Ok(())
}

/// Callback type for handling incoming LAN pairing offers on `OfferListener`.
pub type LanOfferHandler = Arc<dyn Fn(LanOffer) -> Result<LanOfferReply> + Send + Sync>;
/// Callback type for handling incoming Direct Assist offers on `OfferListener`.
pub type DirectAssistHandler =
    Arc<dyn Fn(SignedAssistOffer) -> Result<AssistOfferReply> + Send + Sync>;

/// Worker-side line-oriented JSON TCP listener for `hello`, `lan_offer`, and `direct_assist_offer`.
pub struct OfferListener {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    in_flight: Arc<AtomicUsize>,
    worker: Option<thread::JoinHandle<()>>,
}

struct InFlightGuard(Arc<AtomicUsize>);
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl OfferListener {
    pub fn start(
        bind: SocketAddr,
        beacon: Arc<Mutex<LanBeacon>>,
        on_lan_offer: LanOfferHandler,
        on_direct_assist: DirectAssistHandler,
    ) -> Result<Self> {
        let listener = TcpListener::bind(bind)
            .with_context(|| format!("bind Worker offer listener on {bind}"))?;
        listener
            .set_nonblocking(true)
            .context("configure nonblocking Worker offer listener")?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let in_flight = Arc::new(AtomicUsize::new(0));

        let stop_bg = Arc::clone(&stop);
        let in_flight_bg = Arc::clone(&in_flight);
        let worker = thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if stop_bg.load(Ordering::SeqCst) {
                            break;
                        }
                        if in_flight_bg.load(Ordering::SeqCst) >= MAX_CONCURRENT_OFFER_CONNS {
                            drop(stream);
                            continue;
                        }
                        let _ = stream.set_nonblocking(false);
                        in_flight_bg.fetch_add(1, Ordering::SeqCst);
                        let guard_counter = Arc::clone(&in_flight_bg);
                        let beacon_ref = Arc::clone(&beacon);
                        let lan_cb = Arc::clone(&on_lan_offer);
                        let direct_cb = Arc::clone(&on_direct_assist);
                        thread::spawn(move || {
                            let _guard = InFlightGuard(guard_counter);
                            let _ =
                                handle_offer_connection(stream, beacon_ref, lan_cb, direct_cb);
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
            addr,
            stop,
            in_flight,
            worker: Some(worker),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for OfferListener {
    fn drop(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        // Allow any in-flight offer reply write to flush before process exit.
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.in_flight.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn handle_offer_connection(
    stream: TcpStream,
    beacon: Arc<Mutex<LanBeacon>>,
    on_lan_offer: LanOfferHandler,
    on_direct_assist: DirectAssistHandler,
) -> Result<()> {
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(OFFER_SERVER_READ_TIMEOUT))?;
    stream.set_write_timeout(Some(OFFER_SERVER_WRITE_TIMEOUT))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    loop {
        let line = match read_bounded_line(&mut reader, MAX_OFFER_LINE_BYTES) {
            Ok(Some(line)) => line,
            Ok(None) => return Ok(()),
            Err(err) => {
                let _ = write_json_line(&mut writer, &json!({ "ok": false, "error": err.to_string() }));
                return Err(err);
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => {
                write_json_line(
                    &mut writer,
                    &json!({ "ok": false, "error": "invalid JSON offer request" }),
                )?;
                return Ok(());
            }
        };

        match req["op"].as_str() {
            Some("hello") => {
                let mut snapshot = beacon.lock().expect("LAN beacon lock").clone();
                snapshot.timestamp_ms = now_ms();
                write_json_line(&mut writer, &json!({ "ok": true, "beacon": snapshot }))?;
            }
            Some("lan_offer") => {
                let offer: LanOffer = match serde_json::from_value(req["offer"].clone()) {
                    Ok(o) => o,
                    Err(_) => {
                        write_json_line(
                            &mut writer,
                            &json!({ "ok": false, "error": "invalid lan_offer payload" }),
                        )?;
                        return Ok(());
                    }
                };
                let reply = match on_lan_offer(offer) {
                    Ok(reply) => reply,
                    Err(err) => LanOfferReply {
                        accepted: false,
                        node_id: None,
                        name: None,
                        reason: Some(err.to_string()),
                    },
                };
                write_json_line(&mut writer, &json!({ "ok": true, "reply": reply }))?;
                return Ok(());
            }
            Some("direct_assist_offer") => {
                let signed: SignedAssistOffer =
                    match serde_json::from_value(req["signed_offer"].clone()) {
                        Ok(o) => o,
                        Err(_) => {
                            write_json_line(
                                &mut writer,
                                &json!({ "ok": false, "error": "invalid direct_assist_offer payload" }),
                            )?;
                            return Ok(());
                        }
                    };
                let reply = match on_direct_assist(signed) {
                    Ok(reply) => reply,
                    Err(err) => AssistOfferReply {
                        accepted: false,
                        node_id: None,
                        name: None,
                        reason: Some(err.to_string()),
                    },
                };
                write_json_line(&mut writer, &json!({ "ok": true, "reply": reply }))?;
                return Ok(());
            }
            _ => {
                write_json_line(
                    &mut writer,
                    &json!({ "ok": false, "error": "unknown offer op" }),
                )?;
                return Ok(());
            }
        }
    }
}

fn connect_offer_tcp(addr: &str, read_timeout: Duration) -> Result<TcpStream> {
    let addrs: Vec<SocketAddr> = addr
        .to_socket_addrs()
        .with_context(|| format!("resolve Worker offer address {addr}"))?
        .collect();
    ensure!(
        !addrs.is_empty(),
        "Worker offer address {addr} resolved to no sockets"
    );
    let mut last_err = None;
    for sock in addrs {
        match TcpStream::connect_timeout(&sock, OFFER_CONNECT_TIMEOUT) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                stream.set_read_timeout(Some(read_timeout))?;
                stream.set_write_timeout(Some(OFFER_CONNECT_TIMEOUT))?;
                return Ok(stream);
            }
            Err(err) => last_err = Some(err),
        }
    }
    Err(anyhow!(
        "cannot connect to Worker offer port at {addr}: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "no reachable address".into())
    ))
}

fn offer_rpc(addr: &str, req: &Value, read_timeout: Duration) -> Result<Value> {
    let mut stream = connect_offer_tcp(addr, read_timeout)?;
    write_json_line(&mut stream, req)?;
    let mut reader = BufReader::new(stream);
    let line = read_bounded_line(&mut reader, MAX_OFFER_LINE_BYTES)?
        .context("Worker closed offer connection before replying")?;
    let resp: Value = serde_json::from_str(&line).context("parse Worker offer reply")?;
    if !resp["ok"].as_bool().unwrap_or(false) {
        let err = resp["error"].as_str().unwrap_or("Worker rejected request");
        bail!("{err}");
    }
    Ok(resp)
}

/// Fetch a Worker's live `LanBeacon` (including fresh `nonce` and metadata) over TCP.
pub fn fetch_worker_beacon(addr: &str) -> Result<LanBeacon> {
    let resp = offer_rpc(addr, &json!({ "op": "hello" }), OFFER_HELLO_TIMEOUT)?;
    let beacon: LanBeacon =
        serde_json::from_value(resp["beacon"].clone()).context("parse Worker LanBeacon")?;
    ensure!(
        beacon.version == LAN_PROTOCOL_VERSION,
        "unsupported Worker LAN protocol version: {}",
        beacon.version
    );
    Ok(beacon)
}

/// Send a `LanOffer` to a Worker's offer TCP port and await its `LanOfferReply`.
pub fn send_lan_offer(addr: &str, offer: &LanOffer) -> Result<LanOfferReply> {
    let resp = offer_rpc(
        addr,
        &json!({ "op": "lan_offer", "offer": offer }),
        OFFER_LAN_REPLY_TIMEOUT,
    )?;
    serde_json::from_value(resp["reply"].clone()).context("parse Worker LanOfferReply")
}

/// Send a `SignedAssistOffer` directly to a Worker's offer TCP port (Direct Assist Code mode).
pub fn send_direct_assist_offer(
    addr: &str,
    signed: &SignedAssistOffer,
) -> Result<AssistOfferReply> {
    let resp = offer_rpc(
        addr,
        &json!({ "op": "direct_assist_offer", "signed_offer": signed }),
        OFFER_DIRECT_ASSIST_TIMEOUT,
    )?;
    serde_json::from_value(resp["reply"].clone()).context("parse Worker AssistOfferReply")
}

#[cfg(test)]
mod tests {
    use super::*;
    use qiao_protocol::discovery::{
        ASSIST_PROTOCOL_VERSION, AssistOffer, WorkerArch, WorkerOs, compute_sas_code,
        sign_assist_offer, verify_assist_offer,
    };

    fn sample_beacon(device_id: &str, name: &str, offer_port: u16, paired_pin: Option<&str>) -> LanBeacon {
        LanBeacon {
            version: LAN_PROTOCOL_VERSION.into(),
            device_id: device_id.into(),
            name: name.into(),
            os: WorkerOs::Linux,
            arch: WorkerArch::X86_64,
            tools: vec!["codex".into()],
            labels: vec!["gpu=cuda".into()],
            max_concurrency: 2,
            offer_port,
            nonce: "nonce-abcdef0123456789".into(),
            already_paired: paired_pin.is_some(),
            paired_hub_pin: paired_pin.map(str::to_owned),
            timestamp_ms: now_ms(),
        }
    }

    #[test]
    fn detect_lan_ip_for_loopback_returns_loopback() {
        assert_eq!(detect_lan_ip_for("127.0.0.1").as_deref(), Some("127.0.0.1"));
        assert_eq!(
            detect_lan_ip_for("127.0.0.1:7443").as_deref(),
            Some("127.0.0.1")
        );
    }

    #[test]
    fn lan_responder_and_scan_discover_dedup_and_sort_peers() -> Result<()> {
        let pin = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let r1 = LanResponder::start(0, sample_beacon("dev-a", "BetaBox", 55001, None))?;
        let port = r1.port();
        // Second responder on the same port verifies SO_REUSEADDR/SO_REUSEPORT on Unix.
        #[cfg(unix)]
        let _r2 = LanResponder::start(port, sample_beacon("dev-b", "AlphaBox", 55002, Some(pin)))?;

        let peers = scan_lan_peers(
            Some("Test Hub"),
            Some(pin),
            Duration::from_millis(600),
            port,
        )?;
        assert!(
            peers.iter().any(|p| p.device_id == "dev-a" && !p.already_paired && !p.paired_this_hub),
            "expected dev-a in {peers:?}"
        );
        #[cfg(unix)]
        {
            assert_eq!(peers.len(), 2, "expected 2 deduplicated peers, got {peers:?}");
            // Unpaired peers sort before already_paired peers.
            assert_eq!(peers[0].device_id, "dev-a");
            assert_eq!(peers[1].device_id, "dev-b");
            assert!(peers[1].already_paired);
            assert!(peers[1].paired_this_hub);
        }
        drop(r1);
        Ok(())
    }

    #[test]
    fn offer_listener_handles_hello_lan_offer_and_direct_assist() -> Result<()> {
        let beacon = Arc::new(Mutex::new(sample_beacon("dev-offer", "OfferWin", 0, None)));
        let passcode = "K7M4P9".to_owned();
        let expected_nonce = beacon.lock().unwrap().nonce.clone();

        let nonce_for_lan = expected_nonce.clone();
        let pass_for_direct = passcode.clone();
        let listener = OfferListener::start(
            "127.0.0.1:0".parse()?,
            Arc::clone(&beacon),
            Arc::new(move |offer| {
                let sas = compute_sas_code(&offer.hub_pin, &nonce_for_lan, &offer.enroll_token);
                ensure!(offer.sas_code == sas, "SAS mismatch");
                Ok(LanOfferReply {
                    accepted: true,
                    node_id: Some("node-lan-1".into()),
                    name: Some("OfferWin".into()),
                    reason: None,
                })
            }),
            Arc::new(move |signed| {
                ensure!(
                    verify_assist_offer(&pass_for_direct, &signed)?,
                    "invalid HMAC proof"
                );
                Ok(AssistOfferReply {
                    accepted: true,
                    node_id: Some("node-direct-1".into()),
                    name: Some("OfferWin".into()),
                    reason: None,
                })
            }),
        )?;
        let addr = listener.addr().to_string();
        beacon.lock().unwrap().offer_port = listener.port();

        let fetched = fetch_worker_beacon(&addr)?;
        assert_eq!(fetched.device_id, "dev-offer");
        assert_eq!(fetched.nonce, expected_nonce);
        assert_eq!(fetched.offer_port, listener.port());

        let pin = format!("sha256:{}", "a".repeat(64));
        let token = format!("qenroll_{}", "b".repeat(64));
        let sas = compute_sas_code(&pin, &fetched.nonce, &token);
        let lan_reply = send_lan_offer(
            &addr,
            &LanOffer {
                version: LAN_PROTOCOL_VERSION.into(),
                hub_name: "Studio".into(),
                hub_addr: "127.0.0.1:7443".into(),
                hub_pin: pin.clone(),
                next_pin: None,
                local_key: None,
                next_local_key: None,
                enroll_token: token.clone(),
                sas_code: sas.clone(),
                expires_at_ms: now_ms() + 60_000,
            },
        )?;
        assert!(lan_reply.accepted);
        assert_eq!(lan_reply.node_id.as_deref(), Some("node-lan-1"));

        // Mismatched SAS returns accepted: false cleanly.
        let bad_sas_reply = send_lan_offer(
            &addr,
            &LanOffer {
                version: LAN_PROTOCOL_VERSION.into(),
                hub_name: "Studio".into(),
                hub_addr: "127.0.0.1:7443".into(),
                hub_pin: pin.clone(),
                next_pin: None,
                local_key: None,
                next_local_key: None,
                enroll_token: token.clone(),
                sas_code: "000 000".into(),
                expires_at_ms: now_ms() + 60_000,
            },
        )?;
        assert!(!bad_sas_reply.accepted);

        // Direct Assist Offer verifies HMAC proof.
        let offer = AssistOffer {
            version: ASSIST_PROTOCOL_VERSION.into(),
            hub_id: "hub-1".into(),
            hub_name: "Studio".into(),
            hub_pin: pin,
            next_pin: None,
            local_key: None,
            next_local_key: None,
            enroll_token: token,
            relay_addr: None,
            tunnel_token: None,
            direct_addrs: vec!["127.0.0.1:7443".into()],
            sas_code: sas,
            expires_at_ms: now_ms() + 60_000,
        };
        let signed = sign_assist_offer(&passcode, &offer)?;
        let direct_reply = send_direct_assist_offer(&addr, &signed)?;
        assert!(direct_reply.accepted);
        assert_eq!(direct_reply.node_id.as_deref(), Some("node-direct-1"));

        // Tampered offer must be rejected.
        let mut tampered = signed;
        tampered.offer.hub_pin = format!("sha256:{}", "f".repeat(64));
        let tampered_reply = send_direct_assist_offer(&addr, &tampered)?;
        assert!(!tampered_reply.accepted);

        drop(listener);
        Ok(())
    }
}

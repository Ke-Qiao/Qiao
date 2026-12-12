//! Private state files, pairing URI grammar and the pinned worker transport.
pub(crate) mod http;
#[cfg(unix)]
pub(crate) mod tls;
#[cfg(windows)]
pub(crate) mod windows_private;
use anyhow::{Context, Result, bail, ensure};
use qiao_protocol::{
    crypto::{constant_time_eq, hex_encode, hmac_sha256, random_hex, sha256_hex},
    hub::{hex_of_len, valid_job_id, valid_pin},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    env,
    io::{Read, Write},
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn state_dir(dir: Option<&Path>, role: &str) -> Result<PathBuf> {
    if let Some(path) = dir {
        return Ok(path.to_owned());
    }
    if role == "Hub"
        && let Some(override_dir) = env::var_os("QIAO_HUB_STATE_DIR").filter(|s| !s.is_empty())
    {
        return Ok(PathBuf::from(override_dir));
    }
    let root = if cfg!(windows) {
        PathBuf::from(env::var_os("LOCALAPPDATA").context("LOCALAPPDATA unavailable")?).join("Qiao")
    } else if cfg!(target_os = "macos") {
        PathBuf::from(env::var_os("HOME").context("HOME unavailable")?)
            .join("Library/Application Support/Qiao")
    } else {
        env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")))
            .context("state home unavailable")?
            .join("qiao")
    };
    Ok(root.join(role))
}

pub fn private_directory(dir: &Path) -> Result<()> {
    qiao_sys::fs_private::create_private_dir_all(dir)?;
    #[cfg(windows)]
    windows_private::directory(dir)?;
    Ok(())
}

pub fn read_json<T: DeserializeOwned>(file: &Path) -> Result<T> {
    Ok(serde_json::from_slice(
        &qiao_sys::fs_private::read_regular_bounded(file, 128 * 1024)
            .with_context(|| format!("read {}", file.display()))?,
    )?)
}

pub fn save_json(file: &Path, data: &impl Serialize, replace: bool) -> Result<()> {
    let dir = file.parent().context("missing state directory")?;
    private_directory(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // A generic read/write data handle need not grant WRITE_DAC.
        let acl_handle = std::fs::OpenOptions::new()
            .access_mode(0x0006_0000)
            .open(tmp.path())?;
        windows_private::secret(&acl_handle)?;
    }
    serde_json::to_writer(tmp.as_file_mut(), data)?;
    tmp.as_file().sync_all()?;
    if replace {
        tmp.persist(file)?;
    } else {
        tmp.persist_noclobber(file)?;
    }
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

pub fn address(host: &str, port: u16) -> Result<String> {
    ensure!(
        port != 0 && !host.is_empty(),
        "expected host and nonzero port"
    );
    let host = match host.parse::<IpAddr>() {
        Ok(IpAddr::V6(ip)) => format!("[{ip}]"),
        Ok(ip) => ip.to_string(),
        Err(_) => {
            ensure!(
                host.len() <= 253
                    && host.split('.').all(|part| !part.is_empty()
                        && part.len() <= 63
                        && !part.starts_with('-')
                        && !part.ends_with('-')
                        && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')),
                "invalid Hub host"
            );
            host.to_owned()
        }
    };
    Ok(format!("{host}:{port}"))
}

fn validate_addr(addr: &str) -> Result<()> {
    let (host, port) = addr.rsplit_once(':').context("missing port")?;
    let host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    ensure!(
        address(host, port.parse()?)? == addr,
        "invalid pairing address"
    );
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Endpoint {
    pub addr: String,
    pub pins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_local_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<qiao_protocol::discovery::RelayEndpointConfig>,
}

impl Endpoint {
    pub fn validate(&self) -> Result<()> {
        if self.addr.is_empty() {
            ensure!(self.relay.is_some(), "missing Hub address");
        } else {
            validate_addr(&self.addr)?;
        }
        ensure!(
            (1..=2).contains(&self.pins.len()) && self.pins.iter().all(|p| valid_pin(p)),
            "invalid SPKI pin"
        );
        ensure!(
            self.next_local_key
                .as_ref()
                .is_none_or(|k| self.local_key.is_some()
                    && self.pins.len() == 2
                    && hex_of_len(k, 64)),
            "invalid staged loopback proof key"
        );
        if let Some(key) = &self.local_key {
            ensure!(
                hex_of_len(key, 64)
                    && self
                        .addr
                        .parse::<SocketAddr>()
                        .is_ok_and(|s| s.ip().is_loopback()),
                "HMAC fallback requires a literal loopback address"
            );
        }
        if let Some(relay) = &self.relay {
            ensure!(
                !relay.relay_addr.trim().is_empty(),
                "relay_addr must not be empty"
            );
            validate_addr(&relay.relay_addr).context("invalid relay address")?;
            ensure!(
                !relay.hub_id.trim().is_empty(),
                "relay hub_id must not be empty"
            );
            ensure!(
                !relay.tunnel_token.trim().is_empty(),
                "relay tunnel_token must not be empty"
            );
        }
        Ok(())
    }
}

pub fn parse_uri(uri: &str) -> Result<(Endpoint, String)> {
    let mut fields = std::collections::BTreeMap::new();
    ensure!(uri.len() <= 1024, "pairing URI too long");
    for field in uri
        .strip_prefix("qiao-pair://v1?")
        .context("invalid pairing URI version")?
        .split('&')
    {
        let (k, v) = field.split_once('=').context("invalid pairing URI field")?;
        ensure!(
            matches!(
                k,
                "addr" | "pin" | "next_pin" | "token" | "local_key" | "next_local_key"
            ) && fields.insert(k, v).is_none(),
            "unexpected or duplicate pairing field"
        );
    }
    let mut pins = vec![fields.remove("pin").context("missing SPKI pin")?.to_owned()];
    if let Some(pin) = fields.remove("next_pin") {
        pins.push(pin.into());
    }
    let endpoint = Endpoint {
        addr: fields.remove("addr").context("missing Hub address")?.into(),
        pins,
        local_key: fields.remove("local_key").map(str::to_owned),
        next_local_key: fields.remove("next_local_key").map(str::to_owned),
        relay: None,
    };
    endpoint.validate()?;
    let token = fields.remove("token").context("missing enrollment token")?;
    ensure!(
        token
            .strip_prefix("qenroll_")
            .is_some_and(|h| hex_of_len(h, 64)),
        "invalid enrollment token"
    );
    Ok((endpoint, token.to_owned()))
}

pub fn local_key(seed: &str, credential_id: &str) -> String {
    hex_encode(&hmac_sha256(
        seed.as_bytes(),
        format!("qiao loopback credential v1 {credential_id}").as_bytes(),
    ))
}

/// Include the connection's actual endpoints in the loopback proof. A forwarding listener
/// uses a different TCP connection and cannot relay a challenge to the genuine Hub.
pub trait LocalChannel: Read + Write {
    fn loopback_binding(&self, server: bool) -> Result<String>;
}

impl LocalChannel for TcpStream {
    fn loopback_binding(&self, server: bool) -> Result<String> {
        let local = self.local_addr()?;
        let peer = self.peer_addr()?;
        ensure!(
            local.ip().is_loopback() && peer.ip().is_loopback(),
            "HMAC control stream must stay on loopback"
        );
        Ok(if server {
            format!("{peer} {local}")
        } else {
            format!("{local} {peer}")
        })
    }
}

#[cfg(unix)]
impl LocalChannel for std::os::unix::net::UnixStream {
    fn loopback_binding(&self, _: bool) -> Result<String> {
        ensure!(
            self.local_addr()?.is_unnamed() && self.peer_addr()?.is_unnamed(),
            "expected a connected socket pair"
        );
        Ok("anonymous socket pair".into())
    }
}

fn proof(key: &str, pin: &str, nonce: &str, binding: &str) -> String {
    hex_encode(&hmac_sha256(
        key.as_bytes(),
        format!("qiao loopback server v1 {nonce} {pin} {binding}").as_bytes(),
    ))
}

#[cfg(unix)]
pub fn prove_server(stream: &mut impl LocalChannel, seed: &str, pin: &str) -> Result<()> {
    let binding = stream.loopback_binding(true)?;
    let mut frame = [0u8; 128];
    stream.read_exact(&mut frame)?;
    let (id, nonce) = frame.split_at(64);
    let (id, nonce) = (std::str::from_utf8(id)?, std::str::from_utf8(nonce)?);
    ensure!(
        hex_of_len(id, 64) && hex_of_len(nonce, 64),
        "invalid local challenge"
    );
    stream.write_all(proof(&local_key(seed, id), pin, nonce, &binding).as_bytes())?;
    stream.flush()?;
    Ok(())
}

fn verify_local(
    stream: &mut impl LocalChannel,
    endpoint: &Endpoint,
    key: &str,
    credential: &str,
) -> Result<()> {
    let binding = stream.loopback_binding(false)?;
    let nonce = random_hex(32)?;
    write!(stream, "{}{nonce}", sha256_hex(credential.as_bytes()))?;
    stream.flush()?;
    let mut response = [0u8; 64];
    stream.read_exact(&mut response)?;
    ensure!(
        endpoint
            .pins
            .iter()
            .zip(std::iter::once(key).chain(endpoint.next_local_key.as_deref()))
            .any(|(pin, key)| constant_time_eq(
                &response,
                proof(key, pin, &nonce, &binding).as_bytes()
            )),
        "Hub loopback identity pin mismatch"
    );
    Ok(())
}

pub fn connect(addr: &str) -> Result<TcpStream> {
    connect_with_timeout(addr, Duration::from_secs(8))
}

pub fn connect_with_timeout(addr: &str, timeout: Duration) -> Result<TcpStream> {
    for socket in addr.to_socket_addrs()? {
        if let Ok(s) = TcpStream::connect_timeout(&socket, timeout) {
            s.set_read_timeout(Some(timeout))?;
            s.set_write_timeout(Some(timeout))?;
            return Ok(s);
        }
    }
    bail!("cannot connect to Hub at {addr}")
}

#[cfg(unix)]
pub fn exchange_on<S: LocalChannel + std::os::fd::AsRawFd>(
    mut stream: S,
    ep: &Endpoint,
    path: &str,
    token: &str,
    data: &Value,
) -> Result<Value> {
    ep.validate()?;
    validate_request(path, token)?;
    let bearer = (path != "/v1/pair").then_some(token);
    if let Some(key) = &ep.local_key {
        verify_local(&mut stream, ep, key, token)?;
        http::request(stream, &ep.addr, path, bearer, data)
    } else {
        http::request(
            tls::Stream::connect(stream, &ep.pins)?,
            &ep.addr,
            path,
            bearer,
            data,
        )
    }
}

#[cfg(unix)]
pub fn exchange_bytes_download_on<S: LocalChannel + std::os::fd::AsRawFd>(
    mut stream: S,
    ep: &Endpoint,
    path: &str,
    token: &str,
    claim_token: &str,
) -> Result<Vec<u8>> {
    ep.validate()?;
    validate_request(path, token)?;
    validate_claim_token(claim_token)?;
    let extra = [("X-Qiao-Claim-Token", claim_token)];
    if let Some(key) = &ep.local_key {
        verify_local(&mut stream, ep, key, token)?;
        http::get_bytes(stream, &ep.addr, path, token, &extra, http::BUNDLE_LIMIT)
    } else {
        http::get_bytes(
            tls::Stream::connect(stream, &ep.pins)?,
            &ep.addr,
            path,
            token,
            &extra,
            http::BUNDLE_LIMIT,
        )
    }
}

#[cfg(unix)]
pub fn exchange_bytes_upload_on<S: LocalChannel + std::os::fd::AsRawFd>(
    mut stream: S,
    ep: &Endpoint,
    path: &str,
    token: &str,
    claim_token: &str,
    bytes: &[u8],
) -> Result<Value> {
    ep.validate()?;
    validate_request(path, token)?;
    validate_claim_token(claim_token)?;
    let extra = [("X-Qiao-Claim-Token", claim_token)];
    if let Some(key) = &ep.local_key {
        verify_local(&mut stream, ep, key, token)?;
        http::post_bytes(stream, &ep.addr, path, token, &extra, bytes)
    } else {
        http::post_bytes(
            tls::Stream::connect(stream, &ep.pins)?,
            &ep.addr,
            path,
            token,
            &extra,
            bytes,
        )
    }
}

fn validate_claim_token(claim_token: &str) -> Result<()> {
    ensure!(
        claim_token
            .strip_prefix("qclaim_")
            .is_some_and(|h| hex_of_len(h, 64)),
        "invalid job claim token"
    );
    Ok(())
}

fn is_valid_job_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/v1/jobs/") else {
        return false;
    };
    if rest == "poll" {
        return true;
    }
    let Some((job_id, action)) = rest.split_once('/') else {
        return false;
    };
    valid_job_id(job_id)
        && matches!(
            action,
            "snapshot" | "heartbeat" | "activity" | "bundle" | "complete" | "stopped"
        )
}

fn validate_request(path: &str, token: &str) -> Result<()> {
    ensure!(
        matches!(
            path,
            "/v1/pair"
                | "/v1/nodes"
                | "/v1/nodes/heartbeat"
                | "/v1/slots/reserve"
                | "/v1/slots/release"
                | "/v1/receipts"
                | "/v1/coord/scopes"
                | "/v1/coord/leases/acquire"
                | "/v1/coord/leases/renew"
                | "/v1/coord/leases/release"
        ) || is_valid_job_path(path),
        "invalid Hub path"
    );
    let prefix = if path == "/v1/pair" {
        "qenroll_"
    } else {
        "qnode_"
    };
    ensure!(
        token
            .strip_prefix(prefix)
            .is_some_and(|h| hex_of_len(h, 64)),
        "invalid Hub credential format"
    );
    Ok(())
}

pub fn exchange(ep: &Endpoint, path: &str, token: &str, data: &Value) -> Result<Value> {
    ep.validate()?;
    ensure!(!ep.addr.is_empty(), "missing Hub address for transport exchange");
    validate_request(path, token)?;
    #[cfg(unix)]
    {
        if ep.local_key.is_none() && !tls::available() {
            return pinned_curl_json(ep, path, token, data);
        }
        exchange_on(connect(&ep.addr)?, ep, path, token, data)
    }
    #[cfg(windows)]
    {
        if let Some(key) = &ep.local_key {
            let mut stream = connect(&ep.addr)?;
            verify_local(&mut stream, ep, key, token)?;
            return http::request(
                stream,
                &ep.addr,
                path,
                (path != "/v1/pair").then_some(token),
                data,
            );
        }
        pinned_curl_json(ep, path, token, data)
    }
}

pub fn exchange_bytes_download(
    ep: &Endpoint,
    path: &str,
    token: &str,
    claim_token: &str,
) -> Result<Vec<u8>> {
    ep.validate()?;
    ensure!(!ep.addr.is_empty(), "missing Hub address for transport exchange");
    validate_request(path, token)?;
    validate_claim_token(claim_token)?;
    #[cfg(unix)]
    {
        if ep.local_key.is_none() && !tls::available() {
            return pinned_curl_download(ep, path, token, claim_token);
        }
        exchange_bytes_download_on(
            connect_with_timeout(&ep.addr, Duration::from_secs(60))?,
            ep,
            path,
            token,
            claim_token,
        )
    }
    #[cfg(windows)]
    {
        if let Some(key) = &ep.local_key {
            let mut stream = connect_with_timeout(&ep.addr, Duration::from_secs(60))?;
            verify_local(&mut stream, ep, key, token)?;
            let extra = [("X-Qiao-Claim-Token", claim_token)];
            return http::get_bytes(stream, &ep.addr, path, token, &extra, http::BUNDLE_LIMIT);
        }
        pinned_curl_download(ep, path, token, claim_token)
    }
}

pub fn exchange_bytes_upload(
    ep: &Endpoint,
    path: &str,
    token: &str,
    claim_token: &str,
    bytes: &[u8],
) -> Result<Value> {
    ep.validate()?;
    ensure!(!ep.addr.is_empty(), "missing Hub address for transport exchange");
    validate_request(path, token)?;
    validate_claim_token(claim_token)?;
    ensure!(bytes.len() <= http::BUNDLE_LIMIT, "HTTP body too large");
    #[cfg(unix)]
    {
        if ep.local_key.is_none() && !tls::available() {
            return pinned_curl_upload(ep, path, token, claim_token, bytes);
        }
        exchange_bytes_upload_on(
            connect_with_timeout(&ep.addr, Duration::from_secs(60))?,
            ep,
            path,
            token,
            claim_token,
            bytes,
        )
    }
    #[cfg(windows)]
    {
        if let Some(key) = &ep.local_key {
            let mut stream = connect_with_timeout(&ep.addr, Duration::from_secs(60))?;
            verify_local(&mut stream, ep, key, token)?;
            let extra = [("X-Qiao-Claim-Token", claim_token)];
            return http::post_bytes(stream, &ep.addr, path, token, &extra, bytes);
        }
        pinned_curl_upload(ep, path, token, claim_token, bytes)
    }
}

fn encode_curl_pins(ep: &Endpoint) -> Result<String> {
    Ok(ep
        .pins
        .iter()
        .map(|pin| {
            let raw: Vec<u8> = (7..pin.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&pin[i..i + 2], 16))
                .collect::<std::result::Result<_, _>>()?;
            let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut base = String::from("sha256//");
            for chunk in raw.chunks(3) {
                let n = u32::from_be_bytes([
                    0,
                    chunk[0],
                    *chunk.get(1).unwrap_or(&0),
                    *chunk.get(2).unwrap_or(&0),
                ]);
                for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
                    base.push(if i <= chunk.len() {
                        alphabet[((n >> shift) & 63) as usize] as char
                    } else {
                        '='
                    });
                }
            }
            Ok(base)
        })
        .collect::<Result<Vec<_>>>()?
        .join(";"))
}

fn curl_binary() -> Result<PathBuf> {
    #[cfg(unix)]
    {
        Ok(PathBuf::from("curl"))
    }
    #[cfg(windows)]
    {
        Ok(
            PathBuf::from(env::var_os("SystemRoot").context("SystemRoot unavailable")?)
                .join("System32/curl.exe"),
        )
    }
}

fn create_private_temp_file() -> Result<tempfile::NamedTempFile> {
    let tmp = tempfile::NamedTempFile::new()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // A generic read/write data handle need not grant WRITE_DAC.
        let acl_handle = std::fs::OpenOptions::new()
            .access_mode(0x0006_0000)
            .open(tmp.path())?;
        windows_private::secret(&acl_handle)?;
    }
    Ok(tmp)
}

fn escape_curl_config_value(value: &str) -> Result<String> {
    ensure!(
        !value.contains(['\0', '\r', '\n']),
        "invalid control character in curl config value"
    );
    Ok(value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn escape_curl_config_path(path: &Path) -> Result<String> {
    let raw = path.to_str().context("non-UTF8 temp transfer path")?;
    escape_curl_config_value(raw)
}

fn summarize_curl_stderr(stderr: &[u8]) -> String {
    let raw = String::from_utf8_lossy(stderr);
    qiao_protocol::redaction::diagnostic_tail(&raw, 512)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" | ")
}

struct CurlRequest<'a> {
    action: &'static str,
    ep: &'a Endpoint,
    method: &'static str,
    path: &'a str,
    bearer: Option<&'a str>,
    claim_token: Option<&'a str>,
    content_type: Option<&'static str>,
    body: Option<&'a [u8]>,
    max_time_secs: u64,
    max_response_bytes: usize,
}

fn build_curl_args(req: &CurlRequest<'_>, pins: String) -> Vec<String> {
    let mut args = vec![
        "-q".to_owned(),
        "--silent".to_owned(),
        "--show-error".to_owned(),
        "--proto".to_owned(),
        "=https".to_owned(),
        "--tlsv1.2".to_owned(),
        "--noproxy".to_owned(),
        "*".to_owned(),
        "--max-time".to_owned(),
        req.max_time_secs.to_string(),
        "--max-filesize".to_owned(),
        req.max_response_bytes.to_string(),
        "--insecure".to_owned(),
        "--pinnedpubkey".to_owned(),
        pins,
        "--http1.1".to_owned(),
        "--request".to_owned(),
        req.method.to_owned(),
        "--write-out".to_owned(),
        "%{http_code}".to_owned(),
    ];
    if let Some(content_type) = req.content_type {
        args.push("--header".to_owned());
        args.push(format!("Content-Type: {content_type}"));
    }
    if req.body.is_some() {
        // Hub HTTP/1.1 does not emit 100 Continue; disable curl's 1s Expect stall.
        args.push("--header".to_owned());
        args.push("Expect:".to_owned());
    }
    args.push("--config".to_owned());
    args.push("-".to_owned());
    args.push("--url".to_owned());
    args.push(format!("https://{}{}", req.ep.addr, req.path));
    args
}

fn build_curl_config(
    bearer: Option<&str>,
    claim_token: Option<&str>,
    resp_path: &Path,
    req_path: Option<&Path>,
) -> Result<String> {
    let mut cfg = String::new();
    if let Some(token) = bearer {
        let escaped = escape_curl_config_value(token)?;
        cfg.push_str(&format!("header = \"Authorization: Bearer {escaped}\"\n"));
    }
    if let Some(claim) = claim_token {
        let escaped = escape_curl_config_value(claim)?;
        cfg.push_str(&format!("header = \"X-Qiao-Claim-Token: {escaped}\"\n"));
    }
    let escaped_resp = escape_curl_config_path(resp_path)?;
    cfg.push_str(&format!("output = \"{escaped_resp}\"\n"));
    if let Some(req) = req_path {
        let escaped_req = escape_curl_config_path(req)?;
        cfg.push_str(&format!("data-binary = \"@{escaped_req}\"\n"));
    }
    Ok(cfg)
}

fn interpret_curl_response(
    action: &str,
    success: bool,
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    resp_path: &Path,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    if !success {
        let detail = summarize_curl_stderr(stderr);
        match (exit_code, detail.is_empty()) {
            (Some(code), false) => bail!("{action} failed (curl exit {code}): {detail}"),
            (Some(code), true) => bail!("{action} failed (curl exit {code})"),
            (None, false) => bail!("{action} failed: {detail}"),
            (None, true) => bail!("{action} failed"),
        }
    }
    let status = std::str::from_utf8(stdout)
        .context("invalid curl HTTP status output")?
        .trim();
    ensure!(
        status.len() == 3 && status.bytes().all(|b| b.is_ascii_digit()) && status != "000",
        "{action} returned invalid HTTP status {status:?}"
    );
    let meta =
        std::fs::metadata(resp_path).with_context(|| format!("{action} missing response body"))?;
    ensure!(
        meta.is_file() && meta.len() <= max_bytes as u64,
        "{action} response exceeds limit"
    );
    let body = qiao_sys::fs_private::read_regular_bounded(resp_path, max_bytes)?;
    http::check_status_code(status, &body)?;
    Ok(body)
}

// Windows ships curl.exe with Schannel. The pinned key is checked on the very connection
// carrying the request. Keep authorization headers and request/response payloads off the
// process command line in owner-private temporary files.
fn run_pinned_curl(req: CurlRequest<'_>) -> Result<Vec<u8>> {
    use std::process::{Command, Stdio};
    let pins = encode_curl_pins(req.ep)?;
    // Close handles via into_temp_path() before spawning curl.exe so Windows has zero
    // open-handle contention while preserving owner-only DACL / 0600 permissions and auto-delete.
    let resp_path = create_private_temp_file()?.into_temp_path();
    let req_path = if let Some(body) = req.body {
        let mut tmp = create_private_temp_file()?;
        tmp.write_all(body)?;
        tmp.as_file().sync_all()?;
        Some(tmp.into_temp_path())
    } else {
        None
    };

    let args = build_curl_args(&req, pins);
    let config = build_curl_config(req.bearer, req.claim_token, &resp_path, req_path.as_deref())?;
    let mut child = Command::new(curl_binary()?)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().context("curl input")?;
    let write_result = stdin.write_all(config.as_bytes());
    drop(stdin);
    let out = child.wait_with_output()?;
    if out.status.success() {
        write_result?;
    }
    interpret_curl_response(
        req.action,
        out.status.success(),
        out.status.code(),
        &out.stdout,
        &out.stderr,
        &resp_path,
        req.max_response_bytes,
    )
}

fn pinned_curl_json(ep: &Endpoint, path: &str, token: &str, data: &Value) -> Result<Value> {
    let is_get = path == "/v1/nodes";
    let body_bytes = if is_get {
        None
    } else {
        let bytes = serde_json::to_vec(data)?;
        ensure!(bytes.len() <= http::BODY_LIMIT, "HTTP body too large");
        Some(bytes)
    };
    let response = run_pinned_curl(CurlRequest {
        action: "pinned HTTPS request",
        ep,
        method: if is_get { "GET" } else { "POST" },
        path,
        bearer: (path != "/v1/pair").then_some(token),
        claim_token: None,
        content_type: (!is_get).then_some("application/json"),
        body: body_bytes.as_deref(),
        max_time_secs: 15,
        max_response_bytes: http::BODY_LIMIT,
    })?;
    Ok(serde_json::from_slice(&response)?)
}

fn pinned_curl_download(
    ep: &Endpoint,
    path: &str,
    token: &str,
    claim_token: &str,
) -> Result<Vec<u8>> {
    run_pinned_curl(CurlRequest {
        action: "pinned HTTPS download",
        ep,
        method: "GET",
        path,
        bearer: Some(token),
        claim_token: Some(claim_token),
        content_type: None,
        body: None,
        max_time_secs: 120,
        max_response_bytes: http::BUNDLE_LIMIT,
    })
}

fn pinned_curl_upload(
    ep: &Endpoint,
    path: &str,
    token: &str,
    claim_token: &str,
    bytes: &[u8],
) -> Result<Value> {
    ensure!(bytes.len() <= http::BUNDLE_LIMIT, "HTTP body too large");
    let response = run_pinned_curl(CurlRequest {
        action: "pinned HTTPS upload",
        ep,
        method: "POST",
        path,
        bearer: Some(token),
        claim_token: Some(claim_token),
        content_type: Some("application/octet-stream"),
        body: Some(bytes),
        max_time_secs: 120,
        max_response_bytes: http::BODY_LIMIT,
    })?;
    Ok(serde_json::from_slice(&response)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_endpoint() -> Endpoint {
        Endpoint {
            addr: "192.168.1.10:7443".to_owned(),
            pins: vec![format!("sha256:{}", "a".repeat(64))],
            local_key: None,
            next_local_key: None,
            relay: None,
        }
    }

    #[test]
    fn endpoint_relay_validation_and_backward_compatibility() -> Result<()> {
        // Legacy worker.json without `relay` field still deserializes and validates cleanly.
        let legacy_json = serde_json::json!({
            "addr": "192.168.1.10:7443",
            "pins": [format!("sha256:{}", "a".repeat(64))],
        });
        let legacy: Endpoint = serde_json::from_value(legacy_json)?;
        assert!(legacy.relay.is_none());
        legacy.validate()?;

        // Relay-only endpoint with empty direct `addr` is valid when relay fields are valid.
        let relay_only = Endpoint {
            addr: String::new(),
            pins: vec![format!("sha256:{}", "b".repeat(64))],
            local_key: None,
            next_local_key: None,
            relay: Some(qiao_protocol::discovery::RelayEndpointConfig {
                relay_addr: "relay.example.com:7445".into(),
                hub_id: "hub-01".into(),
                tunnel_token: "tok_secret".into(),
            }),
        };
        relay_only.validate()?;
        let roundtrip: Endpoint = serde_json::from_str(&serde_json::to_string(&relay_only)?)?;
        assert_eq!(roundtrip.relay, relay_only.relay);

        // Missing both direct addr and relay is rejected.
        let empty = Endpoint {
            addr: String::new(),
            pins: vec![format!("sha256:{}", "b".repeat(64))],
            local_key: None,
            next_local_key: None,
            relay: None,
        };
        assert!(empty.validate().is_err());

        // Invalid relay fields are rejected.
        let mut bad_relay = relay_only.clone();
        bad_relay.relay.as_mut().unwrap().tunnel_token = String::new();
        assert!(bad_relay.validate().is_err());

        let mut bad_relay_addr = relay_only;
        bad_relay_addr.relay.as_mut().unwrap().relay_addr = "not-a-host-port".into();
        assert!(bad_relay_addr.validate().is_err());
        Ok(())
    }

    #[test]
    fn curl_args_and_config_disable_fail_and_expect_and_stream_bodies_from_files() -> Result<()> {
        let ep = sample_endpoint();
        let resp_path = Path::new(r"C:\Users\dev\AppData\Local\Temp\resp.bin");
        let req_path = Path::new(r"C:\Users\dev\AppData\Local\Temp\req.json");

        // POST JSON uses @file, Expect: removal, and --write-out without --fail.
        let post_req = CurlRequest {
            action: "pinned HTTPS request",
            ep: &ep,
            method: "POST",
            path: "/v1/jobs/job_123/complete",
            bearer: Some("qnode_token"),
            claim_token: None,
            content_type: Some("application/json"),
            body: Some(br#"{"claim_token":"c"}"#),
            max_time_secs: 15,
            max_response_bytes: http::BODY_LIMIT,
        };
        let post_args = build_curl_args(&post_req, "sha256//pin".to_owned());
        assert!(!post_args.iter().any(|a| a == "--fail"));
        assert!(post_args.windows(2).any(|w| w == ["--write-out", "%{http_code}"]));
        assert!(post_args.windows(2).any(|w| w == ["--header", "Expect:"]));
        assert!(
            post_args
                .windows(2)
                .any(|w| w == ["--header", "Content-Type: application/json"])
        );
        let post_cfg = build_curl_config(post_req.bearer, None, resp_path, Some(req_path))?;
        assert!(post_cfg.contains("header = \"Authorization: Bearer qnode_token\"\n"));
        assert!(post_cfg.contains("output = \"C:\\\\Users\\\\dev\\\\AppData\\\\Local\\\\Temp\\\\resp.bin\"\n"));
        assert!(post_cfg.contains("data-binary = \"@C:\\\\Users\\\\dev\\\\AppData\\\\Local\\\\Temp\\\\req.json\"\n"));

        // GET /v1/nodes omits Content-Type, Expect:, and data-binary.
        let get_req = CurlRequest {
            action: "pinned HTTPS request",
            ep: &ep,
            method: "GET",
            path: "/v1/nodes",
            bearer: Some("qnode_token"),
            claim_token: None,
            content_type: None,
            body: None,
            max_time_secs: 15,
            max_response_bytes: http::BODY_LIMIT,
        };
        let get_args = build_curl_args(&get_req, "sha256//pin".to_owned());
        assert!(!get_args.iter().any(|a| a == "Expect:"));
        assert!(!get_args.iter().any(|a| a.starts_with("Content-Type:")));
        let get_cfg = build_curl_config(get_req.bearer, None, resp_path, None)?;
        assert!(!get_cfg.contains("data-binary"));
        assert!(get_cfg.contains("output = "));

        // Upload includes Expect: removal and X-Qiao-Claim-Token in config.
        let upload_req = CurlRequest {
            action: "pinned HTTPS upload",
            ep: &ep,
            method: "POST",
            path: "/v1/jobs/job_123/bundle",
            bearer: Some("qnode_token"),
            claim_token: Some("claim_abc"),
            content_type: Some("application/octet-stream"),
            body: Some(b"bundle-bytes"),
            max_time_secs: 120,
            max_response_bytes: http::BODY_LIMIT,
        };
        let upload_args = build_curl_args(&upload_req, "sha256//pin".to_owned());
        assert!(upload_args.windows(2).any(|w| w == ["--header", "Expect:"]));
        let upload_cfg = build_curl_config(
            upload_req.bearer,
            upload_req.claim_token,
            resp_path,
            Some(req_path),
        )?;
        assert!(upload_cfg.contains("header = \"X-Qiao-Claim-Token: claim_abc\"\n"));

        Ok(())
    }

    #[test]
    fn interpret_curl_response_maps_http_status_stderr_and_size_bounds() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let resp = tmp.path().join("resp.bin");

        // 200 OK returns response bytes cleanly.
        std::fs::write(&resp, br#"{"accepted":true}"#)?;
        let ok = interpret_curl_response(
            "pinned HTTPS request",
            true,
            Some(0),
            b"200",
            b"",
            &resp,
            http::BODY_LIMIT,
        )?;
        assert_eq!(ok, br#"{"accepted":true}"#);

        // 401 / 403 / 409 propagate exact `Hub HTTP {status}: {detail}` format for fencing detection.
        for (code, detail) in [
            ("401", "unauthorized node"),
            ("403", "invalid claim token"),
            ("409", "conflicting completion replay"),
        ] {
            std::fs::write(&resp, format!(r#"{{"error":"{detail}"}}"#))?;
            let err = interpret_curl_response(
                "pinned HTTPS request",
                true,
                Some(0),
                code.as_bytes(),
                b"",
                &resp,
                http::BODY_LIMIT,
            )
            .unwrap_err();
            assert_eq!(format!("{err:#}"), format!("Hub HTTP {code}: {detail}"));
        }

        // Non-JSON error body falls back to "request rejected".
        std::fs::write(&resp, b"upstream error")?;
        let err = interpret_curl_response(
            "pinned HTTPS download",
            true,
            Some(0),
            b"500",
            b"",
            &resp,
            http::BUNDLE_LIMIT,
        )
        .unwrap_err();
        assert_eq!(format!("{err:#}"), "Hub HTTP 500: request rejected");

        // Curl exit failure includes exit code and scrubbed stderr diagnostic.
        let secret_stderr = format!(
            "curl: (90) SSL: public key does not match pinned public key!\nAuthorization: Bearer qnode_{}\n",
            "f".repeat(64)
        );
        let curl_err = interpret_curl_response(
            "pinned HTTPS upload",
            false,
            Some(90),
            b"000",
            secret_stderr.as_bytes(),
            &resp,
            http::BODY_LIMIT,
        )
        .unwrap_err();
        let msg = format!("{curl_err:#}");
        assert!(msg.contains("curl exit 90"), "unexpected error: {msg}");
        assert!(msg.contains("public key does not match"), "unexpected error: {msg}");
        assert!(!msg.contains(&"f".repeat(64)), "secret leaked in error: {msg}");

        // Invalid HTTP status "000" even with exit 0 is rejected.
        assert!(
            interpret_curl_response(
                "pinned HTTPS request",
                true,
                Some(0),
                b"000",
                b"",
                &resp,
                http::BODY_LIMIT,
            )
            .is_err()
        );

        // Response exceeding max_bytes fails closed before reading unbounded bytes.
        std::fs::write(&resp, vec![b'x'; 128])?;
        let limit_err = interpret_curl_response(
            "pinned HTTPS download",
            true,
            Some(0),
            b"200",
            b"",
            &resp,
            64,
        )
        .unwrap_err();
        assert!(format!("{limit_err:#}").contains("exceeds limit"));

        Ok(())
    }
}

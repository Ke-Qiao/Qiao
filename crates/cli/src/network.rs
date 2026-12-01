//! Private state files, pairing URI grammar and the pinned worker transport.
pub(crate) mod http;
#[cfg(unix)]
pub(crate) mod tls;
#[cfg(windows)]
mod windows_private;
use anyhow::{Context, Result, bail, ensure};
use qiao_protocol::{
    crypto::{constant_time_eq, hex_encode, hmac_sha256, random_hex, sha256_hex},
    hub::{hex_of_len, valid_pin},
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
}

impl Endpoint {
    pub fn validate(&self) -> Result<()> {
        validate_addr(&self.addr)?;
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
    let timeout = Duration::from_secs(8);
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
        ),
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
    validate_request(path, token)?;
    #[cfg(unix)]
    {
        if ep.local_key.is_none() && !tls::available() {
            return pinned_curl(ep, path, token, data);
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
        pinned_curl(ep, path, token, data)
    }
}

// Windows ships curl.exe with Schannel. The pinned key is checked on the very connection
// carrying the request. Keep the authorization header and JSON off the process command line.
fn pinned_curl(ep: &Endpoint, path: &str, token: &str, data: &Value) -> Result<Value> {
    use std::process::{Command, Stdio};
    let pins = ep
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
        .join(";");
    #[cfg(unix)]
    let curl = "curl";
    #[cfg(windows)]
    let curl = PathBuf::from(env::var_os("SystemRoot").context("SystemRoot unavailable")?)
        .join("System32/curl.exe");
    let mut child = Command::new(curl)
        .args([
            "-q",
            "--silent",
            "--show-error",
            "--fail",
            "--proto",
            "=https",
            "--tlsv1.2",
            "--noproxy",
            "*",
            "--max-time",
            "8",
            "--max-filesize",
            "131072",
            "--insecure",
            "--pinnedpubkey",
            &pins,
            "--http1.1",
            "--request",
            if path == "/v1/nodes" { "GET" } else { "POST" },
            "--header",
            "Content-Type: application/json",
            "--config",
            "-",
            "--url",
            &format!("https://{}{path}", ep.addr),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().context("curl input")?;
    if path != "/v1/pair" {
        writeln!(stdin, "header = \"Authorization: Bearer {token}\"")?;
    }
    let json = serde_json::to_string(data)?
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    writeln!(stdin, "data-binary = \"{json}\"")?;
    drop(stdin);
    let out = child.wait_with_output()?;
    ensure!(out.status.success(), "pinned HTTPS request failed");
    Ok(serde_json::from_slice(&out.stdout)?)
}

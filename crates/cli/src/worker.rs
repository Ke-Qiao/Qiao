//! Pair once, store the pinned endpoint and node bearer privately, then report capabilities.
use crate::network::{self, Endpoint};
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use qiao_protocol::hub::{Capabilities, hex_of_len, valid_label, valid_pin};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Subcommand)]
pub enum CommandLine {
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
        #[arg(long)]
        once: bool,
        /// Additional trusted SPKI pin for a staged certificate rotation.
        #[arg(long)]
        tls_pin: Vec<String>,
    },
}

#[derive(Serialize, Deserialize)]
struct Credential {
    endpoint: Endpoint,
    node_id: String,
    bearer: String,
    labels: BTreeSet<String>,
    max_concurrency: u32,
}

pub fn capabilities(labels: &BTreeSet<String>, max_concurrency: u32) -> Result<Capabilities> {
    qiao_protocol::hub::host::detect(labels, max_concurrency, |tool| {
        qiao_agents::executable(tool).is_some()
    })
}

impl CommandLine {
    pub fn run(self) -> Result<Value> {
        match self {
            Self::Pair {
                pairing_uri,
                name,
                labels,
                max_concurrency,
                state_dir,
            } => {
                let dir = network::state_dir(state_dir.as_deref(), "Worker")?;
                let name = name
                    .or_else(|| {
                        std::env::var("COMPUTERNAME")
                            .or_else(|_| std::env::var("HOSTNAME"))
                            .ok()
                    })
                    .unwrap_or_else(|| "Qiao Worker".into());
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
                tls_pin,
            } => {
                let dir = network::state_dir(state_dir.as_deref(), "Worker")?;
                let mut worker = Session::load(&dir, &tls_pin)?;
                loop {
                    match worker.heartbeat_with(network::exchange) {
                        Ok((result, delay)) => {
                            if once {
                                return Ok(result);
                            }
                            std::thread::sleep(delay);
                        }
                        Err(e) if once => return Err(e),
                        Err(e) => {
                            eprintln!("worker heartbeat: {e}");
                            std::thread::sleep(Duration::from_secs(2));
                        }
                    }
                }
            }
        }
    }
}

pub fn pair_with(
    dir: &Path,
    uri: &str,
    name: &str,
    labels: BTreeSet<String>,
    max: u32,
    mut exchange: impl FnMut(&Endpoint, &str, &str, &Value) -> Result<Value>,
) -> Result<Value> {
    let (mut endpoint, token) = network::parse_uri(uri)?;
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
    ensure!(
        !file.try_exists()?,
        "worker already paired in this state directory"
    );
    let reply = exchange(
        &endpoint,
        "/v1/pair",
        &token,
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
    if endpoint.local_key.is_some() {
        let active = reply["pin"].as_str().context("missing loopback pin")?;
        ensure!(
            endpoint.pins.iter().any(|p| p == active),
            "unknown loopback identity"
        );
        let second = reply["next_pin"]
            .as_str()
            .filter(|p| endpoint.pins.iter().any(|known| known == p));
        endpoint.pins = std::iter::once(active)
            .chain(second)
            .map(str::to_owned)
            .collect();
        endpoint.next_local_key = second
            .map(|_| {
                reply["next_local_key"]
                    .as_str()
                    .filter(|s| hex_of_len(s, 64))
                    .map(str::to_owned)
                    .context("invalid staged node proof key")
            })
            .transpose()?;
        endpoint.local_key = Some(
            reply["local_key"]
                .as_str()
                .filter(|s| hex_of_len(s, 64))
                .context("invalid node proof key")?
                .into(),
        );
    }
    let cred = Credential {
        endpoint,
        node_id,
        bearer,
        labels,
        max_concurrency: max,
    };
    network::save_json(&file, &cred, false)?;
    Ok(json!({"node_id":cred.node_id,"name":name,"pins":cred.endpoint.pins,"paired":true}))
}

pub struct Session {
    credential: Credential,
    seq: u64,
    rtt_ms: Option<u32>,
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
        })
    }
    pub fn heartbeat_with(
        &mut self,
        mut exchange: impl FnMut(&Endpoint, &str, &str, &Value) -> Result<Value>,
    ) -> Result<(Value, Duration)> {
        let c = &self.credential;
        let caps = capabilities(&c.labels, c.max_concurrency)?;
        self.seq += 1;
        let body =
            json!({"node_id":c.node_id,"capabilities":caps,"hb_seq":self.seq,"rtt_ms":self.rtt_ms});
        let sent = Instant::now();
        let reply = exchange(&c.endpoint, "/v1/nodes/heartbeat", &c.bearer, &body)?;
        ensure!(
            reply["hb_seq"].as_u64() == Some(self.seq)
                && reply["node_id"].as_str() == Some(&c.node_id),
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
            json!({"online":true,"node_id":c.node_id,"hb_seq":self.seq,"rtt_ms":self.rtt_ms}),
            remaining / 3,
        ))
    }
}

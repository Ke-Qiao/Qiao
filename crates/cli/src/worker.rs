//! Pair once, store the pinned endpoint and node bearer privately, then report capabilities
//! and execute jobs dispatched by the Control Hub.
pub mod exec;

use crate::network::{self, Endpoint};
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use qiao_protocol::hub::{
    Capabilities, RemoteJobAssignment, RemoteJobResult, hex_of_len, valid_label, valid_pin,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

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
    cached_models: BTreeMap<String, Vec<String>>,
    models_probed_at: Option<Instant>,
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
        })
    }

    pub fn node_id(&self) -> &str {
        &self.credential.node_id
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
        let c = &self.credential;
        self.seq += 1;
        let mut body = json!({
            "node_id": c.node_id,
            "capabilities": caps,
            "hb_seq": self.seq,
            "rtt_ms": self.rtt_ms,
            "active_reservations": active_reservations,
        });
        if !self.cached_models.is_empty() {
            body["tool_models"] = serde_json::to_value(&self.cached_models)?;
        }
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

    pub fn poll_job<C: HubClient>(&self, client: &C) -> Result<Option<RemoteJobAssignment>> {
        let c = &self.credential;
        let reply = client.post_json(
            &c.endpoint,
            "/v1/jobs/poll",
            &c.bearer,
            &json!({"node_id": c.node_id}),
        )?;
        let Some(job_val) = reply.get("job").filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_value(job_val.clone())?))
    }

    /// Poll for one queued job assigned to this node and execute it synchronously.
    pub fn poll_and_execute_once<C: HubClient + 'static>(
        &self,
        client: Arc<C>,
    ) -> Result<Option<RemoteJobResult>> {
        let Some(assignment) = self.poll_job(client.as_ref())? else {
            return Ok(None);
        };
        let res = exec::execute_assignment(
            client,
            self.credential.endpoint.clone(),
            self.credential.node_id.clone(),
            self.credential.bearer.clone(),
            assignment,
        )?;
        Ok(Some(res))
    }

    /// Continuous Worker daemon loop: sends node heartbeats, polls for jobs up to
    /// `max_concurrency`, and runs each job concurrently in its own supervised thread.
    pub fn serve_forever<C: HubClient + 'static>(&mut self, client: Arc<C>) -> Result<Value> {
        let active: Arc<Mutex<BTreeSet<String>>> = Arc::new(Mutex::new(BTreeSet::new()));
        let max_slots = self.credential.max_concurrency as usize;
        let mut next_hb = Instant::now();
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
                        next_hb = Instant::now() + delay.min(Duration::from_secs(8));
                    }
                    Err(e) => {
                        eprintln!("worker heartbeat: {e}");
                        next_hb = Instant::now() + Duration::from_secs(2);
                    }
                }
            }
            if active_list.len() < max_slots {
                match self.poll_job(client.as_ref()) {
                    Ok(Some(assignment)) => {
                        let res_id = assignment.reservation_id.clone();
                        if let Ok(mut g) = active.lock() {
                            g.insert(res_id.clone());
                        }
                        let c = Arc::clone(&client);
                        let ep = self.credential.endpoint.clone();
                        let nid = self.credential.node_id.clone();
                        let bearer = self.credential.bearer.clone();
                        let active_clone = Arc::clone(&active);
                        thread::spawn(move || {
                            if let Err(e) = exec::execute_assignment(c, ep, nid, bearer, assignment)
                            {
                                eprintln!("worker job execution error: {e:#}");
                            }
                            if let Ok(mut g) = active_clone.lock() {
                                g.remove(&res_id);
                            }
                        });
                        continue;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        eprintln!("worker job poll: {e}");
                    }
                }
            }
            thread::sleep(Duration::from_millis(250));
        }
    }
}

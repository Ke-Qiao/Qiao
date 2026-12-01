use crate::network::{self, read_json, save_json, tls};
use anyhow::{Context, Result, ensure};
use qiao_protocol::crypto::{hmac_sha256, random_hex, sha256_hex};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    process::{Command, Stdio},
};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Identity {
    pub pin: String,
    pub key_dir: String,
    pub loopback_seed: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Pins {
    pub active: Identity,
    pub staged: Option<Identity>,
}

impl Pins {
    pub fn load(dir: &Path) -> Result<Self> {
        read_json(&dir.join("identity.json"))
    }

    pub fn init(dir: &Path, rotate: bool, stage: bool) -> Result<Self> {
        ensure!(!stage || rotate, "--stage requires --rotate-cert");
        qiao_sys::fs_private::create_private_dir_all(dir)?;
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(dir.join("identity.lock"))?;
        lock.lock()?;
        let path = dir.join("identity.json");
        let pins = if path.try_exists()? {
            let mut pins = Self::load(dir)?;
            if !rotate {
                return Ok(pins);
            }
            if stage {
                if pins.staged.is_none() {
                    let next = if pins.active.loopback_seed.is_some() {
                        Identity::loopback()?
                    } else {
                        let next = Identity::generate(dir)?;
                        ensure!(
                            next.loopback_seed.is_none(),
                            "TLS rotation requires system OpenSSL"
                        );
                        next
                    };
                    pins.staged = Some(next);
                }
            } else {
                pins.active = pins
                    .staged
                    .take()
                    .context("stage the replacement identity before rotation")?;
            }
            pins
        } else {
            ensure!(!rotate, "initialize the Hub before rotating");
            Self {
                active: Identity::generate(dir)?,
                staged: None,
            }
        };
        save_json(&path, &pins, true)?;
        Ok(pins)
    }
}

impl Identity {
    fn loopback() -> Result<Self> {
        let seed = random_hex(32)?;
        let identity = hmac_sha256(seed.as_bytes(), b"Qiao loopback identity v1");
        Ok(Self {
            pin: format!("sha256:{}", sha256_hex(&identity)),
            key_dir: String::new(),
            loopback_seed: Some(seed),
        })
    }

    fn generate(dir: &Path) -> Result<Self> {
        let program = Command::new("openssl")
            .arg("version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let installed = match program {
            Ok(status) => {
                ensure!(status.success(), "openssl version failed");
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        if !installed || !tls::available() {
            return Self::loopback();
        }
        let tmp = tempfile::Builder::new()
            .prefix("identity-")
            .tempdir_in(dir)?;
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700))?;
        let cert = tmp.path().join("cert.pem");
        let key = tmp.path().join("key.pem");
        let output = Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "825",
                "-subj",
                "/CN=Qiao Control Hub",
                "-keyout",
            ])
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .stdin(Stdio::null())
            .output()?;
        ensure!(output.status.success(), "generate Hub TLS identity");
        for path in [&key, &cert] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
        let public = Command::new("openssl")
            .args(["x509", "-pubkey", "-noout", "-in"])
            .arg(&cert)
            .output()?;
        ensure!(public.status.success(), "read certificate public key");
        let mut proc = Command::new("openssl")
            .args(["pkey", "-pubin", "-outform", "DER"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        proc.stdin
            .take()
            .context("openssl stdin")?
            .write_all(&public.stdout)?;
        let der = proc.wait_with_output()?;
        ensure!(
            der.status.success() && !der.stdout.is_empty(),
            "encode SubjectPublicKeyInfo"
        );
        let pin = format!("sha256:{}", sha256_hex(&der.stdout));
        let key_dir = tmp
            .keep()
            .file_name()
            .context("identity directory")?
            .to_string_lossy()
            .into_owned();
        Ok(Self {
            pin,
            key_dir,
            loopback_seed: None,
        })
    }

    pub fn proof_key(&self, token: &str) -> Option<String> {
        self.loopback_seed
            .as_ref()
            .map(|seed| network::local_key(seed, &sha256_hex(token.as_bytes())))
    }
}

//! Cross-platform LAN discovery, Short Authentication String (SAS),
//! Assist Code (协助码), and Relay Endpoint primitives shared between
//! the Qiao Control Hub, Relay server, and headless Workers (macOS, Linux, Windows).

use crate::{
    crypto::{constant_time_eq, fill_random, hex_encode, hmac_sha256, sha256_bytes},
    placement::{TargetArch, TargetOs},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

pub const LAN_DISCOVERY_PORT: u16 = 7444;
pub const LAN_MULTICAST_V4: [u8; 4] = [239, 255, 74, 43];
pub const LAN_PROTOCOL_VERSION: &str = "qiao-lan-v1";
pub const DEFAULT_RELAY_PORT: u16 = 7445;
pub const ASSIST_TTL_MS: i64 = 10 * 60 * 1000;
pub const ASSIST_PROTOCOL_VERSION: &str = "qiao-assist-v1";
pub const DIRECT_ASSIST_PREFIX: &str = "QIAO-D1-";

/// Worker OS enum alias matching [`TargetOs`] wire values (`macos`, `linux`, `windows`).
pub type WorkerOs = TargetOs;
/// Worker CPU architecture enum alias matching [`TargetArch`] wire values (`aarch64`, `x86_64`).
pub type WorkerArch = TargetArch;

const PASSCODE_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const PASSCODE_LEN: usize = 6;
const MAX_DIRECT_ASSIST_B64_LEN: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanProbe {
    pub version: String,
    pub probe_id: String,
    #[serde(default)]
    pub hub_name: Option<String>,
    #[serde(default)]
    pub hub_pin: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanBeacon {
    pub version: String,
    pub device_id: String,
    pub name: String,
    pub os: WorkerOs,
    pub arch: WorkerArch,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    pub max_concurrency: u32,
    pub offer_port: u16,
    pub nonce: String,
    #[serde(default)]
    pub already_paired: bool,
    #[serde(default)]
    pub paired_hub_pin: Option<String>,
    pub timestamp_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanOffer {
    pub version: String,
    pub hub_name: String,
    pub hub_addr: String,
    pub hub_pin: String,
    #[serde(default)]
    pub next_pin: Option<String>,
    #[serde(default)]
    pub local_key: Option<String>,
    #[serde(default)]
    pub next_local_key: Option<String>,
    pub enroll_token: String,
    pub sas_code: String,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanOfferReply {
    pub accepted: bool,
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredLanPeer {
    pub device_id: String,
    pub name: String,
    pub os: WorkerOs,
    pub arch: WorkerArch,
    pub ip: String,
    pub offer_port: u16,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    pub max_concurrency: u32,
    #[serde(default)]
    pub already_paired: bool,
    #[serde(default)]
    pub paired_this_hub: bool,
    pub nonce: String,
}

/// Deterministic 6-digit Short Authentication String formatted as `"DDD DDD"` (e.g. `"482 917"`).
///
/// Computed as SHA-256 over `"qiao-sas-v1\0" + hub_pin + "\0" + worker_nonce + "\0" + enroll_token`,
/// taking the first 4 bytes as big-endian `u32` modulo `1_000_000`.
pub fn compute_sas_code(hub_pin: &str, worker_nonce: &str, enroll_token: &str) -> String {
    let mut preimage = Vec::with_capacity(
        "qiao-sas-v1".len() + 3 + hub_pin.len() + worker_nonce.len() + enroll_token.len(),
    );
    preimage.extend_from_slice(b"qiao-sas-v1\0");
    preimage.extend_from_slice(hub_pin.as_bytes());
    preimage.push(0);
    preimage.extend_from_slice(worker_nonce.as_bytes());
    preimage.push(0);
    preimage.extend_from_slice(enroll_token.as_bytes());
    let digest = sha256_bytes(&preimage);
    let num = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{:03} {:03}", num / 1_000, num % 1_000)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayEndpointConfig {
    pub relay_addr: String,
    pub hub_id: String,
    pub tunnel_token: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistWorkerMeta {
    pub device_id: String,
    pub name: String,
    pub os: WorkerOs,
    pub arch: WorkerArch,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    pub max_concurrency: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistOffer {
    pub version: String,
    pub hub_id: String,
    pub hub_name: String,
    pub hub_pin: String,
    #[serde(default)]
    pub next_pin: Option<String>,
    #[serde(default)]
    pub local_key: Option<String>,
    #[serde(default)]
    pub next_local_key: Option<String>,
    pub enroll_token: String,
    #[serde(default)]
    pub relay_addr: Option<String>,
    #[serde(default)]
    pub tunnel_token: Option<String>,
    #[serde(default)]
    pub direct_addrs: Vec<String>,
    pub sas_code: String,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedAssistOffer {
    pub offer: AssistOffer,
    pub proof: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistOfferReply {
    pub accepted: bool,
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Generate a 6-character security passcode from the unambiguous Crockford-style alphabet
/// `23456789ABCDEFGHJKLMNPQRSTUVWXYZ` (omitting `0`, `O`, `1`, `I`) using the OS CSPRNG.
pub fn generate_passcode() -> Result<String> {
    let mut raw = [0u8; PASSCODE_LEN];
    fill_random(&mut raw)?;
    let mut out = String::with_capacity(PASSCODE_LEN);
    for b in raw {
        // Alphabet length is 32 (power of 2), so masking the low 5 bits has zero modulo bias.
        out.push(PASSCODE_ALPHABET[(b & 0x1f) as usize] as char);
    }
    Ok(out)
}

/// Normalize a user-typed passcode by trimming/stripping spaces and dashes and uppercasing ASCII.
pub fn normalize_passcode(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Generate a uniform random 9-digit assist code formatted as `"XXX-XXX-XXX"` using the OS CSPRNG.
pub fn generate_assist_code() -> Result<String> {
    // Largest multiple of 1_000_000_000 fitting in u32 for unbiased rejection sampling.
    const LIMIT: u32 = 4_000_000_000;
    loop {
        let mut buf = [0u8; 4];
        fill_random(&mut buf)?;
        let val = u32::from_be_bytes(buf);
        if val < LIMIT {
            let n = val % 1_000_000_000;
            let a = n / 1_000_000;
            let b = (n / 1_000) % 1_000;
            let c = n % 1_000;
            return Ok(format!("{a:03}-{b:03}-{c:03}"));
        }
    }
}

/// Strip leading `QIAO-` (case-insensitive), spaces, and dashes; validate exactly 9 ASCII digits;
/// and format canonically as `"XXX-XXX-XXX"`.
pub fn normalize_assist_code(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let rest = strip_qiao_prefix(trimmed).unwrap_or(trimmed);
    let mut digits = String::with_capacity(9);
    for ch in rest.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if ch == '-' || ch.is_ascii_whitespace() {
            continue;
        } else {
            return None;
        }
    }
    if digits.len() != 9 {
        return None;
    }
    Some(format!(
        "{}-{}-{}",
        &digits[0..3],
        &digits[3..6],
        &digits[6..9]
    ))
}

fn strip_qiao_prefix(s: &str) -> Option<&str> {
    if s.len() >= 4 && s[..4].eq_ignore_ascii_case("QIAO") {
        let after = &s[4..];
        let trimmed = after.trim_start_matches(|c: char| c == '-' || c.is_ascii_whitespace());
        if trimmed.len() < after.len() {
            return Some(trimmed);
        }
    }
    None
}

/// Compute the zero-knowledge passcode verifier sent to the Relay server so the Relay can reject
/// bad passcodes without ever learning the plaintext passcode.
pub fn assist_passcode_verifier(code: &str, passcode: &str) -> String {
    let normalized_code = normalize_assist_code(code).unwrap_or_else(|| code.trim().to_owned());
    let normalized_pass = normalize_passcode(passcode);
    let msg = format!("qiao-assist-v1:{normalized_code}");
    hex_encode(&hmac_sha256(normalized_pass.as_bytes(), msg.as_bytes()))
}

fn canonical_offer_bytes(offer: &AssistOffer) -> Result<Vec<u8>> {
    // AssistOffer has fixed struct field order and contains no hash-ordered collections,
    // so compact JSON serialization via serde_json is deterministic across all platforms.
    serde_json::to_vec(offer).context("serialize canonical AssistOffer")
}

/// Sign an [`AssistOffer`] using HMAC-SHA256 keyed by the shared assist passcode so an untrusted
/// Relay cannot forge or tamper with `hub_pin`, `enroll_token`, `relay_addr`, or `direct_addrs`.
pub fn sign_assist_offer(passcode: &str, offer: &AssistOffer) -> Result<SignedAssistOffer> {
    let key = normalize_passcode(passcode);
    ensure!(!key.is_empty(), "assist passcode must not be empty");
    let canonical = canonical_offer_bytes(offer)?;
    let proof = hex_encode(&hmac_sha256(key.as_bytes(), &canonical));
    Ok(SignedAssistOffer {
        offer: offer.clone(),
        proof,
    })
}

/// Verify a [`SignedAssistOffer`] in constant time against the expected assist passcode.
pub fn verify_assist_offer(passcode: &str, signed: &SignedAssistOffer) -> Result<bool> {
    let key = normalize_passcode(passcode);
    ensure!(!key.is_empty(), "assist passcode must not be empty");
    let canonical = canonical_offer_bytes(&signed.offer)?;
    let expected = hex_encode(&hmac_sha256(key.as_bytes(), &canonical));
    let actual = signed.proof.trim().to_ascii_lowercase();
    Ok(constant_time_eq(expected.as_bytes(), actual.as_bytes()))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectAssistPayload {
    pub addr: String,
    pub device_id: String,
    pub nonce: String,
    pub passcode: String,
}

impl DirectAssistPayload {
    fn validate(&self) -> Result<()> {
        ensure!(!self.addr.trim().is_empty(), "direct assist addr is empty");
        ensure!(
            !self.device_id.trim().is_empty(),
            "direct assist device_id is empty"
        );
        ensure!(
            !self.nonce.trim().is_empty(),
            "direct assist nonce is empty"
        );
        ensure!(
            !normalize_passcode(&self.passcode).is_empty(),
            "direct assist passcode is empty"
        );
        Ok(())
    }
}

/// Encode a direct-connect assist payload (usable over Tailscale/VPN/routed LAN without any Relay)
/// into `"QIAO-D1-<base64url_nopad(json)>"`.
pub fn encode_direct_assist_code(payload: &DirectAssistPayload) -> Result<String> {
    payload.validate()?;
    let json = serde_json::to_vec(payload).context("serialize DirectAssistPayload")?;
    Ok(format!("{DIRECT_ASSIST_PREFIX}{}", base64url_encode(&json)))
}

/// Decode a `"QIAO-D1-<base64url_nopad(json)>"` direct assist code back into [`DirectAssistPayload`].
pub fn decode_direct_assist_code(raw: &str) -> Result<DirectAssistPayload> {
    let trimmed = raw.trim();
    ensure!(
        trimmed.len() > DIRECT_ASSIST_PREFIX.len()
            && trimmed[..DIRECT_ASSIST_PREFIX.len()].eq_ignore_ascii_case(DIRECT_ASSIST_PREFIX),
        "expected direct assist code starting with {DIRECT_ASSIST_PREFIX}"
    );
    let encoded = &trimmed[DIRECT_ASSIST_PREFIX.len()..];
    ensure!(
        encoded.len() <= MAX_DIRECT_ASSIST_B64_LEN,
        "direct assist code exceeds maximum length"
    );
    let decoded = base64url_decode(encoded)?;
    let payload: DirectAssistPayload =
        serde_json::from_slice(&decoded).context("decode DirectAssistPayload JSON")?;
    payload.validate()?;
    Ok(payload)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedAssistInput {
    Relay {
        code: String,
        passcode: Option<String>,
    },
    Direct(DirectAssistPayload),
}

/// Parse user-entered Assist Code input in any supported format:
/// - Direct assist code: `"QIAO-D1-<base64url>"`
/// - Combined Relay code + passcode: `"QIAO-482917305-K7M4P9"`, `"482-917-305 K7M4P9"`,
///   `"482-917-305/K7M4P9"`, `"482917305 K7M4P9"`, `"482-917-305-K7M4P9"`
/// - Relay code alone (with optional `separate_passcode`): `"482-917-305"`
pub fn parse_assist_input(raw: &str, separate_passcode: Option<&str>) -> Result<ParsedAssistInput> {
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "assist code must not be empty");

    if trimmed.len() >= DIRECT_ASSIST_PREFIX.len()
        && trimmed[..DIRECT_ASSIST_PREFIX.len()].eq_ignore_ascii_case(DIRECT_ASSIST_PREFIX)
    {
        return Ok(ParsedAssistInput::Direct(decode_direct_assist_code(
            trimmed,
        )?));
    }

    let sep_pass = separate_passcode
        .map(normalize_passcode)
        .filter(|s| !s.is_empty());
    if let Some(ref p) = sep_pass {
        validate_passcode_chars(p)?;
    }

    if let Some(code) = normalize_assist_code(trimmed) {
        return Ok(ParsedAssistInput::Relay {
            code,
            passcode: sep_pass,
        });
    }

    let rest = strip_qiao_prefix(trimmed).unwrap_or(trimmed);

    // Explicit slash split: e.g. "482-917-305/K7M4P9" or "482917305/k7m4p9".
    if let Some((left, right)) = rest.split_once('/') {
        let code = normalize_assist_code(left)
            .context("invalid 9-digit assist code before '/'")?;
        let inline_pass = normalize_passcode(right);
        ensure!(!inline_pass.is_empty(), "missing passcode after '/'");
        validate_passcode_chars(&inline_pass)?;
        let passcode = merge_passcodes(Some(inline_pass), sep_pass)?;
        return Ok(ParsedAssistInput::Relay { code, passcode });
    }

    // Consume 9 ASCII digits allowing spaces and '-' between digit groups, then require a
    // separator before the trailing passcode (e.g. "482917305-K7M4P9", "482-917-305 K7M4P9").
    let mut digits = String::with_capacity(9);
    let mut split_idx = None;
    for (idx, ch) in rest.char_indices() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            if digits.len() == 9 {
                split_idx = Some(idx + ch.len_utf8());
                break;
            }
        } else if ch == '-' || ch.is_ascii_whitespace() {
            continue;
        } else {
            bail!("invalid assist code format");
        }
    }

    let Some(after_digits_idx) = split_idx else {
        bail!("expected 9-digit assist code or QIAO-D1-... direct assist code");
    };
    let tail = &rest[after_digits_idx..];
    ensure!(
        tail.starts_with(|c: char| c == '-' || c == '/' || c.is_ascii_whitespace()),
        "invalid assist code format: expected separator before passcode"
    );
    let raw_pass = tail.trim_start_matches(|c: char| c == '-' || c == '/' || c.is_ascii_whitespace());
    let inline_pass = normalize_passcode(raw_pass);
    ensure!(!inline_pass.is_empty(), "missing assist passcode");
    validate_passcode_chars(&inline_pass)?;

    let code = format!("{}-{}-{}", &digits[0..3], &digits[3..6], &digits[6..9]);
    let passcode = merge_passcodes(Some(inline_pass), sep_pass)?;
    Ok(ParsedAssistInput::Relay { code, passcode })
}

fn validate_passcode_chars(passcode: &str) -> Result<()> {
    ensure!(
        !passcode.is_empty()
            && passcode.len() <= 32
            && passcode.bytes().all(|b| b.is_ascii_alphanumeric()),
        "invalid assist passcode characters"
    );
    Ok(())
}

fn merge_passcodes(inline: Option<String>, separate: Option<String>) -> Result<Option<String>> {
    match (inline, separate) {
        (Some(a), Some(b)) => {
            ensure!(
                a == b,
                "conflicting inline passcode and separate passcode provided"
            );
            Ok(Some(a))
        }
        (Some(a), None) => Ok(Some(a)),
        (None, Some(b)) => Ok(Some(b)),
        (None, None) => Ok(None),
    }
}

const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let chunks = input.chunks_exact(3);
    let rem = chunks.remainder();
    for c in chunks {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
        out.push(B64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[(n & 0x3f) as usize] as char);
    }
    match rem {
        [b0] => {
            let n = (*b0 as u32) << 16;
            out.push(B64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        }
        [b0, b1] => {
            let n = ((*b0 as u32) << 16) | ((*b1 as u32) << 8);
            out.push(B64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
            out.push(B64URL_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        }
        _ => {}
    }
    out
}

fn base64url_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

fn base64url_decode(input: &str) -> Result<Vec<u8>> {
    let bytes = input.as_bytes();
    ensure!(
        bytes.len() % 4 != 1,
        "invalid base64url length in direct assist code"
    );
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let chunks = bytes.chunks_exact(4);
    let rem = chunks.remainder();
    for c in chunks {
        let v0 = base64url_val(c[0]).context("invalid base64url character")?;
        let v1 = base64url_val(c[1]).context("invalid base64url character")?;
        let v2 = base64url_val(c[2]).context("invalid base64url character")?;
        let v3 = base64url_val(c[3]).context("invalid base64url character")?;
        out.push((v0 << 2) | (v1 >> 4));
        out.push(((v1 & 0x0f) << 4) | (v2 >> 2));
        out.push(((v2 & 0x03) << 6) | v3);
    }
    match rem {
        [] => {}
        [c0, c1] => {
            let v0 = base64url_val(*c0).context("invalid base64url character")?;
            let v1 = base64url_val(*c1).context("invalid base64url character")?;
            ensure!(
                (v1 & 0x0f) == 0,
                "non-canonical trailing bits in base64url payload"
            );
            out.push((v0 << 2) | (v1 >> 4));
        }
        [c0, c1, c2] => {
            let v0 = base64url_val(*c0).context("invalid base64url character")?;
            let v1 = base64url_val(*c1).context("invalid base64url character")?;
            let v2 = base64url_val(*c2).context("invalid base64url character")?;
            ensure!(
                (v2 & 0x03) == 0,
                "non-canonical trailing bits in base64url payload"
            );
            out.push((v0 << 2) | (v1 >> 4));
            out.push(((v1 & 0x0f) << 4) | (v2 >> 2));
        }
        _ => unreachable!(),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_offer() -> AssistOffer {
        AssistOffer {
            version: ASSIST_PROTOCOL_VERSION.into(),
            hub_id: "hub-01".into(),
            hub_name: "Mac Studio".into(),
            hub_pin: "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                .into(),
            next_pin: None,
            local_key: None,
            next_local_key: None,
            enroll_token:
                "qenroll_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            relay_addr: Some("relay.example.com:7445".into()),
            tunnel_token: Some("tun_secret_token".into()),
            direct_addrs: vec!["192.168.1.10:7443".into()],
            sas_code: "482 917".into(),
            expires_at_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn sas_code_is_deterministic_and_formatted_with_space() {
        let s1 = compute_sas_code("sha256:abc", "nonce-1", "qenroll_xyz");
        let s2 = compute_sas_code("sha256:abc", "nonce-1", "qenroll_xyz");
        let s3 = compute_sas_code("sha256:def", "nonce-1", "qenroll_xyz");
        assert_eq!(s1, s2);
        assert_ne!(s1, s3);
        assert_eq!(s1.len(), 7);
        assert_eq!(s1.as_bytes()[3], b' ');
        assert!(s1[0..3].bytes().all(|b| b.is_ascii_digit()));
        assert!(s1[4..7].bytes().all(|b| b.is_ascii_digit()));
    }

    #[test]
    fn generate_passcode_uses_unambiguous_crockford_alphabet() -> Result<()> {
        for _ in 0..64 {
            let pass = generate_passcode()?;
            assert_eq!(pass.len(), 6);
            for b in pass.bytes() {
                assert!(PASSCODE_ALPHABET.contains(&b));
                assert!(!matches!(b, b'0' | b'O' | b'1' | b'I'));
            }
        }
        Ok(())
    }

    #[test]
    fn generate_and_normalize_assist_codes() -> Result<()> {
        for _ in 0..32 {
            let code = generate_assist_code()?;
            assert_eq!(code.len(), 11);
            assert_eq!(code.as_bytes()[3], b'-');
            assert_eq!(code.as_bytes()[7], b'-');
            assert_eq!(normalize_assist_code(&code).as_deref(), Some(code.as_str()));
        }
        assert_eq!(
            normalize_assist_code("482917305").as_deref(),
            Some("482-917-305")
        );
        assert_eq!(
            normalize_assist_code("  QIAO-482 917-305  ").as_deref(),
            Some("482-917-305")
        );
        assert_eq!(
            normalize_assist_code("qiao-482917305").as_deref(),
            Some("482-917-305")
        );
        assert_eq!(normalize_assist_code("482-917-30"), None);
        assert_eq!(normalize_assist_code("482-917-3055"), None);
        assert_eq!(normalize_assist_code("482-917-30A"), None);
        assert_eq!(normalize_assist_code("QIAO-D1-abc"), None);
        Ok(())
    }

    #[test]
    fn passcode_verifier_is_case_and_format_insensitive() {
        let v1 = assist_passcode_verifier("482-917-305", "K7M4P9");
        let v2 = assist_passcode_verifier("QIAO-482917305", " k7m4p9 ");
        let v3 = assist_passcode_verifier("482 917 305", "k7m-4p9");
        let v_wrong_pass = assist_passcode_verifier("482-917-305", "K7M4P8");
        let v_wrong_code = assist_passcode_verifier("482-917-306", "K7M4P9");
        assert_eq!(v1.len(), 64);
        assert_eq!(v1, v2);
        assert_eq!(v1, v3);
        assert_ne!(v1, v_wrong_pass);
        assert_ne!(v1, v_wrong_code);
    }

    #[test]
    fn signed_assist_offer_detects_tampering_and_survives_json_roundtrip() -> Result<()> {
        let offer = sample_offer();
        let signed = sign_assist_offer("K7M4P9", &offer)?;
        assert!(verify_assist_offer("K7M4P9", &signed)?);
        assert!(verify_assist_offer(" k7m4p9 ", &signed)?);
        assert!(!verify_assist_offer("WRONG9", &signed)?);

        // Wire round-trip via JSON must keep verification passing.
        let wire = serde_json::to_string(&signed)?;
        let decoded: SignedAssistOffer = serde_json::from_str(&wire)?;
        assert!(verify_assist_offer("K7M4P9", &decoded)?);

        // Relay attempting to swap hub_pin must fail verification.
        let mut tampered = decoded.clone();
        tampered.offer.hub_pin =
            "sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff".into();
        assert!(!verify_assist_offer("K7M4P9", &tampered)?);

        // Swapping relay_addr or enroll_token must also fail.
        let mut tampered_relay = decoded;
        tampered_relay.offer.relay_addr = Some("evil.example.com:7445".into());
        assert!(!verify_assist_offer("K7M4P9", &tampered_relay)?);
        Ok(())
    }

    #[test]
    fn direct_assist_code_encodes_and_decodes_cleanly() -> Result<()> {
        let payload = DirectAssistPayload {
            addr: "100.64.12.34:49152".into(),
            device_id: "dev-win-01".into(),
            nonce: "nonce-99aabbcc".into(),
            passcode: "K7M4P9".into(),
        };
        let encoded = encode_direct_assist_code(&payload)?;
        assert!(encoded.starts_with("QIAO-D1-"));
        assert!(!encoded.contains('='));
        assert!(!encoded.contains('+'));
        assert!(!encoded.contains('/'));

        let decoded = decode_direct_assist_code(&encoded)?;
        assert_eq!(decoded, payload);

        // Lowercase prefix is tolerated while preserving case-sensitive base64url body.
        let lower_prefix = format!("qiao-d1-{}", &encoded["QIAO-D1-".len()..]);
        assert_eq!(decode_direct_assist_code(&lower_prefix)?, payload);

        assert!(decode_direct_assist_code("QIAO-D1-!!!").is_err());
        assert!(decode_direct_assist_code("QIAO-482917305-K7M4P9").is_err());
        Ok(())
    }

    #[test]
    fn base64url_matches_rfc4648_vectors_and_all_remainder_lengths() -> Result<()> {
        let vectors: &[(&[u8], &str)] = &[
            (b"", ""),
            (b"f", "Zg"),
            (b"fo", "Zm8"),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg"),
            (b"fooba", "Zm9vYmE"),
            (b"foobar", "Zm9vYmFy"),
            (&[0xfb, 0xff, 0xfe], "-__-"),
        ];
        for (raw, expected) in vectors {
            assert_eq!(base64url_encode(raw), *expected);
            assert_eq!(base64url_decode(expected)?, *raw);
        }
        // Reject non-canonical trailing bits and invalid length mod 4 == 1.
        assert!(base64url_decode("A").is_err());
        assert!(base64url_decode("Zh").is_err());
        assert!(base64url_decode("Zm9").is_err());
        Ok(())
    }

    #[test]
    fn parse_assist_input_handles_all_relay_and_direct_formats() -> Result<()> {
        let direct = DirectAssistPayload {
            addr: "10.0.0.8:55123".into(),
            device_id: "win-box".into(),
            nonce: "abcdef".into(),
            passcode: "X9Y8Z7".into(),
        };
        let direct_code = encode_direct_assist_code(&direct)?;
        assert_eq!(
            parse_assist_input(&direct_code, None)?,
            ParsedAssistInput::Direct(direct)
        );

        let expected_with_pass = ParsedAssistInput::Relay {
            code: "482-917-305".into(),
            passcode: Some("K7M4P9".into()),
        };
        for raw in [
            "QIAO-482917305-K7M4P9",
            "qiao-482-917-305-k7m4p9",
            "482-917-305 K7M4P9",
            "482-917-305/K7M4P9",
            "482917305 K7M4P9",
            "482 917 305 k7m-4p9",
        ] {
            assert_eq!(
                parse_assist_input(raw, None)?,
                expected_with_pass,
                "failed to parse {raw:?}"
            );
        }

        assert_eq!(
            parse_assist_input("482-917-305", Some(" k7m-4p9 "))?,
            expected_with_pass
        );
        assert_eq!(
            parse_assist_input("482-917-305", None)?,
            ParsedAssistInput::Relay {
                code: "482-917-305".into(),
                passcode: None,
            }
        );
        // Matching inline + separate passcode is accepted; conflicting passcodes fail.
        assert_eq!(
            parse_assist_input("482-917-305 K7M4P9", Some("k7m4p9"))?,
            expected_with_pass
        );
        assert!(parse_assist_input("482-917-305 K7M4P9", Some("ZZZZZZ")).is_err());
        // Missing separator after 9 digits fails.
        assert!(parse_assist_input("482917305K7M4P9", None).is_err());
        assert!(parse_assist_input("", None).is_err());
        Ok(())
    }

    #[test]
    fn lan_wire_types_roundtrip_json() -> Result<()> {
        let probe = LanProbe {
            version: LAN_PROTOCOL_VERSION.into(),
            probe_id: "probe-1".into(),
            hub_name: Some("Studio".into()),
            hub_pin: Some("sha256:abc".into()),
        };
        assert_eq!(
            serde_json::from_str::<LanProbe>(&serde_json::to_string(&probe)?)?,
            probe
        );

        let beacon = LanBeacon {
            version: LAN_PROTOCOL_VERSION.into(),
            device_id: "dev-1".into(),
            name: "WinPC".into(),
            os: WorkerOs::Windows,
            arch: WorkerArch::X86_64,
            tools: vec!["codex".into(), "claude".into()],
            labels: vec!["msvc".into()],
            max_concurrency: 4,
            offer_port: 49200,
            nonce: "nonce-123".into(),
            already_paired: false,
            paired_hub_pin: None,
            timestamp_ms: 1_700_000_000_000,
        };
        let beacon_json = serde_json::to_string(&beacon)?;
        assert!(beacon_json.contains("\"os\":\"windows\""));
        assert!(beacon_json.contains("\"arch\":\"x86_64\""));
        assert_eq!(serde_json::from_str::<LanBeacon>(&beacon_json)?, beacon);

        let peer = DiscoveredLanPeer {
            device_id: "dev-1".into(),
            name: "WinPC".into(),
            os: WorkerOs::Windows,
            arch: WorkerArch::X86_64,
            ip: "192.168.1.42".into(),
            offer_port: 49200,
            tools: vec!["codex".into()],
            labels: vec!["gpu".into()],
            max_concurrency: 4,
            already_paired: true,
            paired_this_hub: false,
            nonce: "nonce-123".into(),
        };
        assert_eq!(
            serde_json::from_str::<DiscoveredLanPeer>(&serde_json::to_string(&peer)?)?,
            peer
        );
        Ok(())
    }
}

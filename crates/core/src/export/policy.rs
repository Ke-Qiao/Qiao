use anyhow::{Context, Result, bail, ensure};
use rusqlite::Connection;

const DEFAULT_MAX_BLOB: usize = 2 * 1024 * 1024;

/// v1 recognizes the named scrubbers in its allowlist. Secret assignments are
/// a v1 baseline, including on existing v5 policy rows that predate that name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportPolicy {
    pub max_blob_bytes: usize,
    globs: Vec<Glob>,
    pub(super) sharing: bool,
    pub(super) pem: bool,
    pub(super) bearer: bool,
    pub(super) api_keys: bool,
    pub(super) service_tokens: bool,
}

impl ExportPolicy {
    /// Parse the supported TOML subset, rejecting unsupported syntax or rules.
    /// Neither the operator's HOME nor a mutable policy file is consulted on replay.
    pub fn parse(scrubber_version: i64, body: &str) -> Result<Self> {
        ensure!(scrubber_version == 1, "unsupported scrubber_version");
        ensure!(body.len() <= 256 * 1024, "export policy exceeds 256 KiB");
        ensure!(
            !body
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t')),
            "control character in export policy"
        );
        let mut p = Parser { s: body, i: 0 };
        let (mut version, mut globs, mut patterns, mut max) = (None, None, None, None);
        p.layout();
        while p.i != body.len() {
            let key = p.word();
            p.horizontal();
            p.eat(b'=')?;
            p.horizontal();
            match key {
                "version" if version.is_none() => version = Some(p.integer()?),
                "deny_globs" if globs.is_none() => {
                    globs = Some(
                        p.strings()?
                            .into_iter()
                            .map(Glob::parse)
                            .collect::<Result<Vec<_>>>()?,
                    )
                }
                "redact_patterns" if patterns.is_none() => patterns = Some(p.strings()?),
                "max_blob_bytes" if max.is_none() => max = Some(p.integer()?),
                "version" | "deny_globs" | "redact_patterns" | "max_blob_bytes" => {
                    bail!("duplicate export policy field")
                }
                _ => bail!("unknown export policy field or invalid TOML"),
            }
            p.horizontal();
            p.comment();
            ensure!(
                p.i == body.len() || p.newline(),
                "expected end of export policy statement"
            );
            p.layout();
        }
        ensure!(
            version == Some(1),
            "missing or unsupported export policy version"
        );
        let mut policy = Self {
            sharing: false,
            max_blob_bytes: max.unwrap_or(DEFAULT_MAX_BLOB),
            globs: globs.context("missing deny_globs")?,
            pem: false,
            bearer: false,
            api_keys: false,
            service_tokens: false,
        };
        for rule in patterns.context("missing redact_patterns")? {
            match rule.as_str() {
                "private_key_pem" => policy.pem = true,
                "bearer_token" => policy.bearer = true,
                "api_key_prefix" => policy.api_keys = true,
                "qiao_service_token" => policy.service_tokens = true,
                "secret_assignment" => (), // always enabled in v1
                _ => bail!("unknown export redaction pattern"),
            }
        }
        Ok(policy)
    }

    pub(super) fn stored(version: i64, body: &str, digest: &str) -> Result<Self> {
        ensure!(
            crate::crypto::sha256_hex(body.as_bytes()) == digest,
            "stored export policy digest mismatch"
        );
        Self::parse(version, body)
    }

    pub fn load(conn: &Connection, policy_id: i64) -> Result<Self> {
        let (version, body, digest): (i64, String, String) = conn.query_row(
            "SELECT scrubber_version, policy_toml, policy_digest FROM qiao_export_policies WHERE policy_id=?1",
            [policy_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        Self::stored(version, &body, &digest)
    }

    /// Portable text always uses the full credential scrubber. A run may
    /// further restrict paths and sizes, including when its own policy is looser.
    pub fn for_sharing(run: Option<Self>) -> Result<Self> {
        use crate::state_machine::{DEFAULT_EXPORT_POLICY_TOML, SCRUBBER_VERSION};
        let mut policy = Self::parse(SCRUBBER_VERSION, DEFAULT_EXPORT_POLICY_TOML)?;
        policy.sharing = true;
        if let Some(run) = run {
            policy.globs.extend(run.globs);
            policy.max_blob_bytes = policy.max_blob_bytes.min(run.max_blob_bytes);
        }
        Ok(policy)
    }

    /// An unaddressable path is denied. Bare patterns match a component at any
    /// depth; a slash anchors a pattern to the tree root. Denying a directory
    /// denies its descendants. ASCII case folding is conservative for macOS.
    pub fn denied(&self, path: &str) -> bool {
        let Ok(path) = normalize_path(path) else {
            return true;
        };
        let parts: Vec<_> = path.split('/').collect();
        self.globs.iter().any(|g| g.matches(&parts))
    }
}

impl crate::Inbox {
    pub fn sharing_policy(&self) -> Result<ExportPolicy> {
        let policy = if crate::inbox::has_table(&self.conn, "qiao_export_policies")? {
            self.conn
                .query_row(
                    "SELECT MAX(policy_id) FROM qiao_export_policies",
                    [],
                    |row| row.get::<_, Option<i64>>(0),
                )?
                .map(|id| ExportPolicy::load(&self.conn, id))
                .transpose()?
        } else {
            None
        };
        ExportPolicy::for_sharing(policy)
    }

    /// Return the run's frozen export policy together with its SHA-256 digest.
    pub fn active_export_policy(&self) -> Result<(ExportPolicy, String)> {
        use crate::state_machine::{DEFAULT_EXPORT_POLICY_TOML, SCRUBBER_VERSION};
        if crate::inbox::has_table(&self.conn, "qiao_export_policies")? {
            let row: Option<(i64, String, String)> = rusqlite::OptionalExtension::optional(
                self.conn.query_row(
                    "SELECT scrubber_version, policy_toml, policy_digest
                     FROM qiao_export_policies
                     ORDER BY policy_id DESC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                ),
            )?;
            if let Some((version, body, digest)) = row {
                let policy = ExportPolicy::stored(version, &body, &digest)?;
                return Ok((policy, digest));
            }
        }
        let digest = crate::crypto::sha256_hex(DEFAULT_EXPORT_POLICY_TOML.as_bytes());
        let policy = ExportPolicy::parse(SCRUBBER_VERSION, DEFAULT_EXPORT_POLICY_TOML)?;
        Ok((policy, digest))
    }
}

/// Portable repository-relative spelling. Do not resolve `..` (or symlinks).
/// Reject alternate separators, drive/stream paths, Git administrative names
/// and control characters instead of translating an ambiguous filename.
pub fn normalize_path(path: &str) -> Result<String> {
    ensure!(
        !path.is_empty()
            && !path.starts_with('/')
            && !path.contains(['\\', ':'])
            && !path.chars().any(char::is_control),
        "invalid export path"
    );
    let mut parts = Vec::new();
    for p in path.split('/') {
        if p.is_empty() || p == "." {
            continue;
        }
        let portable = p.trim_end_matches([' ', '.']);
        // Git also rejects HFS-ignorable characters in .git aliases. Fail closed
        // for these unusual components rather than making a platform-specific edit.
        ensure!(p != ".." && p == portable && !p.eq_ignore_ascii_case(".git")
            && !p.eq_ignore_ascii_case("git~1") && !p.chars().any(|c| matches!(c,
                '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}')),
            "invalid export path component");
        parts.push(p);
    }
    ensure!(!parts.is_empty(), "empty export path");
    Ok(parts.join("/"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glob(Vec<Vec<char>>);

impl Glob {
    pub fn parse(s: String) -> Result<Self> {
        ensure!(
            !s.is_empty()
                && s.len() <= 1024
                && !s.chars().any(char::is_control)
                && !s.contains(['[', ']', '{', '}', '\\', ':'])
                && s.split('/')
                    .all(|p| !matches!(p, "" | "." | "..") && (p == "**" || !p.contains("**"))),
            "invalid/unsupported deny_glob (use literal characters, *, ?, or a ** component)"
        );
        Ok(Self(s.split('/').map(|s| s.chars().collect()).collect()))
    }
    fn matches(&self, path: &[&str]) -> bool {
        if self.0.len() == 1 {
            return path.iter().any(|p| component(&self.0[0], p));
        }
        self.matches_rooted(path)
    }

    pub fn matches_rooted(&self, path: &[&str]) -> bool {
        // dp[k] means the first k path components matched the pattern so far.
        // ** consumes zero or more whole components; there is no recursive backtracking.
        let mut dp = vec![false; path.len() + 1];
        dp[0] = true;
        for pat in &self.0 {
            if pat.as_slice() == ['*', '*'] {
                for k in 1..dp.len() {
                    dp[k] |= dp[k - 1];
                }
            } else {
                for k in (1..dp.len()).rev() {
                    dp[k] = dp[k - 1] && component(pat, path[k - 1]);
                }
                dp[0] = false;
            }
        }
        dp[1..].contains(&true)
    }
}

fn component(pat: &[char], input: &str) -> bool {
    let input: Vec<_> = input.chars().collect();
    let (mut p, mut i) = (0, 0);
    let mut star = None;
    while i < input.len() {
        if pat.get(p) == Some(&'*') {
            star = Some((p + 1, i));
            p += 1;
        } else if pat
            .get(p)
            .is_some_and(|c| *c == '?' || c.eq_ignore_ascii_case(&input[i]))
        {
            p += 1;
            i += 1;
        } else if let Some((resume, start)) = star {
            i = start + 1;
            p = resume;
            star = Some((resume, i));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|c| *c == '*')
}

// Deliberately a subset, not a permissive key/value splitter. Comments,
// multi-line arrays, trailing commas, basic and literal single-line strings.
struct Parser<'a> {
    s: &'a str,
    i: usize,
}
impl<'a> Parser<'a> {
    fn byte(&self) -> Option<u8> {
        self.s.as_bytes().get(self.i).copied()
    }
    fn eat(&mut self, byte: u8) -> Result<()> {
        ensure!(self.byte() == Some(byte), "invalid export policy TOML");
        self.i += 1;
        Ok(())
    }
    fn horizontal(&mut self) {
        while matches!(self.byte(), Some(b' ' | b'\t')) {
            self.i += 1;
        }
    }
    fn newline(&mut self) -> bool {
        if self.s.as_bytes()[self.i..].starts_with(b"\r\n") {
            self.i += 2;
            true
        } else if self.byte() == Some(b'\n') {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn comment(&mut self) {
        if self.byte() == Some(b'#') {
            self.i += self.s.as_bytes()[self.i..]
                .iter()
                .position(|b| matches!(b, b'\r' | b'\n'))
                .unwrap_or(self.s.len() - self.i);
        }
    }
    fn layout(&mut self) {
        loop {
            self.horizontal();
            self.comment();
            if !self.newline() {
                break;
            }
        }
    }
    fn word(&mut self) -> &'a str {
        let start = self.i;
        while self
            .byte()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            self.i += 1;
        }
        &self.s[start..self.i]
    }
    fn integer(&mut self) -> Result<usize> {
        let start = self.i;
        while self.byte().is_some_and(|b| b.is_ascii_digit()) {
            self.i += 1;
        }
        let n = &self.s[start..self.i];
        ensure!(
            !n.is_empty() && (!n.starts_with('0') || n.len() == 1),
            "invalid unsigned policy integer"
        );
        Ok(n.parse()?)
    }
    fn strings(&mut self) -> Result<Vec<String>> {
        self.eat(b'[')?;
        self.layout();
        let mut values = Vec::new();
        while self.byte() != Some(b']') {
            ensure!(values.len() < 512, "too many export policy rules");
            values.push(self.string()?);
            self.layout();
            if self.byte() == Some(b']') {
                break;
            }
            self.eat(b',')?;
            self.layout();
        }
        self.eat(b']')?;
        Ok(values)
    }
    fn string(&mut self) -> Result<String> {
        let quote = self
            .byte()
            .context("expected quoted export policy string")?;
        ensure!(
            matches!(quote, b'\'' | b'"'),
            "expected quoted export policy string"
        );
        self.i += 1;
        let mut s = String::new();
        loop {
            let c = self.s[self.i..]
                .chars()
                .next()
                .context("unterminated export policy string")?;
            self.i += c.len_utf8();
            if c == char::from(quote) {
                return Ok(s);
            }
            ensure!(
                c == '\t' || !c.is_control(),
                "control character in export policy string"
            );
            if c != '\\' || quote == b'\'' {
                s.push(c);
                continue;
            }
            let b = self.byte().context("invalid export policy escape")?;
            self.i += 1;
            match b {
                b'"' | b'\\' => s.push(char::from(b)),
                b'b' => s.push('\x08'),
                b't' => s.push('\t'),
                b'n' => s.push('\n'),
                b'f' => s.push('\x0c'),
                b'r' => s.push('\r'),
                b'u' | b'U' => {
                    let width = if b == b'u' { 4 } else { 8 };
                    let digits = self
                        .s
                        .as_bytes()
                        .get(self.i..self.i + width)
                        .context("invalid unicode escape")?;
                    ensure!(
                        digits.iter().all(u8::is_ascii_hexdigit),
                        "invalid unicode escape"
                    );
                    let cp = u32::from_str_radix(std::str::from_utf8(digits)?, 16)?;
                    s.push(char::from_u32(cp).context("invalid unicode scalar")?);
                    self.i += width;
                }
                _ => bail!("unsupported export policy string escape"),
            }
        }
    }
}

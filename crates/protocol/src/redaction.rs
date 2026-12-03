//! Shared redaction for frozen exports and bounded execution diagnostics.
use std::borrow::Cow;

const PEM: &str = "[REDACTED:private_key_pem]";
const ASSIGN: &str = "[REDACTED:secret_assignment]";

#[derive(Clone, Copy)]
pub struct SecretPatterns {
    pub pem: bool,
    pub bearer: bool,
    pub api_keys: bool,
    pub service_tokens: bool,
}

impl SecretPatterns {
    pub const ALL: Self = Self {
        pem: true,
        bearer: true,
        api_keys: true,
        service_tokens: true,
    };

    pub fn scrub<'a>(&self, text: &'a str) -> Cow<'a, str> {
        self.scrub_text(text, 0)
    }

    fn scrub_text<'a>(&self, text: &'a str, depth: u8) -> Cow<'a, str> {
        // Remove URL userinfo before token masks can consume the '@' delimiter.
        let mut view = mask_url_credentials(text).map_or(Cow::Borrowed(text), Cow::Owned);
        if self.pem
            && let Some(pem) = mask_pem(&view)
        {
            view = Cow::Owned(pem);
        }
        if let Some(encoded) = mask_encoded_strings(self, &view, depth) {
            view = Cow::Owned(encoded);
        }
        // Parse quoted values before replacing their embedded token prefixes:
        // replacing a backslash immediately before an escaped quote could otherwise
        // create a false end-of-value and expose the suffix of the same secret.
        if let Some(values) = mask_assignments(&view) {
            view = Cow::Owned(values);
        }
        if let Some(tokens) = mask_tokens(self, &view) {
            view = Cow::Owned(tokens);
        }
        view
    }
}

// A JSON log field can itself hold serialized JSON or a quoted shell fragment.
// Scrub decoded escaped literals and encode only the strings that changed. Never
// reserialize the containing file: its line coordinates and untouched bytes matter.
fn mask_encoded_strings(policy: &SecretPatterns, raw: &str, depth: u8) -> Option<String> {
    if !raw.contains('\\') || !raw.contains('"') {
        return None;
    }
    let mut out = Mask::default();
    let mut offset = 0;
    for line in raw.split_inclusive('\n') {
        let b = line.as_bytes();
        let mut i = 0;
        while let Some(relative) = b[i..].iter().position(|&c| c == b'"') {
            let start = i + relative;
            if escaped(b, start) {
                i = start + 1;
                continue;
            }
            let end = quote_end(b, start);
            if end == b.len() {
                break;
            }
            let literal = &line[start..=end];
            if literal.contains('\\')
                && let Ok(decoded) = serde_json::from_str::<String>(literal)
            {
                let inner = if depth >= 4 {
                    Cow::Owned("[REDACTED:encoded_value]".into())
                } else {
                    policy.scrub_text(&decoded, depth + 1)
                };
                if let Cow::Owned(clean) = inner {
                    let quoted =
                        serde_json::to_string(&clean).expect("a Rust string is valid JSON data");
                    out.span(raw, offset + start, offset + end + 1, &quoted);
                }
            }
            i = end + 1;
        }
        offset += line.len();
    }
    out.finish(raw)
}

// Each replacement starts/ends on an ASCII delimiter or a UTF-8 boundary.
// The unchanged prefix is copied once per pass, not once per occurrence.
#[derive(Default)]
struct Mask {
    buf: String,
    cursor: usize,
    touched: bool,
}
impl Mask {
    fn span(&mut self, raw: &str, start: usize, end: usize, marker: &str) {
        self.touched = true;
        self.buf.push_str(&raw[self.cursor..start]);
        let removed = &raw[start..end];
        if removed.is_empty() {
            self.buf.push_str(marker);
        }
        for line in removed.split_inclusive('\n') {
            // A key-valued multiline PEM still has a private-key marker on its interior lines.
            self.buf
                .push_str(if marker == ASSIGN && line.contains(PEM) {
                    PEM
                } else {
                    marker
                });
            if line.ends_with("\r\n") {
                self.buf.push_str("\r\n");
            } else if line.ends_with('\n') {
                self.buf.push('\n');
            }
        }
        self.cursor = end;
    }
    fn finish(mut self, raw: &str) -> Option<String> {
        if !self.touched {
            return None;
        }
        self.buf.push_str(&raw[self.cursor..]);
        Some(self.buf)
    }
}

fn mask_pem(raw: &str) -> Option<String> {
    const BEGIN: &str = "-----BEGIN ";
    let mut out = Mask::default();
    let mut scan = 0;
    while let Some(off) = raw[scan..].find(BEGIN) {
        let start = scan + off;
        let label_at = start + BEGIN.len();
        let n = raw.as_bytes()[label_at..]
            .iter()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || **b == b' ')
            .count();
        let label = &raw[label_at..label_at + n];
        let rest = &raw[label_at + n..];
        if !label.ends_with("PRIVATE KEY") || !rest.starts_with("-----") {
            scan = label_at;
            continue;
        }
        let body_at = label_at + n + 5;
        let end_tag = format!("-----END {label}-----");
        let end = raw[body_at..]
            .find(&end_tag)
            .map_or(raw.len(), |off| body_at + off + end_tag.len());
        out.span(raw, start, end, PEM);
        scan = end;
    }
    out.finish(raw)
}

fn token_end(b: &[u8], mut i: usize) -> usize {
    // Do not assume a minimum token length or split on internal punctuation
    // (GitHub fine-grained PATs, JWTs, padded base64, etc.).
    while i < b.len()
        && !b[i].is_ascii_whitespace()
        && !matches!(
            b[i],
            b'\0'
                | b'"'
                | b'\''
                | b'`'
                | b','
                | b';'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b'('
                | b')'
                | b'<'
                | b'>'
        )
    {
        i += 1;
    }
    i
}

fn mask_tokens(p: &SecretPatterns, raw: &str) -> Option<String> {
    let b = raw.as_bytes();
    let mut i = 0;
    let mut out = Mask::default();
    while i < b.len() {
        let s = &b[i..];
        let mut hit = None;
        if p.bearer
            && s.get(..6)
                .is_some_and(|v| v.eq_ignore_ascii_case(b"bearer"))
            && matches!(s.get(6), Some(b' ' | b'\t'))
        {
            let mut start = i + 6;
            while matches!(b.get(start), Some(b' ' | b'\t')) {
                start += 1;
            }
            let end = token_end(b, start);
            if end > start {
                hit = Some((start, end, "[REDACTED:bearer_token]"));
            }
        } else if p.service_tokens
            && s.starts_with(b"qsvc_")
            && s.get(5).is_some_and(u8::is_ascii_hexdigit)
        {
            hit = Some((i, token_end(b, i + 5), "[REDACTED:qiao_service_token]"));
        } else if p.service_tokens
            && let Some(tail) = s.strip_prefix(b"qnode_").or_else(|| s.strip_prefix(b"qenroll_"))
            && tail.get(..64).is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
        {
            hit = Some((i, token_end(b, i), "[REDACTED:qiao_service_token]"));
        } else if p.api_keys {
            let prefix = match *s.first().unwrap() {
                b's' if s.starts_with(b"sk-") => 3,
                b'g' if s.starts_with(b"ghp_") || s.starts_with(b"gho_") => 4,
                b'g' if s.starts_with(b"github_pat_") => 11,
                b'x' if s.starts_with(b"xoxb-") => 5,
                b'A' if s.starts_with(b"AKIA")
                    && s.get(4..20).is_some_and(|v| {
                        v.iter()
                            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
                    }) =>
                {
                    4
                }
                _ => 0,
            };
            if prefix != 0 {
                let end = token_end(b, i + prefix);
                if end > i + prefix {
                    hit = Some((i, end, "[REDACTED:api_key_prefix]"));
                }
            }
        }
        if let Some((start, end, marker)) = hit {
            out.span(raw, start, end, marker);
            i = end;
        } else {
            i += 1;
        }
    }
    out.finish(raw)
}

fn secret_name(s: &str) -> bool {
    if s.eq_ignore_ascii_case("local_key") || s.eq_ignore_ascii_case("next_local_key") || s.eq_ignore_ascii_case("loopback_seed") {
        return true;
    }
    let key = s.as_bytes();
    [b"API_KEY".as_slice(), b"SECRET", b"TOKEN", b"PASSWORD"]
        .iter()
        .any(|suffix| {
            let Some(n) = key.len().checked_sub(suffix.len()) else {
                return false;
            };
            (n == 0 || key[n - 1] == b'_') && key[n..].eq_ignore_ascii_case(suffix)
        })
}
fn escaped(b: &[u8], at: usize) -> bool {
    b[..at].iter().rev().take_while(|&&x| x == b'\\').count() % 2 != 0
}
fn key_at(raw: &str, sep: usize) -> bool {
    let b = raw.as_bytes();
    let mut end = sep;
    while end > 0 && b[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    if end == 0 {
        return false;
    }
    let quote = b[end - 1];
    if matches!(quote, b'"' | b'\'') {
        if escaped(b, end - 1) {
            return false;
        }
        let mut start = end - 1;
        while start > 0 {
            start -= 1;
            if matches!(b[start], b'\r' | b'\n') {
                break;
            }
            if b[start] != quote || escaped(b, start) {
                continue;
            }
            let body = &raw[start + 1..end - 1];
            if secret_name(body) {
                return true;
            }
            return quote == b'"'
                && body.contains('\\')
                && serde_json::from_str::<String>(&raw[start..end]).is_ok_and(|s| secret_name(&s));
        }
        return false;
    }
    if b[sep] != b'=' {
        return false;
    }
    let mut start = end;
    while start > 0 && (b[start - 1].is_ascii_alphanumeric() || b[start - 1] == b'_') {
        start -= 1;
    }
    secret_name(&raw[start..end])
}

// Return the closing quote (or EOF on an incomplete literal). Escaped quotes
// and backslashes are never mistaken for a field boundary.
fn quote_end(b: &[u8], at: usize) -> usize {
    let q = b[at];
    let mut i = at + 1;
    while i < b.len() {
        if b[i] == q {
            return i;
        }
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 2;
        } else {
            i += 1;
        }
    }
    b.len()
}
fn json_end(b: &[u8], start: usize) -> usize {
    if !matches!(b.get(start), Some(b'[' | b'{')) {
        let mut i = start;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b',' | b'}' | b']') {
            i += 1;
        }
        return i;
    }
    let mut depth = 0usize;
    let mut i = start;
    while i < b.len() {
        match b[i] {
            b'"' => {
                let end = quote_end(b, i);
                if end == b.len() {
                    return end;
                }
                i = end;
            }
            b'[' | b'{' => depth += 1,
            b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => (),
        }
        i += 1;
    }
    b.len()
}
fn env_end(b: &[u8], start: usize) -> usize {
    // Dotenv permits spaces/punctuation in unquoted values. Hide the rest of the
    // logical value, preserving the next recognizable assignment on the same line.
    let mut i = start;
    while i < b.len() {
        match b[i] {
            b'\\' if b.get(i + 1) == Some(&b'\n') => {
                i += 2;
            }
            b'\\' if b.get(i + 1..i + 3) == Some(b"\r\n") => {
                i += 3;
            }
            b'\r' | b'\n' => break,
            b' ' | b'\t' => {
                let space = i;
                while matches!(b.get(i), Some(b' ' | b'\t')) {
                    i += 1;
                }
                let mut j = i;
                while b
                    .get(j)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
                {
                    j += 1;
                }
                if j > i && b.get(j) == Some(&b'=') {
                    return space;
                }
            }
            _ => i += 1,
        }
    }
    i
}
fn mask_assignments(raw: &str) -> Option<String> {
    let b = raw.as_bytes();
    let mut out = Mask::default();
    let mut i = 0;
    while i < b.len() {
        if !matches!(b[i], b'=' | b':') || !key_at(raw, i) {
            i += 1;
            continue;
        }
        let json = b[i] == b':';
        let mut start = i + 1;
        while b.get(start).is_some_and(|c| {
            if json {
                c.is_ascii_whitespace()
            } else {
                matches!(c, b' ' | b'\t')
            }
        }) {
            start += 1;
        }
        if matches!(b.get(start), Some(b'"' | b'\'')) {
            let end = quote_end(b, start);
            out.span(raw, start + 1, end, ASSIGN);
            i = if end < b.len() { end + 1 } else { end };
        } else {
            let end = if json {
                json_end(b, start)
            } else {
                env_end(b, start)
            };
            out.span(
                raw,
                start,
                end,
                if json {
                    "\"[REDACTED:secret_assignment]\""
                } else {
                    ASSIGN
                },
            );
            i = end;
        }
    }
    out.finish(raw)
}

// Qiao-issued service credentials and 64-hex worker receipts
// are never shareable, even under a custom export policy. Legacy receipts have no prefix,
// so an ambiguous full 64-hex digest in free text is conservatively treated as a credential.
pub fn redact_receipts(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut copied, mut i) = (0, 0);
    while i < bytes.len() {
        let service =
            bytes[i..].starts_with(b"qsvc_") && bytes.get(i + 5).is_some_and(u8::is_ascii_hexdigit);
        if !service && !bytes[i].is_ascii_hexdigit() {
            i += 1;
            continue;
        }
        let start = i;
        if service {
            i += 5;
        }
        let hex_start = i;
        while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
            i += 1;
        }
        if service || i - hex_start >= 64 {
            out.push_str(&text[copied..start]);
            out.push_str(if service {
                "[REDACTED:qiao_service_token]"
            } else {
                "[REDACTED:qiao_claim_token]"
            });
            copied = i;
        }
    }
    out.push_str(&text[copied..]);
    out
}

fn mask_url_credentials(raw: &str) -> Option<String> {
    if !raw.contains('@') {
        return None;
    }
    let delimiter =
        |c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '<' | '>' | '\\' | '`');
    let mut out = Mask::default();
    let mut start = 0;
    for part in raw.split_inclusive(delimiter) {
        if let Some(at) = part.rfind('@') {
            let userinfo = &part[..at];
            // Some network clients print the authenticated authority without the scheme.
            let bare = userinfo.split_once(':').is_some_and(|(user, _)| {
                !user.is_empty()
                    && user
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '%'))
            });
            if raw[..start].ends_with("://") || bare {
                out.span(raw, start, start + at, "[REDACTED:url_credentials]");
            }
        }
        start += part.len();
    }
    out.finish(raw)
}

// CLIs also print HTTP headers and credential flags that are not dotenv or JSON.
fn mask_diagnostic_fields(raw: &str) -> Option<String> {
    let b = raw.as_bytes();
    let mut mask = Mask::default();
    let mut i = 0;
    while i < b.len() {
        if !matches!(b[i], b':' | b'=' | b' ' | b'\t') {
            i += 1;
            continue;
        }
        let separator = b[i];
        let mut key_end = i;
        if separator == b':' {
            while key_end > 0 && matches!(b[key_end - 1], b' ' | b'\t') {
                key_end -= 1;
            }
        }
        let quoted_key = key_end > 0 && matches!(b[key_end - 1], b'"' | b'\'');
        if quoted_key {
            key_end -= 1;
        }
        let start = b[..key_end]
            .iter()
            .rposition(|v| !v.is_ascii_alphanumeric() && !matches!(v, b'-' | b'_'))
            .map_or(0, |p| p + 1);
        i += 1;
        if start == key_end || key_end - start > 80 {
            continue;
        }
        let key = &raw[start..key_end];
        let flag = key.starts_with("--");
        if separator.is_ascii_whitespace() && !flag {
            continue;
        }
        let key = key
            .trim_start_matches('-')
            .replace('-', "_")
            .to_ascii_uppercase();
        if !secret_name(&key)
            && !matches!(
                key.as_str(),
                "AUTHORIZATION"
                    | "PROXY_AUTHORIZATION"
                    | "COOKIE"
                    | "SET_COOKIE"
                    | "PRIVATE_KEY"
                    | "AWS_SECRET_ACCESS_KEY"
                    | "APIKEY"
            )
        {
            continue;
        }
        while b
            .get(i)
            .is_some_and(|c| matches!(c, b' ' | b'\t') || (quoted_key && c.is_ascii_whitespace()))
        {
            i += 1;
        }
        // Preserve a following line of ordinary diagnostics. A quoted multiline credential
        // must be masked through its closing quote, even if that crosses a line boundary.
        let end = if matches!(b.get(i), Some(b'\'' | b'"')) {
            (quote_end(b, i) + 1).min(b.len())
        } else {
            raw[i..].find('\n').map_or(raw.len(), |p| i + p)
        };
        if i < end {
            mask.span(raw, i, end, "[REDACTED:credential]");
        }
        i = end;
    }
    mask.finish(raw)
}

/// Diagnostic views always apply every secret pattern and mask even unlabelled receipts.
pub fn scrub_diagnostic(text: &str) -> String {
    let text = text.replace(|c: char| c.is_control() && !matches!(c, '\n' | '\t'), "");
    let clean = SecretPatterns::ALL.scrub(&text);
    let clean = mask_diagnostic_fields(&clean).map_or(clean, Cow::Owned);
    redact_receipts(&clean)
}

/// Scrub the complete input before taking a UTF-8 tail. A token or PEM may begin
/// before the requested window. Control characters have no place in rendered logs.
pub fn diagnostic_tail(text: &str, byte_limit: usize) -> String {
    let clean = scrub_diagnostic(text);
    let text = clean.trim();
    text[text.ceil_char_boundary(text.len().saturating_sub(byte_limit))..].to_owned()
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn secrets_and_utf8_are_handled_before_tail_truncation() {
        let receipt = "d".repeat(64);
        let message = format!(
            "API_KEY={}\n{}\n-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\nBearer fixture-value\n{receipt}\n编译失败",
            "secret-value".repeat(300),
            "界".repeat(1800),
            "private-key-line\n".repeat(400)
        );
        let tail = diagnostic_tail(&message, 2048);
        assert!(tail.len() <= 2048 && tail.ends_with("编译失败"));
        for secret in [
            "secret-value",
            "private-key-line",
            "fixture-value",
            &receipt,
        ] {
            assert!(!tail.contains(secret));
        }
        assert!(tail.contains("[REDACTED:qiao_claim_token]"));
        for raw in [
            "Authorization: Basic hidden",
            "--api-key 'hidden value'",
            "https://me:hidden@example.org",
            "socks5h://hidden-user:sk-hidden@example.org:1080",
            "http://hidden:p'ass@example.org",
            "proxy connection failed for hidden-user:hidden@proxy.test",
            "X-API-Key: hidden",
            "AWS_SECRET_ACCESS_KEY=hidden",
            r#"{"Authorization": "Basic hidden"}"#,
            "{\"Cookie\" :\n  \"session=hidden\"}",
        ] {
            let safe = diagnostic_tail(&format!("{raw}\nfixture failed"), 200);
            assert!(
                safe.contains("fixture failed") && !safe.contains("hidden"),
                "{safe}"
            );
        }
        assert_eq!(diagnostic_tail("前缀结尾", 4), "尾");
        assert_eq!(diagnostic_tail("ascii", 0), "");
        let public = r#"{"url":"https://example.org","mail":"public@example.org"}"#;
        assert_eq!(scrub_diagnostic(public), public);
    }
}

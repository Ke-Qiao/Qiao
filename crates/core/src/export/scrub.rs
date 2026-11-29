use super::{ExportPolicy, ExportedFile};
use std::borrow::Cow;

const PEM: &str = "[REDACTED:private_key_pem]";
const ASSIGN: &str = "[REDACTED:secret_assignment]";

impl ExportPolicy {
    /// Deterministic v1 scrubber. Keeping PEM line boundaries is essential: line
    /// numbers come from the exported view, and any interior slice is still masked.
    pub fn scrub(&self, text: &str) -> ExportedFile {
        let view = self.scrub_text(text, 0);
        let redacted = matches!(view, Cow::Owned(_));
        ExportedFile {
            sanitized_text: view.into_owned(),
            redacted,
            patch_writable: !redacted,
        }
    }

    fn scrub_text<'a>(&self, text: &'a str, depth: u8) -> Cow<'a, str> {
        let mut view = Cow::Borrowed(text);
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
fn mask_encoded_strings(policy: &ExportPolicy, raw: &str, depth: u8) -> Option<String> {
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

fn mask_tokens(p: &ExportPolicy, raw: &str) -> Option<String> {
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

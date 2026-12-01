use super::{ExportPolicy, ExportedFile};
use qiao_protocol::redaction::SecretPatterns;
use std::borrow::Cow;

/// The protocol scrubber understands dotenv, CLI flags, quoted JSON and PEM.
/// Map additional credential labels used in session exports to a recognized
/// secret field before scrubbing, including multi-line object/array values.
fn credential_labels(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-');
    let mut copy = String::new();
    let (mut i, mut copied) = (0, 0);
    while i < bytes.len() {
        if !word(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && word(bytes[i]) {
            i += 1;
        }
        let label = &text[start..i];
        let tail = &text[i..];
        let after_quote = tail.trim_start_matches('\\').strip_prefix(['"', '\'']);
        let separator = after_quote.unwrap_or(tail).trim_start();
        let flag = label.starts_with("--") && tail.starts_with(char::is_whitespace);
        if !(flag || separator.starts_with([':', '='])) {
            continue;
        }
        if !ExportPolicy::credential_field(label) {
            continue;
        }
        let structured = !flag
            && separator.get(1..).is_some_and(|v| {
                v.trim_start().starts_with(['{', '[']) && !v.trim_start().starts_with("[REDACTED:")
            });
        copy.push_str(&text[copied..start]);
        copy.push_str(if flag {
            "--token"
        } else if structured && after_quote.is_none() {
            "\"QIAO_SECRET\""
        } else {
            "QIAO_SECRET"
        });
        // Treat a whole credential object as JSON even in a shell-style
        // assignment. A plain header retains unquoted syntax so the protocol
        // scrubber consumes its entire value, including spaces.
        if structured && separator.starts_with('=') {
            let sep_at = text.len() - separator.len();
            copy.push_str(&text[i..sep_at]);
            copy.push(':');
            i = sep_at + 1;
        }
        copied = i;
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    copy.push_str(&text[copied..]);
    Cow::Owned(copy)
}

impl ExportPolicy {
    pub fn credential_field(name: &str) -> bool {
        let key: String = name
            .bytes()
            .filter(u8::is_ascii_alphanumeric)
            .map(|b| b.to_ascii_lowercase() as char)
            .collect();
        key == "auth"
            || [
                "authorization",
                "cookie",
                "password",
                "passwd",
                "passphrase",
                "secret",
                "token",
                "credential",
                "credentials",
                "apikey",
                "privatekey",
                "secretkey",
                "accesskey",
                "claimreceipt",
            ]
            .iter()
            .any(|s| key.ends_with(s))
    }

    fn scrub_view<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.sharing {
            let clean = qiao_protocol::redaction::scrub_diagnostic(&credential_labels(text));
            return if clean == text {
                Cow::Borrowed(text)
            } else {
                Cow::Owned(clean)
            };
        }
        let patterns = SecretPatterns {
            pem: self.pem,
            bearer: self.bearer,
            api_keys: self.api_keys,
            service_tokens: self.service_tokens,
        };
        patterns.scrub(text)
    }

    pub(crate) fn redacts(&self, text: &str) -> bool {
        matches!(self.scrub_view(text), Cow::Owned(_))
    }

    pub fn scrub(&self, text: &str) -> ExportedFile {
        let view = self.scrub_view(text);
        let redacted = matches!(view, Cow::Owned(_));
        ExportedFile {
            sanitized_text: view.into_owned(),
            redacted,
            patch_writable: !redacted,
        }
    }
}

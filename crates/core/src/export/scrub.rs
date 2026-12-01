use super::{ExportPolicy, ExportedFile};
use qiao_protocol::redaction::SecretPatterns;
use std::borrow::Cow;

impl ExportPolicy {
    fn scrub_view<'a>(&self, text: &'a str) -> Cow<'a, str> {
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

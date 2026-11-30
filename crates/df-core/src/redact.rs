//! The redaction helper: every string that may hold agent output or secrets passes through here
//! before it reaches a log, the memory, `status.json` or the audit log.

use std::sync::OnceLock;

use regex::Regex;

pub const REDACTED: &str = "[REDACTED]";

fn patterns() -> &'static [Regex] {
    static P: OnceLock<Vec<Regex>> = OnceLock::new();
    P.get_or_init(|| {
        [
            // GitHub tokens.
            r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b",
            r"\bgithub_pat_[A-Za-z0-9_]{20,}\b",
            // Provider keys (sk-..., sk-ant-..., OpenAI project keys).
            r"\bsk-[A-Za-z0-9_\-]{16,}",
            // Google API keys and OAuth access tokens.
            r"\bAIza[0-9A-Za-z_\-]{30,}",
            r"\bya29\.[0-9A-Za-z_\-\.]{20,}",
            // AWS access key ids.
            r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
            // Slack tokens.
            r"\bxox[abposr]-[A-Za-z0-9\-]{10,}",
            // JWTs.
            r"\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
            // PEM private keys.
            r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
            // Credentials in URLs.
            r"(?i)\b(https?://)[^\s:/@]+:[^\s@/]+@",
            // key=value / key: value pairs whose name says secret.
            r#"(?i)\b(?:api[_-]?key|access[_-]?token|refresh[_-]?token|auth[_-]?token|secret|password|passwd|bearer)\b["']?\s*[:=]?\s*["']?[A-Za-z0-9_\-\./+=]{12,}"#,
        ]
        .iter()
        .map(|p| Regex::new(p).expect("static regex"))
        .collect()
    })
}

/// Replaces every token-like string in `input` with `[REDACTED]`.
pub fn redact(input: &str) -> String {
    let mut out = input.to_string();
    for (i, re) in patterns().iter().enumerate() {
        out = if i == 9 {
            // Keep the scheme of a URL with embedded credentials.
            re.replace_all(&out, format!("${{1}}{REDACTED}@"))
                .into_owned()
        } else {
            re.replace_all(&out, REDACTED).into_owned()
        };
    }
    out
}

/// Whether `input` contains anything the redaction helper would remove.
pub fn contains_secret(input: &str) -> bool {
    patterns().iter().any(|re| re.is_match(input))
}

/// Trims and validates a secret read from a file or the environment (pitfall 11):
/// surrounding whitespace and newlines are removed; inner whitespace is refused.
pub fn clean_secret(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("secret is empty".into());
    }
    if s.chars().any(char::is_whitespace) {
        return Err("secret contains whitespace inside it".into());
    }
    Ok(s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Synthetic secret-shaped strings used only by the redaction tests.
    #[test]
    fn redacts_known_token_shapes() {
        let cases = [
            "ghp_0123456789abcdefghijklmnopqrstuvwxyz",
            "github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz",
            "sk-ant-oat01-abcdefghijklmnopqrstuvwxyz",
            "AKIAABCDEFGHIJKLMNOP",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.c2lnbmF0dXJlLXZhbHVl",
            "password=hunter2hunter2hunter2",
        ];
        for c in cases {
            let out = redact(&format!("before {c} after"));
            assert!(!out.contains(c), "{c} survived: {out}");
            assert!(out.contains(REDACTED) && out.starts_with("before"));
            assert!(contains_secret(c));
        }
    }

    #[test]
    fn keeps_url_scheme_and_plain_text() {
        let out = redact("clone https://user:pa55word@github.com/x.git now");
        assert_eq!(out, "clone https://[REDACTED]@github.com/x.git now");
        assert_eq!(redact("cargo test -p df-core"), "cargo test -p df-core");
        assert!(!contains_secret(
            "acme/widgets-blue error E0425 at src/main.rs:12"
        ));
    }

    #[test]
    fn clean_secret_trims_newline_and_refuses_inner_space() {
        assert_eq!(clean_secret("abc\n").unwrap(), "abc");
        assert!(clean_secret("a b").is_err());
        assert!(clean_secret(" \n").is_err());
    }
}

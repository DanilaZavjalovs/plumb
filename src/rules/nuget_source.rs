//! Rule `nuget-source`: package sources and credentials in `nuget.config`.
//!
//! Compares the `nuget.config` in the working tree with the one at the
//! merge-base commit. Reported for each *new* package source:
//!
//! | situation                                              | severity |
//! |--------------------------------------------------------|----------|
//! | in the policy's `[nuget] allowed_sources` (the message | info     |
//! | still says when it is plain `http://`)                 |          |
//! | not in `allowed_sources` while that list is set        | error    |
//! | plain `http://` (other than localhost)                 | error    |
//! | local or network folder                                | warning  |
//! | any other new source                                   | warning  |
//!
//! A new `ClearTextPassword` is always an error, unless it is an environment
//! placeholder such as `%NUGET_PAT%`. The password itself is never copied
//! into findings, messages or the run log.
//!
//! Not covered yet: `packageSourceMapping`, removed sources, and sources that
//! are only inherited from a parent `nuget.config`.

use super::Rule;
use crate::finding::{Finding, Severity};
use crate::git::{ChangeSet, Status};
use crate::policy::Nuget;
use anyhow::Result;
use std::collections::HashSet;

const RULE: &str = "nuget-source";

#[derive(Debug)]
struct Source {
    url: String,
    line: u32,
}

#[derive(Debug)]
struct Credential {
    /// Name of the source the password belongs to (the XML element's name).
    source: String,
    line: u32,
}

#[derive(Debug, Default)]
struct Parsed {
    sources: Vec<Source>,
    credentials: Vec<Credential>,
}

fn is_nuget_config(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    p == "nuget.config" || p.ends_with("/nuget.config")
}

/// Sources are compared case-insensitively, ignoring trailing separators.
fn normalize_source(url: &str) -> String {
    url.trim().trim_end_matches(['/', '\\']).to_lowercase()
}

/// `%NAME%` is expanded by NuGet from the environment, so it holds no secret.
fn is_placeholder(value: &str) -> bool {
    value.len() >= 3 && value.starts_with('%') && value.ends_with('%')
}

/// Host part of `rest` (a URL without its scheme): no user info, no port.
fn host_of(rest: &str) -> &str {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if let Some(inner) = authority.strip_prefix('[') {
        return inner.split(']').next().unwrap_or("");
    }
    authority.split(':').next().unwrap_or("")
}

fn is_insecure(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    match lower.strip_prefix("http://") {
        Some(rest) => !matches!(host_of(rest), "localhost" | "127.0.0.1" | "::1"),
        None => false,
    }
}

fn is_local(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    !lower.starts_with("http://") && !lower.starts_with("https://")
}

/// Hides `user:password@` in a URL before it is shown or recorded.
fn redact(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://") {
        let end = rest.find('/').unwrap_or(rest.len());
        if let Some(at) = rest[..end].rfind('@') {
            return format!("{scheme}://***@{}", &rest[at + 1..]);
        }
    }
    url.to_string()
}

fn parse_config(xml: &str) -> Result<Parsed, roxmltree::Error> {
    let text = xml.trim_start_matches('\u{feff}');
    let doc = roxmltree::Document::parse(text)?;
    let mut parsed = Parsed::default();

    for node in doc.descendants().filter(|n| n.is_element()) {
        if !node.tag_name().name().eq_ignore_ascii_case("add") {
            continue;
        }
        let Some(parent) = node.parent().filter(|p| p.is_element()) else {
            continue;
        };
        let parent_name = parent.tag_name().name();
        let key = node.attribute("key").unwrap_or("").trim();
        let value = node.attribute("value").unwrap_or("").trim();
        let line = doc.text_pos_at(node.range().start).row;

        if parent_name.eq_ignore_ascii_case("packageSources") {
            if !value.is_empty() {
                parsed.sources.push(Source {
                    url: value.to_string(),
                    line,
                });
            }
        } else if key.eq_ignore_ascii_case("ClearTextPassword")
            && !value.is_empty()
            && !is_placeholder(value)
        {
            parsed.credentials.push(Credential {
                source: parent_name.to_string(),
                line,
            });
        }
    }
    Ok(parsed)
}

pub struct NugetSources {
    /// Normalised `[nuget] allowed_sources`.
    allowed: HashSet<String>,
}

impl NugetSources {
    pub fn new(cfg: &Nuget) -> Self {
        Self {
            allowed: cfg
                .allowed_sources
                .iter()
                .map(|s| normalize_source(s))
                .collect(),
        }
    }

    fn judge_source(&self, url: &str) -> (Severity, &'static str, String) {
        let shown = redact(url);
        if self.allowed.contains(&normalize_source(url)) {
            let caution = if is_insecure(url) {
                ", but it uses plain http: packages can be tampered with in transit"
            } else {
                ""
            };
            (
                Severity::Info,
                "source.new-allowed",
                format!(
                    "new package source `{shown}` (approved in [nuget] allowed_sources){caution}"
                ),
            )
        } else if !self.allowed.is_empty() {
            (
                Severity::Error,
                "source.not-allowed",
                format!("new package source `{shown}` is not in [nuget] allowed_sources"),
            )
        } else if is_insecure(url) {
            (
                Severity::Error,
                "source.insecure",
                format!("new package source `{shown}` uses plain http: packages can be tampered with in transit"),
            )
        } else if is_local(url) {
            (
                Severity::Warning,
                "source.local",
                format!("new package source `{shown}` is a local or network folder: its contents cannot be audited here"),
            )
        } else {
            (
                Severity::Warning,
                "source.new",
                format!("new package source `{shown}`: check that it is an approved feed"),
            )
        }
    }

    /// Findings for what `new` adds compared with `old`.
    fn compare(&self, path: &str, old: &Parsed, new: &Parsed) -> Vec<Finding> {
        let mut out = Vec::new();

        let before: HashSet<String> = old
            .sources
            .iter()
            .map(|s| normalize_source(&s.url))
            .collect();
        let mut seen = HashSet::new();
        for s in &new.sources {
            let norm = normalize_source(&s.url);
            if before.contains(&norm) || !seen.insert(norm) {
                continue;
            }
            let (severity, code, message) = self.judge_source(&s.url);
            out.push(Finding::new(
                RULE,
                code,
                severity,
                path.to_string(),
                Some(s.line),
                Some(redact(&s.url)),
                message,
            ));
        }

        let had: HashSet<&str> = old.credentials.iter().map(|c| c.source.as_str()).collect();
        for c in &new.credentials {
            if had.contains(c.source.as_str()) {
                continue;
            }
            out.push(Finding::new(
                RULE,
                "source.cleartext-credentials",
                Severity::Error,
                path.to_string(),
                Some(c.line),
                Some(c.source.clone()),
                format!(
                    "cleartext password for package source `{}`: do not commit credentials; use a %ENV_VAR% placeholder or a credential provider",
                    c.source
                ),
            ));
        }
        out
    }
}

impl Rule for NugetSources {
    fn check(&self, changes: &ChangeSet) -> Result<Vec<Finding>> {
        let mut out = Vec::new();
        for file in &changes.files {
            if file.status == Status::Deleted || !is_nuget_config(&file.path) {
                continue;
            }
            let Some(text) = changes.read_new(&file.path)? else {
                continue;
            };
            let new = match parse_config(&text) {
                Ok(p) => p,
                Err(e) => {
                    out.push(Finding::new(
                        RULE,
                        "source.parse-error",
                        Severity::Warning,
                        file.path.clone(),
                        None,
                        None,
                        format!(
                            "cannot parse this file as XML, so its package sources were not checked: {e}"
                        ),
                    ));
                    continue;
                }
            };
            let old = if file.status == Status::Added {
                Parsed::default()
            } else {
                match changes.read_old(&file.path)? {
                    Some(text) => parse_config(&text).unwrap_or_default(),
                    None => Parsed::default(),
                }
            };
            out.extend(self.compare(&file.path, &old, &new));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<configuration>
  <packageSources>
    <clear />
    <add key="nuget.org" value="https://api.nuget.org/v3/index.json" protocolVersion="3" />
    <add key="internal" value="https://pkgs.example.com/nuget/v3/index.json" />
  </packageSources>
  <packageSourceCredentials>
    <internal>
      <add key="Username" value="svc" />
      <add key="ClearTextPassword" value="s3cret" />
    </internal>
  </packageSourceCredentials>
</configuration>
"#;

    fn parse(xml: &str) -> Parsed {
        parse_config(xml).unwrap()
    }

    fn rule(allowed: &[&str]) -> NugetSources {
        NugetSources::new(&Nuget {
            allowed_sources: allowed.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        })
    }

    fn config_with(sources: &[&str]) -> Parsed {
        let items: String = sources
            .iter()
            .map(|u| format!("<add key=\"k\" value=\"{u}\" />"))
            .collect();
        parse(&format!(
            "<configuration><packageSources>{items}</packageSources></configuration>"
        ))
    }

    // ---- parsing ----

    #[test]
    fn parses_sources_and_cleartext_password() {
        let p = parse(CONFIG);
        assert_eq!(p.sources.len(), 2);
        assert_eq!(p.sources[0].url, "https://api.nuget.org/v3/index.json");
        assert_eq!(p.sources[1].line, 6);
        assert_eq!(p.credentials.len(), 1);
        assert_eq!(p.credentials[0].source, "internal");
    }

    #[test]
    fn environment_placeholders_are_not_secrets() {
        let xml = CONFIG.replace("s3cret", "%NUGET_PAT%");
        assert!(parse(&xml).credentials.is_empty());
    }

    #[test]
    fn rejects_malformed_xml() {
        assert!(parse_config("<configuration><packageSources></configuration>").is_err());
    }

    // ---- helpers ----

    #[test]
    fn detects_insecure_sources() {
        assert!(is_insecure("http://feed.example.com/v3/index.json"));
        assert!(is_insecure("HTTP://feed.example.com"));
        assert!(!is_insecure("https://feed.example.com"));
        assert!(!is_insecure("http://localhost:5000/v3/index.json"));
        assert!(!is_insecure("http://127.0.0.1/index.json"));
        assert!(!is_insecure("http://user:pw@127.0.0.1/index.json"));
        assert!(!is_insecure("http://[::1]:8080/index.json"));
        // A host that merely starts with "localhost" is not localhost.
        assert!(is_insecure("http://localhost.evil.example/index.json"));
        assert!(!is_insecure(r"C:\feeds\local"));
    }

    #[test]
    fn detects_local_sources() {
        assert!(is_local(r"C:\feeds\local"));
        assert!(is_local(r"\\server\share\feed"));
        assert!(is_local("./packages"));
        assert!(!is_local("https://api.nuget.org/v3/index.json"));
        assert!(!is_local("http://localhost:5000"));
    }

    #[test]
    fn normalises_sources() {
        assert_eq!(
            normalize_source(" HTTPS://Feed.Example.com/V3/ "),
            "https://feed.example.com/v3"
        );
        assert_eq!(normalize_source(r"C:\Feeds\"), r"c:\feeds");
    }

    #[test]
    fn redacts_credentials_in_urls() {
        assert_eq!(
            redact("https://user:pw@feed.example.com/v3/index.json"),
            "https://***@feed.example.com/v3/index.json"
        );
        assert_eq!(
            redact("https://feed.example.com/a@b"),
            "https://feed.example.com/a@b"
        );
        assert_eq!(redact(r"C:\feeds"), r"C:\feeds");
    }

    // ---- comparing ----

    #[test]
    fn new_remote_source_is_a_warning() {
        let old = config_with(&["https://api.nuget.org/v3/index.json"]);
        let new = config_with(&[
            "https://api.nuget.org/v3/index.json",
            "https://pkgs.example.com/v3/index.json",
        ]);
        let f = rule(&[]).compare("nuget.config", &old, &new);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].severity, Severity::Warning);
        assert_eq!(f[0].code, "source.new");
        assert_eq!(
            f[0].subject.as_deref(),
            Some("https://pkgs.example.com/v3/index.json")
        );
    }

    #[test]
    fn unchanged_or_renamed_sources_are_not_reported() {
        let old = config_with(&["https://api.nuget.org/v3/index.json"]);
        // Same feed, different case and a trailing slash.
        let new = config_with(&["HTTPS://API.NUGET.ORG/v3/index.json/"]);
        assert!(rule(&[]).compare("nuget.config", &old, &new).is_empty());
    }

    #[test]
    fn insecure_and_local_sources_are_classified() {
        let old = Parsed::default();
        let new = config_with(&["http://feed.example.com/v3", r"C:\feeds\local"]);
        let f = rule(&[]).compare("nuget.config", &old, &new);
        assert_eq!(f[0].code, "source.insecure");
        assert_eq!(f[0].severity, Severity::Error);
        assert_eq!(f[1].code, "source.local");
        assert_eq!(f[1].severity, Severity::Warning);
    }

    #[test]
    fn an_allowed_http_source_is_info_but_called_insecure() {
        let r = rule(&["http://feed.example.com/v3", "http://localhost:5000/v3"]);
        let new = config_with(&["http://feed.example.com/v3/", "http://localhost:5000/v3"]);
        let f = r.compare("nuget.config", &Parsed::default(), &new);
        assert_eq!(f.len(), 2);
        for finding in &f {
            assert_eq!(finding.code, "source.new-allowed");
            assert_eq!(finding.severity, Severity::Info);
        }
        assert!(f[0].message.contains("plain http"), "{}", f[0].message);
        assert!(!f[1].message.contains("plain http"), "{}", f[1].message);
    }

    #[test]
    fn allowed_sources_policy() {
        let old = Parsed::default();
        let new = config_with(&[
            "https://api.nuget.org/v3/index.json/",
            "https://other.example.com/v3",
        ]);
        let f = rule(&["https://api.nuget.org/v3/index.json"]).compare("nuget.config", &old, &new);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].code, "source.new-allowed");
        assert_eq!(f[0].severity, Severity::Info);
        assert_eq!(f[1].code, "source.not-allowed");
        assert_eq!(f[1].severity, Severity::Error);
    }

    #[test]
    fn duplicate_new_sources_are_reported_once() {
        let new = config_with(&["https://a.example.com/v3", "https://A.example.com/v3/"]);
        assert_eq!(
            rule(&[])
                .compare("nuget.config", &Parsed::default(), &new)
                .len(),
            1
        );
    }

    #[test]
    fn new_cleartext_password_is_an_error_and_never_echoed() {
        let f = rule(&[]).compare("nuget.config", &Parsed::default(), &parse(CONFIG));
        let cred = f
            .iter()
            .find(|f| f.code == "source.cleartext-credentials")
            .expect("credential finding");
        assert_eq!(cred.severity, Severity::Error);
        assert_eq!(cred.line, Some(11));
        assert_eq!(cred.subject.as_deref(), Some("internal"));
        for f in &f {
            assert!(!f.message.contains("s3cret"));
            assert!(!f.subject.clone().unwrap_or_default().contains("s3cret"));
        }
    }

    #[test]
    fn existing_cleartext_password_is_not_reported_again() {
        let f = rule(&[]).compare("nuget.config", &parse(CONFIG), &parse(CONFIG));
        assert!(f.is_empty());
    }

    #[test]
    fn matches_nuget_config_file_names() {
        assert!(is_nuget_config("nuget.config"));
        assert!(is_nuget_config("NuGet.Config"));
        assert!(is_nuget_config("src/.nuget/NuGet.config"));
        assert!(!is_nuget_config("not-nuget.config"));
        assert!(!is_nuget_config("src/nuget.config.bak"));
    }
}

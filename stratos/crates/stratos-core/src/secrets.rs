//! Non-executing dotenv parsing and explicit credential redaction.

use crate::config;
use anyhow::{bail, Context, Result};
use regex::Regex;
use std::{borrow::Cow, collections::BTreeMap, env, fmt, fs, io::Read, path::Path};
use url::Url;

const REQUIRED: [&str; 4] = [
    "R2_ENDPOINT",
    "R2_BUCKET",
    "R2_ACCESS_KEY_ID",
    "R2_SECRET_ACCESS_KEY",
];
const OPTIONAL: [&str; 2] = ["CACHE_TOKEN", "MC_HUB_CC_KEY"];

#[derive(Clone)]
pub struct SecretValue(String);

impl SecretValue {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("\"[REDACTED]\"")
    }
}

#[derive(Debug, Clone)]
pub struct R2Credentials {
    pub endpoint: SecretValue,
    pub bucket: SecretValue,
    pub access_key_id: SecretValue,
    pub secret_access_key: SecretValue,
    pub cache_token: Option<SecretValue>,
    pub cc_key: Option<SecretValue>,
}

impl R2Credentials {
    pub fn from_env(values: &EnvValues) -> Option<Self> {
        let get = |key| {
            values
                .get(key)
                .filter(|value| !value.expose().is_empty())
                .cloned()
        };
        Some(Self {
            endpoint: get(REQUIRED[0])?,
            bucket: get(REQUIRED[1])?,
            access_key_id: get(REQUIRED[2])?,
            secret_access_key: get(REQUIRED[3])?,
            cache_token: get(OPTIONAL[0]),
            cc_key: get(OPTIONAL[1]),
        })
    }
}

pub type EnvValues = BTreeMap<String, SecretValue>;

/// Read assignments as literal data. No shell expansion or execution takes place.
pub fn load_env_file(path: &Path) -> Result<EnvValues> {
    let text = fs::read_to_string(path).context("Could not read the hub credential file")?;
    parse_env(&text)
}

pub(crate) fn redaction_values<'a>(dirs: impl IntoIterator<Item = &'a Path>) -> EnvValues {
    let mut values = EnvValues::new();
    for (index, dir) in dirs.into_iter().enumerate() {
        let Ok((file, _)) = config::open_regular_file(&dir.join(".env.local")) else {
            continue;
        };
        let mut text = String::new();
        if file.take(1_048_577).read_to_string(&mut text).is_ok() && text.len() <= 1_048_576 {
            for line in text.lines() {
                if let Ok(assignments) = parse_env(line) {
                    values.extend(
                        assignments
                            .into_iter()
                            .map(|(key, value)| (format!("{index}:{key}"), value)),
                    );
                }
            }
        }
    }
    for key in [
        "R2_ENDPOINT",
        "R2_BUCKET",
        "R2_ACCESS_KEY_ID",
        "R2_SECRET_ACCESS_KEY",
        "CACHE_TOKEN",
        "MC_HUB_CC_KEY",
        "MC_HUB_CACHE_PASS",
        "HUB_S3_ENDPOINT",
        "HUB_S3_BUCKET",
        "HUB_S3_KEY_ID",
        "HUB_S3_SECRET",
        "MC_HUB_S3_ENDPOINT",
        "MC_HUB_S3_BUCKET",
        "MC_HUB_S3_KEY_ID",
        "MC_HUB_S3_SECRET",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
    ] {
        if let Ok(value) = env::var(key) {
            values.insert(format!("PROCESS_{key}"), SecretValue::new(value));
        }
    }
    values
}

fn parse_env(text: &str) -> Result<EnvValues> {
    let mut values = EnvValues::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        let Some((key, raw_value)) = line.split_once('=') else {
            bail!("Invalid credential assignment on line {}", index + 1);
        };
        let key = key.trim();
        if !key.bytes().enumerate().all(|(position, byte)| {
            byte == b'_' || byte.is_ascii_alphabetic() || (position > 0 && byte.is_ascii_digit())
        }) || key.is_empty()
        {
            bail!("Invalid credential key on line {}", index + 1);
        }
        let trimmed = raw_value.trim_start();
        let trimmed = if trimmed.len() < raw_value.len() && trimmed.starts_with('#') {
            ""
        } else {
            trimmed
        };
        let value = parse_value(trimmed)
            .with_context(|| format!("Invalid credential value on line {}", index + 1))?;
        values.insert(key.into(), SecretValue::new(value));
    }
    Ok(values)
}

fn parse_value(raw: &str) -> Result<String> {
    let mut value = String::new();
    let mut quote = None;
    let mut whitespace = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(character) = chars.next() {
        match (quote, character) {
            (None, '#') if !whitespace.is_empty() => break,
            (None, character) if character.is_whitespace() => whitespace.push(character),
            (None, '\'' | '"') => {
                value.push_str(&whitespace);
                whitespace.clear();
                quote = Some(character);
            }
            (Some(open), close) if open == close => quote = None,
            (None | Some('"'), '\\') => {
                value.push_str(&whitespace);
                whitespace.clear();
                if quote.is_none()
                    || chars
                        .peek()
                        .is_some_and(|next| matches!(next, '"' | '\\' | '$' | '`'))
                {
                    value.push(chars.next().context("Incomplete escape")?);
                } else {
                    value.push(character);
                }
            }
            _ => {
                value.push_str(&whitespace);
                whitespace.clear();
                value.push(character);
            }
        }
    }
    if quote.is_some() {
        bail!("Unclosed quote");
    }
    Ok(value)
}

#[derive(Debug, Clone)]
pub struct EnvHealth {
    pub present: bool,
    pub mode_octal: Option<String>,
    pub present_keys: Vec<String>,
    pub missing_keys: Vec<String>,
}

impl Default for EnvHealth {
    fn default() -> Self {
        Self {
            present: false,
            mode_octal: None,
            present_keys: Vec::new(),
            missing_keys: REQUIRED.map(str::to_owned).to_vec(),
        }
    }
}

pub fn inspect_env_health(path: &Path) -> EnvHealth {
    let metadata = fs::metadata(path).ok().filter(|meta| meta.is_file());
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        metadata
            .as_ref()
            .map(|meta| format!("{:04o}", meta.permissions().mode() & 0o7777))
    };
    #[cfg(not(unix))]
    let mode = None;
    let values = metadata
        .as_ref()
        .and_then(|_| load_env_file(path).ok())
        .unwrap_or_default();
    EnvHealth {
        present: metadata.is_some(),
        mode_octal: mode,
        present_keys: values
            .iter()
            .filter(|(_, value)| !value.expose().is_empty())
            .map(|(key, _)| key.clone())
            .collect(),
        missing_keys: REQUIRED
            .iter()
            .filter(|key| {
                values
                    .get(**key)
                    .is_none_or(|value| value.expose().is_empty())
            })
            .map(|key| (*key).into())
            .collect(),
    }
}

pub fn sanitize_text(input: &str, creds: Option<&R2Credentials>) -> String {
    let Some(creds) = creds else {
        return input.into();
    };
    redact(
        input,
        REQUIRED
            .into_iter()
            .zip([
                &creds.endpoint,
                &creds.bucket,
                &creds.access_key_id,
                &creds.secret_access_key,
            ])
            .chain(
                OPTIONAL
                    .into_iter()
                    .zip([&creds.cache_token, &creds.cc_key])
                    .filter_map(|(key, value)| Some((key, value.as_ref()?))),
            ),
    )
}

pub(crate) fn sanitize_env(input: &str, values: &EnvValues) -> String {
    redact(
        input,
        values.iter().map(|(key, value)| (key.as_str(), value)),
    )
}

fn redact<'a>(input: &str, values: impl Iterator<Item = (&'a str, &'a SecretValue)>) -> String {
    let mut needles = Vec::new();
    for (key, value) in values {
        let key = key.rsplit(':').next().unwrap_or(key);
        let key = key.strip_prefix("PROCESS_").unwrap_or(key);
        let key = match key {
            "HUB_S3_ENDPOINT" | "MC_HUB_S3_ENDPOINT" => "R2_ENDPOINT",
            "HUB_S3_BUCKET" | "MC_HUB_S3_BUCKET" => "R2_BUCKET",
            "HUB_S3_SECRET" | "MC_HUB_S3_SECRET" => "R2_SECRET_ACCESS_KEY",
            _ => key,
        };
        let mut add = |needle: Cow<'a, str>, floor| {
            if needle.chars().count() >= floor
                && ![
                    "hub", "auto", "true", "false", "default", "local", "public", "bucket",
                ]
                .iter()
                .any(|word| needle.trim().eq_ignore_ascii_case(word))
            {
                if input.contains(needle.as_ref()) {
                    needles.push(needle.clone());
                }
                if needle.contains(['"', '\\']) || needle.chars().any(char::is_control) {
                    if let Ok(encoded) = serde_json::to_string(needle.as_ref()) {
                        let escaped = &encoded[1..encoded.len() - 1];
                        if input.contains(escaped) {
                            needles.push(Cow::Owned(escaped.to_owned()));
                        }
                    }
                }
            }
        };
        let value = value.expose();
        let floor = match key {
            "R2_BUCKET" | "R2_SECRET_ACCESS_KEY" | "MC_HUB_CC_KEY" => 6,
            _ => 8,
        };
        if key == "R2_ENDPOINT" {
            if let Ok(url) = Url::parse(value) {
                if let Some(host) = url.host_str() {
                    add(Cow::Borrowed(value), floor);
                    add(Cow::Owned(host.to_owned()), 10);
                }
            } else if url::Host::parse(value).is_ok()
                && !value.contains(['/', '\\', ':', '@', '?', '#'])
            {
                add(Cow::Borrowed(value), 10);
            }
        } else {
            add(Cow::Borrowed(value), floor);
            if key == "CACHE_TOKEN" {
                if let Some((user, password)) = value.split_once(':') {
                    if !user.is_empty() && !password.starts_with("//") {
                        add(Cow::Borrowed(password), floor);
                    }
                }
            }
        }
    }
    needles
        .sort_unstable_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
    needles.dedup();
    if needles.is_empty() {
        return input.into();
    }
    let pattern = needles
        .into_iter()
        .map(|needle| regex::escape(needle.as_ref()))
        .collect::<Vec<_>>()
        .join("|");
    Regex::new(&pattern).map_or_else(
        |_| "[REDACTED]".into(),
        |regex| regex.replace_all(input, "[REDACTED]").into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_redacted_and_literal_dotenv_is_parsed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sample.env");
        fs::write(
            &path,
            concat!(
                "# header\n\nexport R2_ENDPOINT='https://example.invalid' # comment\n",
                "R2_BUCKET=sample-bucket\nR2_ACCESS_KEY_ID=sample-id\n",
                "R2_SECRET_ACCESS_KEY=\"key=literal#value\"\nCACHE_TOKEN=sample-user:sample-pass\n",
            "MC_HUB_CC_KEY='  padded  '\nCOMMENT=word # comment\nEMPTY= # comment\nOTHER=$(literal)\n"
            ),
        )?;
        let values = load_env_file(&path)?;
        assert_eq!(values["COMMENT"].expose(), "word");
        assert_eq!(values["EMPTY"].expose(), "");
        assert_eq!(values["OTHER"].expose(), "$(literal)");
        assert_eq!(values["MC_HUB_CC_KEY"].expose(), "  padded  ");
        assert_eq!(
            format!("{:?}", values["R2_ACCESS_KEY_ID"]),
            "\"[REDACTED]\""
        );
        let creds = R2Credentials::from_env(&values).unwrap();
        let input = "https://example.invalid/sample-bucket sample-id key=literal#value sample-user sample-pass   padded  ";
        assert_eq!(
            sanitize_text(input, Some(&creds)),
            "[REDACTED]/[REDACTED] [REDACTED] [REDACTED] sample-user [REDACTED] [REDACTED]"
        );
        let health = inspect_env_health(&path);
        assert!(health.present);
        assert!(health.present_keys.contains(&"R2_BUCKET".into()));
        assert!(health.missing_keys.is_empty());
        Ok(())
    }

    #[test]
    fn cache_token_redacts_only_the_credentials_not_the_workflow_or_repository() -> Result<()> {
        let values = parse_env(concat!(
            "CACHE_TOKEN=hub:very-secret-token-99\nR2_ENDPOINT=https://example.invalid/sample\n",
            "R2_BUCKET=bucket\nR2_ACCESS_KEY_ID=shortid\nR2_SECRET_ACCESS_KEY=abcdef\n",
            "MC_HUB_CC_KEY=ghijkl\nEXTRA=some-user:some-pass\nAUTO=auto\nFLAG=false\n",
        ))?;
        let creds = R2Credentials::from_env(&values);
        let paths = "hub .github/workflows/hub-cpp.yml example/dev-build-hub githubusercontent.com";
        let input = format!("{paths} hub:very-secret-token-99 very-secret-token-99 https://example.invalid/sample example.invalid sample shortid abcdef ghijkl bucket auto true false");
        let expected = format!("{paths} [REDACTED] [REDACTED] [REDACTED] [REDACTED] sample shortid [REDACTED] [REDACTED] bucket auto true false");
        assert_eq!(sanitize_env(&input, &values), expected);
        assert_eq!(sanitize_text(&input, creds.as_ref()), expected);
        assert_eq!(
            sanitize_env("some-user some-pass some-user:some-pass", &values),
            "some-user some-pass [REDACTED]"
        );
        let values = parse_env("CACHE_TOKEN=hub:secret-token-12345\nR2_BUCKET=demo12\n")?;
        assert_eq!(
            sanitize_env(&format!("{paths} secret-token-12345 demo12"), &values),
            format!("{paths} [REDACTED] [REDACTED]")
        );
        Ok(())
    }

    #[test]
    fn parse_errors_never_echo_the_input() {
        let error = parse_env("R2_BUCKET='unclosed-sensitive-value").unwrap_err();
        assert!(!format!("{error:#}").contains("unclosed-sensitive-value"));
    }
}

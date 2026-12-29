//! Read-only, path-style R2 access using AWS Signature Version 4.

use crate::{
    config::write_json_atomic_fast,
    model::{R2PackEntry, R2PrefixStat, R2UsageReport, R2_QUOTA_BYTES},
    secrets::{sanitize_text, R2Credentials},
};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use quick_xml::{events::Event, Reader};
use reqwest::{header, Client, Method, Response, StatusCode};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, path::Path, time::Duration};
use tokio::task::JoinSet;
use url::{Host, Url};

const EMPTY_SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const SIGNED_HEADERS: &str = "host;x-amz-content-sha256;x-amz-date";
const PAGE_LIMIT: usize = 8 * 1024 * 1024;
const PREFIXES: [(&str, &str); 5] = [
    ("pack/", "Warm packs and assets"),
    ("cache/", "Gradle cache"),
    ("sccache/rust/", "Rust sccache"),
    ("sccache/cpp/", "C/C++ sccache"),
    ("other/", "Other"),
];

pub(crate) fn client() -> Result<Client> {
    Ok(Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(30))
        .build()?)
}

fn encode(raw: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(raw.len());
    for &byte in raw {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    encoded
}

fn canonical_segment(segment: &str) -> Result<String> {
    let mut bytes = Vec::with_capacity(segment.len());
    let mut remaining = segment.as_bytes();
    while let Some((&byte, rest)) = remaining.split_first() {
        if byte == b'%' {
            let escape = rest.get(..2).context("Invalid R2 endpoint path escape")?;
            let mut decoded = [0];
            hex::decode_to_slice(escape, &mut decoded)
                .map_err(|_| anyhow!("Invalid R2 endpoint path escape"))?;
            bytes.push(decoded[0]);
            remaining = &rest[2..];
        } else {
            bytes.push(byte);
            remaining = rest;
        }
    }
    Ok(encode(&bytes))
}

fn canonical_query(query: &[(&str, &str)]) -> String {
    let mut pairs: Vec<_> = query
        .iter()
        .map(|(key, value)| (encode(key.as_bytes()), encode(value.as_bytes())))
        .collect();
    pairs.sort_unstable();
    pairs
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn request_url(creds: &R2Credentials, key: Option<&str>, query: &[(&str, &str)]) -> Result<Url> {
    let mut url =
        Url::parse(creds.endpoint.expose()).map_err(|_| anyhow!("Invalid R2 endpoint URL"))?;
    let loopback = match url.host() {
        Some(Host::Ipv4(addr)) => addr.is_loopback(),
        Some(Host::Ipv6(addr)) => addr.is_loopback(),
        Some(Host::Domain("localhost")) => true,
        _ => false,
    };
    if (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
        || url.host().is_none()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("R2 endpoint must be an HTTPS URL without credentials, a query, or a fragment");
    }
    let bucket = creds.bucket.expose();
    if bucket.is_empty() || matches!(bucket, "." | "..") || bucket.contains('/') {
        bail!("Invalid R2 bucket");
    }
    let path = url
        .path()
        .trim_end_matches('/')
        .split('/')
        .map(canonical_segment)
        .collect::<Result<Vec<_>>>()?
        .join("/");
    let mut path = format!("{path}/{}", encode(bucket.as_bytes()));
    if let Some(key) = key {
        if key.is_empty() || key.split('/').any(|segment| matches!(segment, "." | "..")) {
            bail!("Invalid R2 object key");
        }
        for segment in key.split('/') {
            path.push('/');
            path.push_str(&encode(segment.as_bytes()));
        }
    }
    url.set_path(&path);
    let query = canonical_query(query);
    url.set_query((!query.is_empty()).then_some(&query));
    Ok(url)
}

fn hmac(key: &[u8], data: &str) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts variable key lengths");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().into()
}

fn sign(
    client: &Client,
    method: Method,
    url: Url,
    creds: &R2Credentials,
    now: DateTime<Utc>,
) -> Result<reqwest::RequestBuilder> {
    let host = url.host().context("Missing R2 endpoint host")?.to_string();
    let host = url
        .port()
        .map_or_else(|| host.clone(), |port| format!("{host}:{port}"));
    let date = now.format("%Y%m%d");
    let timestamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let scope = format!("{date}/auto/s3/aws4_request");
    let canonical = format!("{method}\n{}\n{}\nhost:{host}\nx-amz-content-sha256:{EMPTY_SHA}\nx-amz-date:{timestamp}\n\n{SIGNED_HEADERS}\n{EMPTY_SHA}", url.path(), url.query().unwrap_or_default());
    let hash = hex::encode(Sha256::digest(canonical));
    let to_sign = format!("AWS4-HMAC-SHA256\n{timestamp}\n{scope}\n{hash}");
    let secret = format!("AWS4{}", creds.secret_access_key.expose());
    let signing_key = hmac(
        &hmac(
            &hmac(&hmac(secret.as_bytes(), &date.to_string()), "auto"),
            "s3",
        ),
        "aws4_request",
    );
    let signature = hex::encode(hmac(&signing_key, &to_sign));
    let mut authorization = header::HeaderValue::from_str(&format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={SIGNED_HEADERS}, Signature={signature}", creds.access_key_id.expose()))
        .map_err(|_| anyhow!("Invalid R2 signing credentials"))?;
    authorization.set_sensitive(true);
    Ok(client
        .request(method, url)
        .header(header::HOST, host)
        .header("x-amz-date", timestamp)
        .header("x-amz-content-sha256", EMPTY_SHA)
        .header(header::AUTHORIZATION, authorization))
}

async fn send(
    client: &Client,
    method: Method,
    creds: &R2Credentials,
    key: Option<&str>,
    query: &[(&str, &str)],
) -> Result<Response> {
    let url = request_url(creds, key, query)?;
    sign(client, method, url, creds, Utc::now())?
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                anyhow!("R2 request timed out")
            } else {
                anyhow!("Could not reach R2")
            }
        })
}

#[derive(Default)]
struct Object {
    key: String,
    size: Option<u64>,
    last_modified: Option<DateTime<Utc>>,
}

struct Page {
    objects: Vec<Object>,
    common_prefixes: Vec<String>,
    next: Option<String>,
}

fn parse_page(xml: &str) -> Result<Page> {
    let invalid = || anyhow!("Invalid R2 object listing XML");
    let mut reader = Reader::from_str(xml);
    let mut root = false;
    let mut closed = false;
    let mut in_common_prefix = false;
    let mut listing = None;
    let mut current = None;
    let mut objects = Vec::new();
    let mut common_prefixes = Vec::new();
    let mut next = None;
    loop {
        match reader.read_event().map_err(|_| invalid())? {
            Event::Start(event) if !closed => {
                let local = event.local_name();
                match (root, current.as_mut(), in_common_prefix, local.as_ref()) {
                    (false, _, _, b"ListBucketResult") => root = true,
                    (false, _, _, _) => return Err(invalid()),
                    (true, None, false, b"Contents") => current = Some(Object::default()),
                    (true, None, false, b"CommonPrefixes") => in_common_prefix = true,
                    (true, object, common, tag) => {
                        let text = reader.read_text(event.name()).map_err(|_| invalid())?;
                        let text = quick_xml::escape::unescape(&text).map_err(|_| invalid())?;
                        match (object, common, tag) {
                            (Some(object), false, b"Key") => object.key = text.into_owned(),
                            (Some(object), false, b"Size") => {
                                object.size = Some(text.trim().parse().map_err(|_| invalid())?)
                            }
                            (Some(object), false, b"LastModified") => {
                                object.last_modified = text.trim().parse().ok()
                            }
                            (None, true, b"Prefix") => {
                                let prefix = text.into_owned();
                                if !prefix.is_empty() {
                                    common_prefixes.push(prefix);
                                }
                            }
                            (None, false, b"NextContinuationToken") => {
                                next = Some(text.into_owned())
                            }
                            (None, false, b"IsTruncated") => {
                                listing = Some(text.trim().parse::<bool>().map_err(|_| invalid())?)
                            }
                            _ => (),
                        }
                    }
                }
            }
            Event::Start(_) | Event::DocType(_) => return Err(invalid()),
            Event::End(event) if event.local_name().as_ref() == b"Contents" => {
                let object = current.take().ok_or_else(invalid)?;
                if object.key.is_empty() || object.size.is_none() {
                    return Err(invalid());
                }
                objects.push(object);
            }
            Event::End(event) if event.local_name().as_ref() == b"CommonPrefixes" => {
                in_common_prefix = false;
            }
            Event::End(event) if event.local_name().as_ref() == b"ListBucketResult" => {
                closed = true
            }
            Event::Eof => break,
            _ => (),
        }
    }
    if !closed {
        return Err(invalid());
    }
    let next = if listing.ok_or_else(invalid)? {
        Some(
            next.filter(|token| !token.is_empty())
                .context("R2 listing omitted its continuation token")?,
        )
    } else {
        None
    };
    Ok(Page {
        objects,
        common_prefixes,
        next,
    })
}

fn percent(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 * 100.0 / total as f64
    }
}

fn pack_identity(key: &str) -> Option<(&'static str, &str)> {
    let name = key.strip_prefix("pack/")?.strip_suffix(".tar.zst")?;
    let (kind, id) = if let Some(id) = name.strip_prefix("warmpack-") {
        ("warmpack", id)
    } else {
        ("assetpack", name.strip_prefix("assets-")?)
    };
    (!id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')))
    .then_some((kind, id))
}

struct Usage {
    totals: [(u64, u64); PREFIXES.len()],
    packs: Vec<R2PackEntry>,
}

impl Usage {
    fn new() -> Self {
        Self {
            totals: [(0, 0); PREFIXES.len()],
            packs: Vec::new(),
        }
    }

    fn add(&mut self, object: Object) {
        let index = PREFIXES[..4]
            .iter()
            .position(|(prefix, _)| object.key.starts_with(prefix))
            .unwrap_or(4);
        let size = object.size.unwrap_or_default();
        let totals = &mut self.totals[index];
        totals.0 = totals.0.saturating_add(size);
        totals.1 = totals.1.saturating_add(1);
        if let Some((kind, identity)) = pack_identity(&object.key) {
            self.packs.push(R2PackEntry {
                kind: kind.into(),
                fingerprint_or_key: identity.into(),
                key: object.key,
                bytes: size,
                last_modified: object.last_modified,
            });
        }
    }

    fn report(mut self) -> R2UsageReport {
        let (total_bytes, total_objects) = self.totals.iter().fold(
            (0_u64, 0_u64),
            |(bytes, objects), (next_bytes, next_objects)| {
                (
                    bytes.saturating_add(*next_bytes),
                    objects.saturating_add(*next_objects),
                )
            },
        );
        let prefixes = PREFIXES
            .into_iter()
            .zip(self.totals)
            .map(|((prefix, label), (bytes, objects))| R2PrefixStat {
                prefix: prefix.into(),
                label: label.into(),
                bytes,
                objects,
                pct_of_quota: percent(bytes, R2_QUOTA_BYTES),
                pct_of_used: percent(bytes, total_bytes),
            })
            .collect();
        self.packs.sort_unstable_by(|left, right| {
            right
                .bytes
                .cmp(&left.bytes)
                .then_with(|| left.key.cmp(&right.key))
        });
        R2UsageReport {
            total_bytes,
            total_objects,
            used_pct: percent(total_bytes, R2_QUOTA_BYTES),
            prefixes,
            packs: self.packs,
            bucket_configured: true,
            ..R2UsageReport::default()
        }
    }
}

fn keep_public_packs(report: &mut R2UsageReport, creds: &R2Credentials) {
    report.packs.retain(|pack| {
        pack_identity(&pack.key)
            .is_some_and(|(kind, id)| kind == pack.kind && id == pack.fingerprint_or_key)
            && sanitize_text(&pack.key, Some(creds)) == pack.key
    });
}

fn clean_error(error: anyhow::Error, creds: &R2Credentials) -> anyhow::Error {
    anyhow!(sanitize_text(&format!("{error:#}"), Some(creds)))
}

/// Read a fresh local usage snapshot or paginate the bucket. Never mutates R2.
pub async fn fetch_r2_usage(
    creds: &R2Credentials,
    cache_path: &Path,
    ttl_secs: u64,
    force_refresh: bool,
) -> Result<R2UsageReport> {
    let client = client().map_err(|error| clean_error(error, creds))?;
    fetch_with_client(&client, creds, cache_path, ttl_secs, force_refresh).await
}

pub(crate) async fn fetch_with_client(
    client: &Client,
    creds: &R2Credentials,
    cache_path: &Path,
    ttl_secs: u64,
    force_refresh: bool,
) -> Result<R2UsageReport> {
    let mut cached_report = None;
    if let Ok(bytes) = tokio::fs::read(cache_path).await {
        if let Ok(mut report) = serde_json::from_slice::<R2UsageReport>(&bytes) {
            if report.bucket_configured {
                keep_public_packs(&mut report, creds);
                let age = (Utc::now() - report.fetched_at).num_seconds();
                if !force_refresh && ttl_secs > 0 && age >= 0 && (age as u64) < ttl_secs {
                    report.from_cache = true;
                    report.warning = None;
                    return Ok(report);
                }
                cached_report = Some(report);
            }
        }
    }
    match list(client, creds).await {
        Ok(mut report) => {
            keep_public_packs(&mut report, creds);
            if write_json_atomic_fast(cache_path, &report).is_err() {
                report.warning = Some("Could not save the local R2 usage cache".into());
            }
            Ok(report)
        }
        Err(error) => {
            if !force_refresh {
                if let Some(mut stale) = cached_report {
                    stale.from_cache = true;
                    stale.warning = Some("暂无法直连 R2，已展示上次缓存快照".into());
                    return Ok(stale);
                }
            }
            Err(clean_error(error, creds))
        }
    }
}

async fn list_prefix(
    client: &Client,
    creds: &R2Credentials,
    prefix: Option<&str>,
    delimiter: Option<&str>,
) -> Result<(Vec<Object>, Vec<String>)> {
    let mut objects = Vec::new();
    let mut common_prefixes = Vec::new();
    let mut seen = HashSet::new();
    let mut continuation: Option<String> = None;
    loop {
        let mut query = vec![("list-type", "2"), ("max-keys", "1000")];
        if let Some(prefix) = prefix {
            query.push(("prefix", prefix));
        }
        if let Some(delimiter) = delimiter {
            query.push(("delimiter", delimiter));
        }
        if let Some(token) = &continuation {
            query.push(("continuation-token", token));
        }
        let mut response = send(client, Method::GET, creds, None, &query).await?;
        if response.status() != StatusCode::OK {
            bail!("R2 listing returned HTTP {}", response.status().as_u16());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow!("Could not read R2 listing"))?
        {
            if body.len() + chunk.len() > PAGE_LIMIT {
                bail!("R2 listing page exceeded the size limit");
            }
            body.extend_from_slice(&chunk);
        }
        let page = parse_page(std::str::from_utf8(&body).context("R2 listing is not UTF-8")?)?;
        objects.extend(page.objects);
        common_prefixes.extend(page.common_prefixes);
        let Some(token) = page.next else { break };
        if !seen.insert(token.clone()) {
            bail!("R2 repeated a continuation token");
        }
        continuation = Some(token);
    }
    Ok((objects, common_prefixes))
}

async fn list(client: &Client, creds: &R2Credentials) -> Result<R2UsageReport> {
    let ((pack, _), (cache, _), (rust, _), (cpp, _), (root_objs, root_prefixes)) = tokio::try_join!(
        list_prefix(client, creds, Some("pack/"), None),
        list_prefix(client, creds, Some("cache/"), None),
        list_prefix(client, creds, Some("sccache/rust/"), None),
        list_prefix(client, creds, Some("sccache/cpp/"), None),
        list_prefix(client, creds, None, Some("/")),
    )?;
    let mut usage = Usage::new();
    for obj in pack
        .into_iter()
        .chain(cache)
        .chain(rust)
        .chain(cpp)
        .chain(root_objs)
    {
        usage.add(obj);
    }
    let mut other_prefixes = Vec::new();
    let mut saw_sccache = false;
    for prefix in root_prefixes {
        match prefix.as_str() {
            "pack/" | "cache/" => {}
            "sccache/" => saw_sccache = true,
            _ => other_prefixes.push(prefix),
        }
    }
    if saw_sccache {
        let (direct_objs, sub_prefixes) =
            list_prefix(client, creds, Some("sccache/"), Some("/")).await?;
        for obj in direct_objs {
            usage.add(obj);
        }
        for sub in sub_prefixes {
            if sub != "sccache/rust/" && sub != "sccache/cpp/" {
                other_prefixes.push(sub);
            }
        }
    }
    if !other_prefixes.is_empty() {
        let mut tasks = JoinSet::new();
        for prefix in other_prefixes {
            let client = client.clone();
            let creds = creds.clone();
            tasks.spawn(async move { list_prefix(&client, &creds, Some(&prefix), None).await });
        }
        while let Some(res) = tasks.join_next().await {
            let (objs, _) = res.context("R2 prefix scan task failed")??;
            for obj in objs {
                usage.add(obj);
            }
        }
    }
    Ok(usage.report())
}

/// Probe bucket reachability via ListObjectsV2 max-keys=1 (returns 200 even on empty buckets).
pub(crate) async fn probe_bucket_reachable(client: &Client, creds: &R2Credentials) -> Result<bool> {
    let response = send(
        client,
        Method::GET,
        creds,
        None,
        &[("list-type", "2"), ("max-keys", "1")],
    )
    .await
    .map_err(|error| clean_error(error, creds))?;
    match response.status() {
        StatusCode::OK => Ok(true),
        status => Err(clean_error(
            anyhow!("R2 probe returned HTTP {}", status.as_u16()),
            creds,
        )),
    }
}

/// Check one object with HEAD; only an explicit HTTP 404 means it is absent.
pub async fn head_object_exists(creds: &R2Credentials, key: &str) -> Result<bool> {
    let client = client().map_err(|error| clean_error(error, creds))?;
    head_with_client(&client, creds, key).await
}

pub(crate) async fn head_with_client(
    client: &Client,
    creds: &R2Credentials,
    key: &str,
) -> Result<bool> {
    let response = send(client, Method::HEAD, creds, Some(key), &[])
        .await
        .map_err(|error| clean_error(error, creds))?;
    match response.status() {
        StatusCode::OK => Ok(true),
        StatusCode::NOT_FOUND => Ok(false),
        status => Err(clean_error(
            anyhow!("R2 object check returned HTTP {}", status.as_u16()),
            creds,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::SecretValue;

    fn credentials() -> R2Credentials {
        R2Credentials {
            endpoint: SecretValue::new("https://storage.example.invalid"),
            bucket: SecretValue::new("sample-bucket"),
            access_key_id: SecretValue::new("EXAMPLEKEY"),
            secret_access_key: SecretValue::new("sample-signing-secret"),
            cache_token: None,
            cc_key: None,
        }
    }

    #[test]
    fn signs_path_style_list_with_known_signature() -> Result<()> {
        let creds = credentials();
        let url = request_url(
            &creds,
            None,
            &[
                ("max-keys", "1000"),
                ("list-type", "2"),
                ("continuation-token", "a+/="),
            ],
        )?;
        assert_eq!(url.path(), "/sample-bucket");
        assert_eq!(
            url.query(),
            Some("continuation-token=a%2B%2F%3D&list-type=2&max-keys=1000")
        );
        let request = sign(
            &client()?,
            Method::GET,
            url,
            &creds,
            "2026-01-02T03:04:05Z".parse()?,
        )?
        .build()?;
        let authorization = &request.headers()[header::AUTHORIZATION];
        assert!(authorization.is_sensitive());
        assert!(authorization.to_str()?.ends_with(
            "Signature=c3faa654bb572a356cc65d1ba305f21be98fd6f41c09c274c8aaa987cbee1c00"
        ));
        let head = request_url(&creds, Some("pack/é +%//test"), &[])?;
        assert_eq!(head.path(), "/sample-bucket/pack/%C3%A9%20%2B%25//test");
        Ok(())
    }

    #[test]
    fn parses_pages_and_aggregates_decimal_quota_in_order() -> Result<()> {
        let first = parse_page(
            r#"<?xml version="1.0"?><ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><IsTruncated>true</IsTruncated><NextContinuationToken>a&amp;b+/=</NextContinuationToken><Contents><Key>pack/warmpack-0123456789ab.tar.zst</Key><Size>500000000</Size><LastModified>2026-01-01T12:00:00Z</LastModified></Contents><Contents><Key>cache/x&amp;y</Key><Size>100000000</Size></Contents><Contents><Key>sccache/rust/c</Key><Size>100000000</Size></Contents></ListBucketResult>"#,
        )?;
        assert_eq!(first.next.as_deref(), Some("a&b+/="));
        assert_eq!(first.objects[1].key, "cache/x&y");
        let last = parse_page(
            r#"<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>pack/assets-mc1.21.1.tar.zst</Key><Size>1000000000</Size></Contents><Contents><Key>sccache/cpp/c</Key><Size>200000000</Size></Contents><Contents><Key>misc/file</Key><Size>100000000</Size></Contents></ListBucketResult>"#,
        )?;
        assert!(last.next.is_none());
        let mut usage = Usage::new();
        for object in first.objects.into_iter().chain(last.objects) {
            usage.add(object);
        }
        let report = usage.report();
        assert_eq!(report.total_bytes, 2_000_000_000);
        assert_eq!(report.total_objects, 6);
        assert_eq!(report.used_pct, 20.0);
        assert_eq!(
            report
                .prefixes
                .iter()
                .map(|prefix| prefix.prefix.as_str())
                .collect::<Vec<_>>(),
            ["pack/", "cache/", "sccache/rust/", "sccache/cpp/", "other/"]
        );
        assert_eq!(report.prefixes[0].pct_of_used, 75.0);
        assert_eq!(report.prefixes[0].pct_of_quota, 15.0);
        assert_eq!(report.packs[0].fingerprint_or_key, "mc1.21.1");
        assert!(report.packs[1].last_modified.is_some());
        assert!(
            parse_page("<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>")
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn fresh_cache_needs_no_network_and_excludes_sensitive_pack_names() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("r2.json");
        let creds = credentials();
        let mut usage = Usage::new();
        usage.add(Object {
            key: "pack/warmpack-sample-bucket.tar.zst".into(),
            size: Some(100),
            last_modified: None,
        });
        let mut report = usage.report();
        keep_public_packs(&mut report, &creds);
        write_json_atomic_fast(&path, &report)?;
        assert!(!std::fs::read_to_string(&path)?.contains("sample-bucket"));
        let cached = fetch_r2_usage(&creds, &path, 300, false).await?;
        assert!(cached.from_cache);
        assert_eq!(cached.total_bytes, 100);
        Ok(())
    }

    #[tokio::test]
    async fn parallel_prefix_scan_and_empty_bucket_probe_and_stale_fallback() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or_default();
                let body = if first_line.contains("max-keys=1") && !first_line.contains("max-keys=1000") {
                    "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>"
                } else if first_line.contains("prefix=pack%2F") {
                    "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>pack/assets-mc1.21.1.tar.zst</Key><Size>1000</Size></Contents></ListBucketResult>"
                } else if first_line.contains("prefix=cache%2F") {
                    "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>cache/a</Key><Size>200</Size></Contents></ListBucketResult>"
                } else if first_line.contains("prefix=sccache%2Frust%2F") {
                    "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>sccache/rust/r</Key><Size>300</Size></Contents></ListBucketResult>"
                } else if first_line.contains("prefix=sccache%2Fcpp%2F") {
                    "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>"
                } else if first_line.contains("prefix=sccache%2F") && first_line.contains("delimiter=%2F") {
                    "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>sccache/direct</Key><Size>50</Size></Contents><CommonPrefixes><Prefix>sccache/rust/</Prefix></CommonPrefixes><CommonPrefixes><Prefix>sccache/zig/</Prefix></CommonPrefixes></ListBucketResult>"
                } else if first_line.contains("prefix=sccache%2Fzig%2F") {
                    "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>sccache/zig/z</Key><Size>75</Size></Contents></ListBucketResult>"
                } else if first_line.contains("delimiter=%2F") {
                    "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>root.txt</Key><Size>25</Size></Contents><CommonPrefixes><Prefix>pack/</Prefix></CommonPrefixes><CommonPrefixes><Prefix>cache/</Prefix></CommonPrefixes><CommonPrefixes><Prefix>sccache/</Prefix></CommonPrefixes></ListBucketResult>"
                } else {
                    "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let creds = R2Credentials {
            endpoint: SecretValue::new(format!("http://{addr}")),
            bucket: SecretValue::new("demo-bucket"),
            access_key_id: SecretValue::new("KEY"),
            secret_access_key: SecretValue::new("SECRET"),
            cache_token: None,
            cc_key: None,
        };
        let http = client()?;
        assert!(probe_bucket_reachable(&http, &creds).await?);
        let dir = tempfile::tempdir()?;
        let cache = dir.path().join("r2.json");
        let report = fetch_with_client(&http, &creds, &cache, 300, true).await?;
        server.await?;
        assert_eq!(report.total_objects, 6);
        assert_eq!(report.total_bytes, 1650);
        // other/ includes root.txt (25) + sccache/direct (50) + sccache/zig/z (75) = 150
        let other = report.prefixes.iter().find(|p| p.prefix == "other/").unwrap();
        assert_eq!(other.bytes, 150);
        assert_eq!(other.objects, 3);

        // Stale cache fallback when server is gone and ttl=0.
        let stale = fetch_with_client(&http, &creds, &cache, 0, false).await?;
        assert!(stale.from_cache);
        assert!(stale.warning.is_some());
        assert_eq!(stale.total_bytes, 1650);
        Ok(())
    }
}

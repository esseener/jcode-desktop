//! Read-only public release metadata and platform release assets.
use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use std::{borrow::Cow, io::Read, time::Duration};

/// Chinese edition release channel.
pub const PUBLIC_RELEASES: &str = "https://github.com/esseener/jcode-desktop/releases/download";

/// Optional base URL override for staging or local release tests.
pub const RELEASES_URL_ENV: &str = "JCODE_DESKTOP_RELEASES_URL";

/// Optional comma-separated mirror base URLs, tried in order after the
/// primary channel when a metadata or asset fetch fails.
pub const RELEASES_MIRRORS_ENV: &str = "JCODE_DESKTOP_RELEASES_MIRRORS";

fn allowed_release_base(raw: &str) -> bool {
    let Some((scheme, rest)) = raw.split_once("://") else {
        return false;
    };
    if rest.trim_matches('/').is_empty() || rest.chars().any(char::is_whitespace) {
        return false;
    }
    if scheme.eq_ignore_ascii_case("https") {
        return true;
    }
    if scheme.eq_ignore_ascii_case("http") {
        let authority = rest.split('/').next().unwrap_or_default();
        let host = authority.split(':').next().unwrap_or_default();
        return host.eq_ignore_ascii_case("127.0.0.1") || host.eq_ignore_ascii_case("localhost");
    }
    false
}

fn resolve_releases_base_url(configured: Option<&str>) -> Cow<'static, str> {
    let Some(raw) = configured.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Cow::Borrowed(PUBLIC_RELEASES);
    };
    if !allowed_release_base(raw) {
        return Cow::Borrowed(PUBLIC_RELEASES);
    }
    let base = raw.trim_end_matches('/');
    if !allowed_release_base(base) {
        return Cow::Borrowed(PUBLIC_RELEASES);
    }
    Cow::Owned(base.to_owned())
}

/// Release base URL used for both metadata checks and asset downloads.
/// `JCODE_DESKTOP_RELEASES_URL` may override it with an HTTPS URL, or plain
/// HTTP on loopback for local tests; empty or unsafe values fall back to the
/// public channel.
pub fn releases_base_url() -> Cow<'static, str> {
    resolve_releases_base_url(std::env::var(RELEASES_URL_ENV).ok().as_deref())
}

/// Ordered release bases to try: the primary channel first, then each
/// valid, de-duplicated mirror from `JCODE_DESKTOP_RELEASES_MIRRORS`.
/// Mirrors must pass the same `allowed_release_base` check as the primary
/// override (HTTPS, plus loopback HTTP for local tests); anything else is
/// silently skipped so a hostile or malformed environment cannot downgrade
/// the channel.
pub fn candidate_releases_base_urls() -> Vec<String> {
    candidate_releases_base_urls_from(
        std::env::var(RELEASES_MIRRORS_ENV).ok().as_deref(),
        releases_base_url().into_owned(),
    )
}

fn candidate_releases_base_urls_from(mirrors: Option<&str>, primary: String) -> Vec<String> {
    let primary = primary.trim_end_matches('/').to_owned();
    let mut candidates = vec![primary];
    let Some(mirrors) = mirrors else {
        return candidates;
    };
    for raw in mirrors.split(',') {
        let candidate = raw.trim().trim_end_matches('/');
        if candidate.is_empty() || !allowed_release_base(candidate) {
            continue;
        }
        if !candidates.iter().any(|seen| seen == candidate) {
            candidates.push(candidate.to_owned());
        }
    }
    candidates
}

pub fn parse_version(text: &str) -> Result<Version> {
    let text = text
        .strip_prefix("desktop-v")
        .or_else(|| text.strip_prefix('v'))
        .unwrap_or(text);
    let version = Version::parse(text).context("Invalid desktop release version")?;
    ensure!(
        version.build.is_empty(),
        "Desktop release versions with build metadata are not supported"
    );
    Ok(version)
}

/// Whether `latest` should replace `running`. Build metadata never counts.
pub fn is_newer(latest: &Version, running: &Version) -> bool {
    latest.cmp_precedence(running).is_gt()
}

fn parse_metadata(bytes: &[u8]) -> Result<Version> {
    let metadata: serde_json::Value =
        serde_json::from_slice(bytes).context("Invalid public latest desktop release metadata")?;
    let tag = metadata["tag_name"]
        .as_str()
        .context("Latest release metadata has no tag_name")?;
    let version = parse_version(
        tag.strip_prefix("desktop-v")
            .context("Unexpected desktop release tag")?,
    )?;
    ensure!(
        tag == format!("desktop-v{version}"),
        "Noncanonical desktop release tag"
    );
    Ok(version)
}

pub(crate) fn client(user_agent: &str, timeout: Duration) -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .user_agent(user_agent)
        .connect_timeout(Duration::from_secs(15))
        .timeout(timeout)
        // Keep HTTPS mandatory unless a loopback HTTP base (primary test
        // override or loopback mirror) is among the candidates.
        .https_only(
            !candidate_releases_base_urls()
                .iter()
                .any(|base| base.starts_with("http://")),
        )
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()?)
}

/// Fetch metadata only. No assets, file writes, installer, or platform callbacks.
/// Tries each candidate base in order; the metadata is still fully parsed
/// and validated by `fetch` before a result is accepted.
pub fn latest() -> Result<Version> {
    let client = client("Jcode-Desktop-Release-Check", Duration::from_secs(20))?;
    let mut last_error: Option<anyhow::Error> = None;
    for base in candidate_releases_base_urls() {
        match fetch(&client, &format!("{base}/desktop-latest/latest.json")) {
            Ok(version) => return Ok(version),
            Err(error) => last_error = Some(error),
        }
    }
    match last_error {
        Some(error) => Err(error),
        None => bail!("No release candidate URLs configured"),
    }
}

fn fetch(client: &reqwest::blocking::Client, url: &str) -> Result<Version> {
    let response = client
        .get(url)
        .send()
        .context("Checking latest desktop release")?
        .error_for_status()
        .context("Latest desktop release request failed")?;
    const LIMIT: u64 = 1024 * 1024;
    ensure!(
        response.content_length().is_none_or(|size| size <= LIMIT),
        "Release metadata exceeds safety size limit"
    );
    let mut bytes = Vec::new();
    response
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .context("Reading latest desktop release")?;
    ensure!(
        bytes.len() as u64 <= LIMIT,
        "Release metadata exceeds safety size limit"
    );
    parse_metadata(&bytes)
}

/// The published package for one operating system and architecture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Target {
    pub platform: &'static str,
    pub architecture: &'static str,
    pub checksum_manifest: &'static str,
    pub zip: bool,
}

impl Target {
    pub fn current() -> Result<Self> {
        Self::for_platform(std::env::consts::OS, std::env::consts::ARCH)
    }

    pub fn for_platform(os: &str, architecture: &str) -> Result<Self> {
        let (platform, architecture, checksum_manifest, zip) = match (os, architecture) {
            ("linux", "x86_64") => ("linux", "x86_64", "SHA256SUMS-linux", false),
            ("linux", "aarch64") => ("linux", "aarch64", "SHA256SUMS-linux-aarch64", false),
            ("freebsd", "x86_64") => ("freebsd", "x86_64", "SHA256SUMS-freebsd-x86_64", false),
            ("windows", "x86_64") => ("windows", "x86_64", "SHA256SUMS-windows", true),
            ("windows", "aarch64") => ("windows", "aarch64", "SHA256SUMS-windows-aarch64", true),
            _ => bail!(
                "Automatic desktop updates do not support {os} (unsupported architecture: {architecture})"
            ),
        };
        Ok(Self {
            platform,
            architecture,
            checksum_manifest,
            zip,
        })
    }

    /// The archive's single top-level directory and the asset file name.
    pub fn archive_names(&self, version: &Version) -> (String, String) {
        let root = format!("Jcode-{version}-{}-{}", self.platform, self.architecture);
        let asset = format!("{root}.{}", if self.zip { "zip" } else { "tar.gz" });
        (root, asset)
    }

    pub fn executable(&self) -> &'static str {
        if self.zip {
            "jcode-desktop.exe"
        } else {
            "jcode-desktop"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn metadata_fetch_is_read_only_and_reports_network_errors() {
        for (status, body, expected) in [
            ("200 OK", r#"{"tag_name":"desktop-v0.1.0-beta.10"}"#, true),
            ("503 Unavailable", "offline", false),
            ("200 OK", "malformed", false),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/latest.json", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut request = [0; 4096];
                let count = stream.read(&mut request).unwrap();
                assert!(
                    std::str::from_utf8(&request[..count])
                        .unwrap()
                        .starts_with("GET /latest.json HTTP/1.1")
                );
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            });
            let client = reqwest::blocking::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap();
            assert_eq!(fetch(&client, &url).is_ok(), expected);
            server.join().unwrap();
        }
    }

    #[test]
    fn public_metadata_requires_canonical_desktop_tag() {
        assert_eq!(
            parse_metadata(br#"{"tag_name":"desktop-v0.1.0-beta.10"}"#).unwrap(),
            Version::parse("0.1.0-beta.10").unwrap()
        );
        for bytes in [
            br#"{}"#.as_slice(),
            br#"{"tag_name":"v0.1.0"}"#,
            br#"{"tag_name":"desktop-vv0.1.0"}"#,
            br#"{"tag_name":"desktop-v0.1.0+foo"}"#,
            br#"{"tag_name":"desktop-v../evil"}"#,
            b"not json",
        ] {
            assert!(parse_metadata(bytes).is_err());
        }
    }

    #[test]
    fn semantic_versions_order_prereleases_numerically() {
        assert!(
            parse_version("0.1.0-beta.10").unwrap()
                > parse_version("desktop-v0.1.0-beta.9").unwrap()
        );
        assert!(parse_version("v0.1.0").unwrap() > parse_version("0.1.0-beta.99").unwrap());
        for version in ["../0.1.0", "0.1.0/evil", "0.1.0+ambiguous", "latest"] {
            assert!(parse_version(version).is_err());
        }
    }

    #[test]
    fn published_asset_names_match_every_supported_package() {
        let version = Version::parse("0.5.1").unwrap();
        for (os, arch, asset, sums) in [
            (
                "linux",
                "x86_64",
                "Jcode-0.5.1-linux-x86_64.tar.gz",
                "SHA256SUMS-linux",
            ),
            (
                "linux",
                "aarch64",
                "Jcode-0.5.1-linux-aarch64.tar.gz",
                "SHA256SUMS-linux-aarch64",
            ),
            (
                "freebsd",
                "x86_64",
                "Jcode-0.5.1-freebsd-x86_64.tar.gz",
                "SHA256SUMS-freebsd-x86_64",
            ),
            (
                "windows",
                "x86_64",
                "Jcode-0.5.1-windows-x86_64.zip",
                "SHA256SUMS-windows",
            ),
            (
                "windows",
                "aarch64",
                "Jcode-0.5.1-windows-aarch64.zip",
                "SHA256SUMS-windows-aarch64",
            ),
        ] {
            let target = Target::for_platform(os, arch).unwrap();
            let (root, name) = target.archive_names(&version);
            assert_eq!(name, asset);
            assert!(asset.starts_with(&root));
            assert_eq!(target.checksum_manifest, sums);
        }
    }

    #[test]
    fn release_source_defaults_to_esseener_and_honors_safe_overrides() {
        assert_eq!(
            PUBLIC_RELEASES,
            "https://github.com/esseener/jcode-desktop/releases/download"
        );
        assert!(PUBLIC_RELEASES.contains("/esseener/jcode-desktop/"));
        for configured in [None, Some(""), Some("   ")] {
            assert_eq!(resolve_releases_base_url(configured), PUBLIC_RELEASES);
        }
        assert_eq!(
            resolve_releases_base_url(Some("https://releases.example.com/jcode///")),
            "https://releases.example.com/jcode"
        );
        assert_eq!(
            resolve_releases_base_url(Some(" http://127.0.0.1:8787/releases/ ")),
            "http://127.0.0.1:8787/releases"
        );
        assert_eq!(
            resolve_releases_base_url(Some("http://localhost:9000")),
            "http://localhost:9000"
        );
        for unsafe_value in [
            "http://example.com/releases",
            "http://127.0.0.1.evil.example/releases",
            "ftp://releases.example.com",
            "https://",
            "https:///",
            "https://releases.example.com/with space",
            "/relative/path",
        ] {
            assert_eq!(
                resolve_releases_base_url(Some(unsafe_value)),
                PUBLIC_RELEASES,
                "{unsafe_value:?} must fall back to the public channel"
            );
        }
    }

    #[test]
    fn mirror_candidates_keep_primary_first_and_filter_unsafe_values() {
        assert_eq!(RELEASES_MIRRORS_ENV, "JCODE_DESKTOP_RELEASES_MIRRORS");
        let primary = PUBLIC_RELEASES.to_string();
        // No mirrors: just the primary.
        assert_eq!(
            candidate_releases_base_urls_from(None, primary.clone()),
            [primary.clone()]
        );
        assert_eq!(
            candidate_releases_base_urls_from(Some(""), primary.clone()),
            [primary.clone()]
        );
        // Valid HTTPS mirrors append in order, trailing slashes trimmed.
        assert_eq!(
            candidate_releases_base_urls_from(
                Some("https://mirror-a.example/releases/, https://mirror-b.example/r"),
                primary.clone(),
            ),
            vec![
                primary.clone(),
                "https://mirror-a.example/releases".to_string(),
                "https://mirror-b.example/r".to_string()
            ]
        );
        // Duplicates of the primary or of each other are dropped.
        assert_eq!(
            candidate_releases_base_urls_from(
                Some(&format!(
                    "{primary}/,https://mirror-a.example/r/, https://mirror-a.example/r"
                )),
                primary.clone(),
            ),
            vec![primary.clone(), "https://mirror-a.example/r".to_string()]
        );
        // Non-HTTPS, non-loopback, malformed and unsafe values never appear.
        for bad in [
            "http://example.com/releases",
            "http://127.0.0.1.evil.example/releases",
            "ftp://mirror.example/r",
            "https://",
            "https://mirror.example/with space",
            "/relative/path",
            "mirror.example/r",
        ] {
            assert_eq!(
                candidate_releases_base_urls_from(Some(bad), primary.clone()),
                [primary.clone()],
                "{bad:?} must be filtered out"
            );
        }
        // The loopback exception from allowed_release_base still applies.
        assert_eq!(
            candidate_releases_base_urls_from(Some("http://127.0.0.1:8787/r"), primary.clone()),
            vec![primary.clone(), "http://127.0.0.1:8787/r".to_string()]
        );
    }

    #[test]
    fn unsupported_platforms_are_rejected() {
        for (os, arch) in [
            ("linux", "x86"),
            ("linux", "arm64"),
            ("macos", "aarch64"),
            ("linux", "../x86_64"),
        ] {
            let error = Target::for_platform(os, arch).unwrap_err();
            assert!(error.to_string().contains("unsupported architecture"));
        }
    }
}

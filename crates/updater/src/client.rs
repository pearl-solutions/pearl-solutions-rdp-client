//! HTTPS requests to GitHub: latest release and notes, checksum file,
//! archive.

use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::redirect::{Attempt, Policy};
use reqwest::{Client, Response, StatusCode, Url};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::{
    MAX_API_BYTES, MAX_ARCHIVE_BYTES, MAX_LIST_BYTES, MAX_SUMS_BYTES, NOTES_RELEASES, PRODUCT, Platform,
    REPOSITORY, Release, ReleaseNotes, SUMS_FILE, UpdateError, Version, checksum_for, parse_latest_release,
    parse_release_notes,
};

/// Where releases are looked up and downloaded from.
#[derive(Debug, Clone)]
pub struct Endpoints {
    /// GitHub API base URL.
    api: String,
    /// Base URL of release downloads.
    downloads: String,
    /// Repository (`owner/name`).
    repository: String,
    /// Plain HTTP to the endpoints' own host (tests only).
    local: bool,
}

impl Endpoints {
    /// The public GitHub endpoints for [`REPOSITORY`].
    pub fn github() -> Self {
        Self {
            api: "https://api.github.com".to_owned(),
            downloads: "https://github.com".to_owned(),
            repository: REPOSITORY.to_owned(),
            local: false,
        }
    }

    /// A local test server (`http://127.0.0.1:<port>`) serving both the
    /// API and the downloads.
    #[cfg(test)]
    pub(crate) fn local(base: &str) -> Self {
        Self {
            api: base.to_owned(),
            downloads: base.to_owned(),
            repository: REPOSITORY.to_owned(),
            local: true,
        }
    }

    /// Whether a request or redirect may go to `url`: HTTPS to GitHub
    /// hosts only (or the local test server).
    fn allows(&self, url: &Url) -> bool {
        if self.local {
            let base = Url::parse(&self.api).ok();
            return base.is_some_and(|base| base.host_str() == url.host_str() && base.port() == url.port());
        }
        url.scheme() == "https"
            && url.host_str().is_some_and(|host| {
                host == "github.com" || host == "api.github.com" || host.ends_with(".githubusercontent.com")
            })
    }
}

/// Checks for and downloads updates.
#[derive(Debug, Clone)]
pub struct Updater {
    client: Client,
    endpoints: Endpoints,
    current: Version,
}

impl Updater {
    /// Creates an updater for the running `current` version.
    pub fn new(current: Version, endpoints: Endpoints) -> Result<Self, UpdateError> {
        let policy_endpoints = endpoints.clone();
        let policy = Policy::custom(move |attempt: Attempt| {
            if attempt.previous().len() >= 5 {
                attempt.error("too many redirects")
            } else if policy_endpoints.allows(attempt.url()) {
                attempt.follow()
            } else {
                attempt.error("redirect to an unexpected host")
            }
        });
        let client = Client::builder()
            .user_agent(format!("{PRODUCT}/{current}"))
            .https_only(!endpoints.local)
            .redirect(policy)
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(60))
            .build()
            .map_err(network)?;
        Ok(Self {
            client,
            endpoints,
            current,
        })
    }

    /// Version this updater compares releases with.
    pub fn current(&self) -> &Version {
        &self.current
    }

    /// The latest published release, when it is newer than the running
    /// version, with its notes when they can be fetched.
    pub async fn latest_release(&self) -> Result<Option<Release>, UpdateError> {
        let response = self.api("releases/latest").await?;
        let mut release = match response.status() {
            // No published release yet.
            StatusCode::NOT_FOUND => return Ok(None),
            status if status.is_success() => {
                let body = read_limited(response, MAX_API_BYTES, "release information").await?;
                match parse_latest_release(&body, &self.endpoints.repository, &self.current)? {
                    Some(release) => release,
                    None => return Ok(None),
                }
            }
            status => return Err(UpdateError::Status(status.as_u16())),
        };
        // The notes are optional: without them, the update is still offered.
        // A short timeout of its own: a stalled list must not hold the offer.
        match tokio::time::timeout(Duration::from_secs(10), self.release_notes(&release.version)).await {
            Ok(Ok(notes)) => release.notes = notes,
            Ok(Err(err)) => tracing::debug!(%err, "release notes unavailable"),
            Err(_) => tracing::debug!("release notes timed out"),
        }
        Ok(Some(release))
    }

    /// Notes of the published releases after the running version up to
    /// `offered`.
    async fn release_notes(&self, offered: &Version) -> Result<Vec<ReleaseNotes>, UpdateError> {
        let response = self.api(&format!("releases?per_page={NOTES_RELEASES}")).await?;
        if !response.status().is_success() {
            return Err(UpdateError::Status(response.status().as_u16()));
        }
        let body = read_limited(response, MAX_LIST_BYTES, "release list").await?;
        parse_release_notes(&body, &self.current, offered)
    }

    /// GET of `/repos/<repository>/<path>` on the GitHub API.
    async fn api(&self, path: &str) -> Result<Response, UpdateError> {
        let url = format!(
            "{}/repos/{}/{path}",
            self.endpoints.api, self.endpoints.repository
        );
        self.get(&url)?
            .header("Accept", "application/vnd.github+json")
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(network)
    }

    /// Downloads the archive of `platform` for `release` into `dir` and
    /// checks it against the release's `SHA256SUMS.txt`. `progress` gets the
    /// bytes received and the total when known. Returns the archive path.
    pub async fn download(
        &self,
        release: &Release,
        platform: Platform,
        dir: &Path,
        progress: &(dyn Fn(u64, Option<u64>) + Send + Sync),
    ) -> Result<PathBuf, UpdateError> {
        let base = format!(
            "{}/{}/releases/download/{}",
            self.endpoints.downloads, self.endpoints.repository, release.tag
        );
        let sums = self.fetch(&format!("{base}/{SUMS_FILE}")).await?;
        let sums = read_limited(sums, MAX_SUMS_BYTES, "checksum file").await?;
        let sums = String::from_utf8(sums).map_err(|_| UpdateError::Malformed("checksum file"))?;
        let name = platform.asset_name(&release.version);
        let expected = checksum_for(&sums, &name).map_err(|err| match err {
            UpdateError::NoAsset(_) => UpdateError::NoAsset(platform.to_string()),
            other => other,
        })?;

        let mut response = self.fetch(&format!("{base}/{name}")).await?;
        let total = response.content_length();
        if total.is_some_and(|total| total > MAX_ARCHIVE_BYTES) {
            return Err(UpdateError::TooLarge("archive"));
        }
        tokio::fs::create_dir_all(dir).await?;
        let part = dir.join(format!("{name}.part"));
        let mut file = tokio::fs::File::create(&part).await?;
        let mut hasher = Sha256::new();
        let mut done: u64 = 0;
        let result: Result<(), UpdateError> = async {
            while let Some(chunk) = response.chunk().await.map_err(network)? {
                done += chunk.len() as u64;
                if done > MAX_ARCHIVE_BYTES {
                    return Err(UpdateError::TooLarge("archive"));
                }
                hasher.update(&chunk);
                file.write_all(&chunk).await?;
                progress(done, total);
            }
            file.flush().await?;
            file.sync_all().await?;
            Ok(())
        }
        .await;
        drop(file);
        let verified = result.and_then(|()| {
            if hasher.finalize().as_slice() == expected {
                Ok(())
            } else {
                Err(UpdateError::Checksum)
            }
        });
        if let Err(err) = verified {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(err);
        }
        let archive = dir.join(&name);
        tokio::fs::rename(&part, &archive).await?;
        Ok(archive)
    }

    fn get(&self, url: &str) -> Result<reqwest::RequestBuilder, UpdateError> {
        let parsed = Url::parse(url).map_err(|_| UpdateError::Malformed("address"))?;
        if !self.endpoints.allows(&parsed) {
            return Err(UpdateError::Malformed("address"));
        }
        Ok(self.client.get(parsed))
    }

    /// GET that must succeed.
    async fn fetch(&self, url: &str) -> Result<Response, UpdateError> {
        let response = self.get(url)?.send().await.map_err(network)?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Err(UpdateError::NoAsset(
                url.rsplit('/').next().unwrap_or_default().to_owned(),
            ));
        }
        if !status.is_success() {
            return Err(UpdateError::Status(status.as_u16()));
        }
        Ok(response)
    }
}

fn network(err: reqwest::Error) -> UpdateError {
    let message = if err.is_timeout() {
        "the request timed out".to_owned()
    } else if err.is_connect() {
        "no connection".to_owned()
    } else {
        err.without_url().to_string()
    };
    UpdateError::Network(message)
}

/// Reads a whole body of at most `max` bytes.
async fn read_limited(mut response: Response, max: u64, what: &'static str) -> Result<Vec<u8>, UpdateError> {
    if response.content_length().is_some_and(|len| len > max) {
        return Err(UpdateError::TooLarge(what));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if body.len() as u64 + chunk.len() as u64 > max {
            return Err(UpdateError::TooLarge(what));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// Minimal HTTP/1.1 server: path -> (status, body). Unknown paths 404.
    async fn serve(routes: HashMap<String, (u16, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let routes = Arc::new(routes);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buf = [0u8; 4096];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => request.extend_from_slice(&buf[..n]),
                        }
                    }
                    let line = String::from_utf8_lossy(&request);
                    let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    let (status, body) = routes.get(&path).cloned().unwrap_or((404, b"{}".to_vec()));
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                });
            }
        });
        base
    }

    fn release(version: &str) -> Release {
        let version = Version::parse(version).expect("version");
        Release {
            tag: format!("v{version}"),
            page_url: String::new(),
            version,
            notes: Vec::new(),
        }
    }

    fn sha_hex(data: &[u8]) -> String {
        Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
    }

    const PLATFORM: Platform = Platform {
        os: "linux",
        arch: "x86_64",
    };

    fn download_routes(archive: &[u8], sums: String) -> HashMap<String, (u16, Vec<u8>)> {
        let base = format!("/{REPOSITORY}/releases/download/v1.2.0");
        HashMap::from([
            (format!("{base}/{SUMS_FILE}"), (200, sums.into_bytes())),
            (
                format!("{base}/{}", PLATFORM.asset_name(&Version::new(1, 2, 0))),
                (200, archive.to_vec()),
            ),
        ])
    }

    fn updater(base: &str) -> Updater {
        Updater::new(Version::new(1, 0, 0), Endpoints::local(base)).expect("updater")
    }

    #[tokio::test]
    async fn latest_release_is_offered_when_newer() {
        let path = format!("/repos/{REPOSITORY}/releases/latest");
        let json = format!(
            r#"{{"tag_name":"v1.2.0","html_url":"https://github.com/{REPOSITORY}/releases/tag/v1.2.0"}}"#
        );
        let base = serve(HashMap::from([(path, (200, json.into_bytes()))])).await;
        let release = updater(&base)
            .latest_release()
            .await
            .expect("check")
            .expect("newer");
        assert_eq!(release.version, Version::new(1, 2, 0));
    }

    #[tokio::test]
    async fn notes_come_with_the_release_and_are_optional() {
        let latest = format!("/repos/{REPOSITORY}/releases/latest");
        let list = format!("/repos/{REPOSITORY}/releases?per_page={NOTES_RELEASES}");
        let json = br#"{"tag_name":"v1.2.0","html_url":"x"}"#.to_vec();
        let notes = br#"[{"tag_name":"v1.2.0","body":"- two"},{"tag_name":"v1.1.0","body":"- one"},
            {"tag_name":"v1.0.0","body":"- running"}]"#
            .to_vec();
        let base = serve(HashMap::from([
            (latest.clone(), (200, json.clone())),
            (list.clone(), (200, notes)),
        ]))
        .await;
        let release = updater(&base)
            .latest_release()
            .await
            .expect("check")
            .expect("newer");
        let seen: Vec<_> = release
            .notes
            .iter()
            .map(|n| (n.version.to_string(), n.text.as_str()))
            .collect();
        assert_eq!(
            seen,
            [("1.2.0".to_owned(), "- two"), ("1.1.0".to_owned(), "- one")]
        );

        // A missing, failing, malformed or oversized list still offers the
        // update, without notes.
        for answer in [
            None,
            Some((500, b"oops".to_vec())),
            Some((200, b"not json".to_vec())),
            Some((200, vec![b' '; MAX_LIST_BYTES as usize + 1])),
        ] {
            let mut routes = HashMap::from([(latest.clone(), (200, json.clone()))]);
            if let Some(answer) = answer {
                routes.insert(list.clone(), answer);
            }
            let base = serve(routes).await;
            let release = updater(&base)
                .latest_release()
                .await
                .expect("check")
                .expect("newer");
            assert_eq!(release.version, Version::new(1, 2, 0));
            assert!(release.notes.is_empty());
        }
    }

    #[tokio::test]
    async fn no_release_and_errors() {
        let base = serve(HashMap::new()).await;
        assert_eq!(
            updater(&base).latest_release().await.expect("404 is no release"),
            None
        );

        let path = format!("/repos/{REPOSITORY}/releases/latest");
        let base = serve(HashMap::from([(path.clone(), (500, b"oops".to_vec()))])).await;
        assert!(matches!(
            updater(&base).latest_release().await,
            Err(UpdateError::Status(500))
        ));

        let huge = vec![b' '; MAX_API_BYTES as usize + 1];
        let base = serve(HashMap::from([(path, (200, huge))])).await;
        assert!(matches!(
            updater(&base).latest_release().await,
            Err(UpdateError::TooLarge(_))
        ));
    }

    #[tokio::test]
    async fn archive_is_downloaded_and_verified() {
        let archive = b"archive bytes".to_vec();
        let sums = format!(
            "{}  {}\n",
            sha_hex(&archive),
            PLATFORM.asset_name(&Version::new(1, 2, 0))
        );
        let base = serve(download_routes(&archive, sums)).await;
        let dir = tempfile::tempdir().expect("dir");
        let seen = std::sync::Mutex::new(0u64);
        let path = updater(&base)
            .download(&release("1.2.0"), PLATFORM, dir.path(), &|done, _| {
                *seen.lock().expect("lock") = done;
            })
            .await
            .expect("download");
        assert_eq!(std::fs::read(&path).expect("read"), archive);
        assert_eq!(*seen.lock().expect("lock"), archive.len() as u64);
    }

    #[tokio::test]
    async fn checksum_mismatch_leaves_nothing() {
        let archive = b"tampered".to_vec();
        let sums = format!(
            "{}  {}\n",
            sha_hex(b"original"),
            PLATFORM.asset_name(&Version::new(1, 2, 0))
        );
        let base = serve(download_routes(&archive, sums)).await;
        let dir = tempfile::tempdir().expect("dir");
        let result = updater(&base)
            .download(&release("1.2.0"), PLATFORM, dir.path(), &|_, _| {})
            .await;
        assert!(matches!(result, Err(UpdateError::Checksum)));
        assert_eq!(std::fs::read_dir(dir.path()).expect("dir").count(), 0);
    }

    #[tokio::test]
    async fn missing_platform_build_is_reported() {
        let sums = format!("{}  other-platform.zip\n", "00".repeat(32));
        let base = serve(download_routes(b"x", sums)).await;
        let dir = tempfile::tempdir().expect("dir");
        let result = updater(&base)
            .download(&release("1.2.0"), PLATFORM, dir.path(), &|_, _| {})
            .await;
        assert!(matches!(result, Err(UpdateError::NoAsset(p)) if p == "linux-x86_64"));
    }

    #[tokio::test]
    async fn other_architecture_builds_are_never_downloaded() {
        let version = Version::new(1, 2, 0);
        let pairs = [("linux", "aarch64", "x86_64"), ("windows", "x86_64", "aarch64")];
        for (os, running, published) in pairs {
            let running = Platform::for_target(os, running).expect("running");
            let published = Platform::for_target(os, published).expect("published");
            let archive = b"other architecture".to_vec();
            let name = published.asset_name(&version);
            let sums = format!("{}  {name}\n", sha_hex(&archive));
            let base = format!("/{REPOSITORY}/releases/download/v1.2.0");
            let base = serve(HashMap::from([
                (format!("{base}/{SUMS_FILE}"), (200, sums.into_bytes())),
                (format!("{base}/{name}"), (200, archive)),
            ]))
            .await;
            let dir = tempfile::tempdir().expect("dir");
            let result = updater(&base)
                .download(&release("1.2.0"), running, dir.path(), &|_, _| {})
                .await;
            assert!(
                matches!(&result, Err(UpdateError::NoAsset(p)) if *p == running.to_string()),
                "{running}: {result:?}"
            );
            assert_eq!(std::fs::read_dir(dir.path()).expect("dir").count(), 0);
        }
    }

    #[test]
    fn only_github_hosts_over_https_are_allowed() {
        let github = Endpoints::github();
        for ok in [
            "https://github.com/a/b/releases/download/v1/x.zip",
            "https://api.github.com/repos/a/b/releases/latest",
            "https://objects.githubusercontent.com/x",
            "https://release-assets.githubusercontent.com/x",
        ] {
            assert!(github.allows(&Url::parse(ok).expect("url")), "{ok}");
        }
        for bad in [
            "http://github.com/x",
            "https://github.com.evil.example.test/x",
            "https://githubusercontent.com.example.test/x",
            "https://example.test/x",
        ] {
            assert!(!github.allows(&Url::parse(bad).expect("url")), "{bad}");
        }
    }
}

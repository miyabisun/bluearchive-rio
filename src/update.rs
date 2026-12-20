//! Updating the app from its GitHub Releases page, as Aoi (bluearchive-aoi) does: the latest
//! release's exe, checked against the SHA-256 published beside it, takes the running exe's
//! place, which is kept aside until the next start.
//!
//! The latest release is resolved from `/releases/latest` (redirect to `/releases/tag/vX.Y.Z`,
//! or redirect to `/releases` / HTTP 404 when no release is published yet) rather than GitHub's
//! REST API, avoiding unauthenticated rate limits.

use std::{
    fmt::Write as _,
    io::Read as _,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

/// Default GitHub repository URL.
pub const REPOSITORY: &str = "https://github.com/miyabisun/bluearchive-rio";
/// Optional environment variable that overrides `REPOSITORY` (active in release builds too).
pub const UPDATE_URL_ENV: &str = "BLUEARCHIVE_RIO_UPDATE_URL";
/// Release executable asset name and its accompanying SHA-256 suffix.
pub const ASSET: &str = "bluearchive-rio-x86_64-pc-windows-msvc.exe";
const SHA: &str = ".sha256";
/// The release exe is about 20 MB; a download past this is no release exe.
const MAX_EXE: u64 = 200 * 1024 * 1024;

/// An update to take: its version ("v0.2.8") and where its exe and the exe's SHA-256 are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub version: String,
    pub exe: String,
    pub sha: String,
}

/// Normalizes a repository base URL by trimming whitespace and trailing slashes.
pub fn normalize_repository(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Resolves a repository base URL from an optional override, falling back to `REPOSITORY`.
pub fn repository_from(override_url: Option<&str>) -> String {
    override_url
        .and_then(normalize_repository)
        .unwrap_or_else(|| REPOSITORY.to_owned())
}

/// Resolves the repository base URL from `BLUEARCHIVE_RIO_UPDATE_URL` or `REPOSITORY`.
pub fn repository() -> String {
    repository_from(std::env::var(UPDATE_URL_ENV).ok().as_deref())
}

/// A version's numbers ("v0.2.8" or "0.2.8" is [0, 2, 8]).
fn numbers(version: &str) -> Option<Vec<u64>> {
    let body = version.strip_prefix('v').unwrap_or(version);
    body.split('.')
        .map(|part| {
            (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
                .then(|| part.parse().ok())
                .flatten()
        })
        .collect()
}

/// Extracts the release tag from a resolved `/releases/tag/vX.Y.Z` URL strictly under `repository`.
pub fn tag_of_in<'a>(repository: &str, address: &'a str) -> Option<&'a str> {
    let base = normalize_repository(repository)?;
    let tag = address
        .strip_prefix(base.as_str())?
        .strip_prefix("/releases/tag/")?;
    (tag.starts_with('v') && numbers(tag).is_some()).then_some(tag)
}

/// Extracts the release tag from a resolved URL under the default `REPOSITORY`.
pub fn tag_of(address: &str) -> Option<&str> {
    tag_of_in(REPOSITORY, address)
}

/// Builds an `Update` under `repository` if `tag` is strictly newer than `current`.
pub fn update_of_in(repository: &str, tag: &str, current: &str) -> Option<Update> {
    let base = normalize_repository(repository)?;
    if numbers(tag)? <= numbers(current)? {
        return None;
    }
    let files = format!("{base}/releases/download/{tag}");
    Some(Update {
        version: tag.to_owned(),
        exe: format!("{files}/{ASSET}"),
        sha: format!("{files}/{ASSET}{SHA}"),
    })
}

/// Builds an `Update` under the default `REPOSITORY` if `tag` is strictly newer than `current`.
pub fn update_of(tag: &str, current: &str) -> Option<Update> {
    update_of_in(REPOSITORY, tag, current)
}

/// Whether `bytes` match the SHA-256 hex digest in the first whitespace-delimited token of `published`.
pub fn verified(bytes: &[u8], published: &str) -> bool {
    let hash = Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
    published
        .split_whitespace()
        .next()
        .is_some_and(|want| want.eq_ignore_ascii_case(&hash))
}

fn get(url: &str) -> Result<ureq::Response, String> {
    ureq::get(url)
        .set("User-Agent", "bluearchive-rio")
        .call()
        .map_err(|e| e.to_string())
}

/// Resolves the latest published release tag from `repository`'s `/releases/latest`.
/// Returns `Ok(None)` when no release is published yet (redirect to `/releases` or HTTP 404).
pub fn latest_in(repository: &str) -> Result<Option<String>, String> {
    let base = normalize_repository(repository).ok_or_else(|| "更新元 URL が空です".to_owned())?;
    let page = format!("{base}/releases/latest");
    let releases = format!("{base}/releases");
    match ureq::head(&page)
        .set("User-Agent", "bluearchive-rio")
        .call()
    {
        Ok(response) => {
            let resolved = response.get_url();
            if let Some(tag) = tag_of_in(&base, resolved) {
                Ok(Some(tag.to_owned()))
            } else if resolved.trim_end_matches('/') == releases {
                Ok(None)
            } else {
                Err(format!(
                    "公開されたリリースが見つかりません（{} へ転送）",
                    resolved
                ))
            }
        }
        Err(ureq::Error::Status(404, response))
            if response.get_url().trim_end_matches('/') == page =>
        {
            Ok(None)
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Resolves the latest published release tag from the configured repository.
pub fn latest() -> Result<Option<String>, String> {
    latest_in(&repository())
}

/// Where a previously running executable is kept aside while a new build takes its place.
pub fn aside(exe: &Path) -> PathBuf {
    exe.with_extension("old")
}

/// Downloads `update`'s exe, verifies its SHA-256, and replaces `exe` via `.new`/`.old` staging.
pub fn install_to(update: &Update, exe: &Path) -> Result<(), String> {
    let published = get(&update.sha)?.into_string().map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    get(&update.exe)?
        .into_reader()
        .take(MAX_EXE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_EXE {
        return Err("ダウンロードした実行ファイルのサイズが上限を超えています".to_owned());
    }
    if !verified(&bytes, &published) {
        return Err("ダウンロードした実行ファイルの SHA-256 がリリースと一致しません".to_owned());
    }
    let new = exe.with_extension("new");
    std::fs::write(&new, &bytes).map_err(|e| e.to_string())?;
    let old = aside(exe);
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(e.to_string());
    }
    if let Err(e) = std::fs::rename(&new, exe) {
        // Put the running exe back where it was.
        let _ = std::fs::rename(&old, exe);
        let _ = std::fs::remove_file(&new);
        return Err(e.to_string());
    }
    Ok(())
}

/// Downloads `update`'s exe, verifies its SHA-256, and replaces the currently running exe.
pub fn install(update: &Update) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    install_to(update, &exe)
}

/// Removes `old` once no process holds it open, retrying briefly while a prior instance exits.
fn remove_aside(old: &Path, attempts: usize, pause: std::time::Duration) -> bool {
    for attempt in 0..attempts {
        if !old.exists() || std::fs::remove_file(old).is_ok() {
            return true;
        }
        if attempt + 1 < attempts {
            std::thread::sleep(pause);
        }
    }
    !old.exists()
}

/// Removes the `.old` executable left beside the running binary after replacement.
pub fn clean_up() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let old = aside(&exe);
    if !old.exists() {
        return;
    }
    // The prior instance may still be finishing and holding its file handle: retry for a while.
    std::thread::spawn(move || {
        let _ = remove_aside(&old, 60, std::time::Duration::from_millis(500));
    });
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, ErrorKind, Write},
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::Duration,
    };

    use super::*;

    type Responder = Arc<dyn Fn(&str) -> (u16, Vec<(String, String)>, Vec<u8>) + Send + Sync>;

    struct TestServer {
        base: String,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl TestServer {
        fn start(responder: Responder) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind test listener");
            listener
                .set_nonblocking(true)
                .expect("set listener nonblocking");
            let addr = listener.local_addr().expect("local addr");
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    let (mut stream, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(_) => break,
                    };
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                    let mut request_line = String::new();
                    if reader.read_line(&mut request_line).is_err() {
                        continue;
                    }
                    let path = request_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_owned();
                    loop {
                        let mut header = String::new();
                        if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                            break;
                        }
                    }
                    let (status, headers, body) = responder(&path);
                    let reason = match status {
                        200 => "OK",
                        302 => "Found",
                        303 => "See Other",
                        404 => "Not Found",
                        500 => "Internal Server Error",
                        _ => "Status",
                    };
                    let mut response = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                        body.len()
                    );
                    for (name, value) in headers {
                        let _ = write!(response, "{name}: {value}\r\n");
                    }
                    response.push_str("\r\n");
                    let _ = stream.write_all(response.as_bytes());
                    if !request_line.starts_with("HEAD ") {
                        let _ = stream.write_all(&body);
                    }
                    let _ = stream.flush();
                }
            });
            Self {
                base: format!("http://{addr}"),
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    #[test]
    fn normalize_repository_trims_whitespace_and_trailing_slashes() {
        assert_eq!(
            normalize_repository("https://github.com/miyabisun/bluearchive-rio/"),
            Some("https://github.com/miyabisun/bluearchive-rio".to_owned())
        );
        assert_eq!(
            normalize_repository("  https://example.test/org/rio///  "),
            Some("https://example.test/org/rio".to_owned())
        );
        assert_eq!(normalize_repository(""), None);
        assert_eq!(normalize_repository("   ///  "), None);
    }

    #[test]
    fn repository_from_uses_normalized_override_or_default() {
        assert_eq!(repository_from(None), REPOSITORY);
        assert_eq!(repository_from(Some("")), REPOSITORY);
        assert_eq!(repository_from(Some("  ///  ")), REPOSITORY);
        assert_eq!(
            repository_from(Some("https://mirror.example/miyabisun/bluearchive-rio///")),
            "https://mirror.example/miyabisun/bluearchive-rio"
        );
    }

    #[test]
    fn tag_of_requires_exact_repository_prefix_and_rejects_other_repositories() {
        let page = |rest: &str| format!("{REPOSITORY}/releases{rest}");
        assert_eq!(tag_of(&page("/tag/v0.2.9")), Some("v0.2.9"));
        assert_eq!(tag_of(&page("")), None);
        assert_eq!(tag_of(&page("/latest")), None);
        assert_eq!(tag_of(&page("/tag/")), None);
        assert_eq!(tag_of(&page("/tag/nightly")), None);
        assert_eq!(tag_of(&page("/tag/v0.2.9/extra")), None);
        assert_eq!(tag_of(&page("/tag/v0.2.9?foo=1")), None);
        assert_eq!(tag_of(&page("/tag/v+0.2.9")), None);
        assert_eq!(
            tag_of("https://github.com/miyabisun/bluearchive-aoi/releases/tag/v9.0.0"),
            None
        );
        assert_eq!(
            tag_of("https://github.com/miyabisun/bluearchive-rio-evil/releases/tag/v9.0.0"),
            None
        );
        assert_eq!(
            tag_of("https://evil.example/miyabisun/bluearchive-rio/releases/tag/v9.0.0"),
            None
        );
        assert_eq!(
            tag_of_in(
                "https://custom.example/team/rio///",
                "https://custom.example/team/rio/releases/tag/v1.2.3"
            ),
            Some("v1.2.3")
        );
    }

    #[test]
    fn update_of_builds_github_asset_urls_for_newer_versions_only() {
        let update = update_of("v0.2.9", "0.2.8").expect("newer release");
        assert_eq!(update.version, "v0.2.9");
        let files = format!("{REPOSITORY}/releases/download/v0.2.9");
        assert_eq!(update.exe, format!("{files}/{ASSET}"));
        assert_eq!(update.sha, format!("{files}/{ASSET}.sha256"));
        assert!(update_of("v0.2.100", "0.2.99").is_some());
        assert_eq!(update_of("v0.2.8", "0.2.8"), None);
        assert_eq!(update_of("v0.2.7", "0.2.8"), None);

        let custom = update_of_in("https://mirror.example/rio/", "v0.3.0", "0.2.9")
            .expect("custom repository update");
        assert_eq!(
            custom.exe,
            format!("https://mirror.example/rio/releases/download/v0.3.0/{ASSET}")
        );
    }

    #[test]
    fn verified_checks_published_sha256_digest() {
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verified(b"abc", &format!("{hash}  {ASSET}\n")));
        assert!(verified(b"abc", &hash.to_uppercase()));
        assert!(!verified(b"abd", hash));
        assert!(!verified(b"abc", ""));
    }

    #[test]
    fn latest_in_follows_github_302_redirect_to_release_tag() {
        let server = TestServer::start(Arc::new(|path| match path {
            "/miyabisun/bluearchive-rio/releases/latest" => (
                302,
                vec![(
                    "Location".to_owned(),
                    "/miyabisun/bluearchive-rio/releases/tag/v0.2.9".to_owned(),
                )],
                Vec::new(),
            ),
            "/miyabisun/bluearchive-rio/releases/tag/v0.2.9" => (200, vec![], Vec::new()),
            _ => (404, vec![], Vec::new()),
        }));
        let repo = format!("{}/miyabisun/bluearchive-rio/", server.base);
        assert_eq!(latest_in(&repo), Ok(Some("v0.2.9".to_owned())));
    }

    #[test]
    fn latest_in_follows_303_redirect_with_relative_location() {
        let server = TestServer::start(Arc::new(|path| match path {
            "/miyabisun/bluearchive-rio/releases/latest" => (
                303,
                vec![(
                    "Location".to_owned(),
                    "/miyabisun/bluearchive-rio/releases/tag/v0.2.9".to_owned(),
                )],
                Vec::new(),
            ),
            "/miyabisun/bluearchive-rio/releases/tag/v0.2.9" => (200, vec![], Vec::new()),
            _ => (404, vec![], Vec::new()),
        }));
        let repo = format!("{}/miyabisun/bluearchive-rio/", server.base);
        assert_eq!(latest_in(&repo), Ok(Some("v0.2.9".to_owned())));
    }

    #[test]
    fn latest_in_treats_unpublished_releases_redirect_as_ok_none() {
        let server = TestServer::start(Arc::new(|path| match path {
            "/miyabisun/bluearchive-rio/releases/latest" => (
                302,
                vec![(
                    "Location".to_owned(),
                    "/miyabisun/bluearchive-rio/releases".to_owned(),
                )],
                Vec::new(),
            ),
            "/miyabisun/bluearchive-rio/releases" => (200, vec![], Vec::new()),
            _ => (404, vec![], Vec::new()),
        }));
        let repo = format!("{}/miyabisun/bluearchive-rio", server.base);
        assert_eq!(latest_in(&repo), Ok(None));
    }

    #[test]
    fn latest_in_treats_unpublished_404_as_ok_none() {
        let server = TestServer::start(Arc::new(|_path| (404, vec![], b"Not Found".to_vec())));
        let repo = format!("{}/miyabisun/bluearchive-rio", server.base);
        assert_eq!(latest_in(&repo), Ok(None));
    }

    #[test]
    fn latest_in_rejects_redirect_to_another_repository_releases_page() {
        let server = TestServer::start(Arc::new(|path| match path {
            "/miyabisun/bluearchive-rio/releases/latest" => (
                302,
                vec![(
                    "Location".to_owned(),
                    "/miyabisun/bluearchive-aoi/releases".to_owned(),
                )],
                Vec::new(),
            ),
            "/miyabisun/bluearchive-aoi/releases" => (200, vec![], Vec::new()),
            _ => (404, vec![], Vec::new()),
        }));
        let repo = format!("{}/miyabisun/bluearchive-rio", server.base);
        assert!(
            latest_in(&repo).is_err(),
            "redirect to another repo's /releases must be rejected"
        );
    }

    #[test]
    fn latest_in_rejects_redirect_to_another_repository() {
        let server = TestServer::start(Arc::new(|path| match path {
            "/miyabisun/bluearchive-rio/releases/latest" => (
                303,
                vec![(
                    "Location".to_owned(),
                    "/miyabisun/bluearchive-aoi/releases/tag/v9.0.0".to_owned(),
                )],
                Vec::new(),
            ),
            "/miyabisun/bluearchive-aoi/releases/tag/v9.0.0" => (200, vec![], Vec::new()),
            _ => (404, vec![], Vec::new()),
        }));
        let repo = format!("{}/miyabisun/bluearchive-rio", server.base);
        assert!(
            latest_in(&repo).is_err(),
            "redirect to another repo must be rejected"
        );
    }

    #[test]
    fn latest_in_rejects_redirect_to_prefix_collision_repository() {
        let server = TestServer::start(Arc::new(|path| match path {
            "/miyabisun/bluearchive-rio/releases/latest" => (
                303,
                vec![(
                    "Location".to_owned(),
                    "/miyabisun/bluearchive-rio-evil/releases/tag/v9.0.0".to_owned(),
                )],
                Vec::new(),
            ),
            "/miyabisun/bluearchive-rio-evil/releases/tag/v9.0.0" => (200, vec![], Vec::new()),
            _ => (404, vec![], Vec::new()),
        }));
        let repo = format!("{}/miyabisun/bluearchive-rio", server.base);
        assert!(
            latest_in(&repo).is_err(),
            "redirect to prefix-colliding repo must be rejected"
        );
    }

    #[test]
    fn latest_in_reports_server_errors() {
        let server = TestServer::start(Arc::new(|_path| (500, vec![], b"Error".to_vec())));
        let repo = format!("{}/miyabisun/bluearchive-rio", server.base);
        assert!(latest_in(&repo).is_err());
    }

    #[test]
    fn install_to_verifies_sha256_and_replaces_binary_with_old_backup() {
        let payload = b"new-rio-binary-v0.2.8".to_vec();
        let digest = Sha256::digest(&payload)
            .iter()
            .fold(String::new(), |mut hex, b| {
                let _ = write!(hex, "{b:02x}");
                hex
            });
        let sha_body = format!("{digest}  {ASSET}\n").into_bytes();
        let payload_clone = payload.clone();
        let server = TestServer::start(Arc::new(move |path| {
            if path.ends_with(".sha256") {
                (200, vec![], sha_body.clone())
            } else {
                (200, vec![], payload_clone.clone())
            }
        }));

        let dir = std::env::temp_dir().join(format!("rio-update-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let exe = dir.join("bluearchive-rio.exe");
        std::fs::write(&exe, b"old-rio-binary-v0.2.7").expect("write existing exe");

        let repo = format!("{}/miyabisun/bluearchive-rio", server.base);
        let update = update_of_in(&repo, "v0.2.8", "0.2.7").expect("update");
        install_to(&update, &exe).expect("install succeeds");

        assert_eq!(std::fs::read(&exe).expect("read new exe"), payload);
        assert_eq!(
            std::fs::read(aside(&exe)).expect("read .old backup"),
            b"old-rio-binary-v0.2.7"
        );
        assert!(!exe.with_extension("new").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_to_rejects_bad_sha256_without_touching_existing_binary() {
        let server = TestServer::start(Arc::new(|path| {
            if path.ends_with(".sha256") {
                (
                    200,
                    vec![],
                    format!(
                        "0000000000000000000000000000000000000000000000000000000000000000  {ASSET}\n"
                    )
                    .into_bytes(),
                )
            } else {
                (200, vec![], b"tampered-binary".to_vec())
            }
        }));

        let dir = std::env::temp_dir().join(format!("rio-update-badsha-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let exe = dir.join("bluearchive-rio.exe");
        std::fs::write(&exe, b"original-binary").expect("write original exe");

        let repo = format!("{}/miyabisun/bluearchive-rio", server.base);
        let update = update_of_in(&repo, "v0.2.8", "0.2.7").expect("update");
        assert!(install_to(&update, &exe).is_err());
        assert_eq!(std::fs::read(&exe).expect("read exe"), b"original-binary");
        assert!(!aside(&exe).exists());
        assert!(!exe.with_extension("new").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn aside_replaces_the_extension_with_old() {
        assert_eq!(
            aside(Path::new("C:/Programs/bluearchive-rio/bluearchive-rio.exe")),
            PathBuf::from("C:/Programs/bluearchive-rio/bluearchive-rio.old")
        );
    }

    #[test]
    fn remove_aside_deletes_an_existing_old_file_and_ignores_a_missing_one() {
        let dir = std::env::temp_dir().join(format!("rio-update-cleanup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let old = aside(&dir.join("bluearchive-rio.exe"));
        assert!(
            remove_aside(&old, 1, Duration::ZERO),
            "missing .old file is a clean no-op"
        );

        std::fs::write(&old, b"old-binary").expect("write dummy .old file");
        assert!(old.exists());
        assert!(
            remove_aside(&old, 3, Duration::from_millis(10)),
            "existing .old file is removed"
        );
        assert!(!old.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

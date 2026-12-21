//! HTTP fetcher for blocklist subscriptions: reqwest with rustls only.
//!
//! Security: the port takes a [`BlocklistUrl`], so the URL already passed the
//! domain SSRF guard (https, no private/loopback hosts, no userinfo). Redirect
//! targets are re-validated against the same guard, TLS verification is never
//! disabled, and the client is built with `https_only(true)`. The body is
//! streamed chunk by chunk to a hidden temp file under a hard byte cap, then
//! parsed line by line with one reused buffer and written to a second temp
//! file that is renamed over `list.txt`. Any failure removes the temp files
//! and leaves the previous list intact.

use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode};
use tokio::io::AsyncWriteExt;

use crate::application::blocklist_records::Validators;
use crate::application::blocklist_refresh::{FetchError, FetchOutcome, ListFetcher};
use crate::domain::blocklist::{
    BlocklistKind, BlocklistUrl, Entry, LineOutcome, ParseStats, parse_line,
    resolved_addresses_public,
};

/// File the daemon loads inside each subscription directory. Its name matches
/// the daemon's `<dir>/*.*` glob and is not dot-prefixed.
pub const LIST_FILE: &str = "list.txt";
/// Largest response body accepted by default: 32 MiB.
pub const DEFAULT_MAX_BYTES: u64 = 32 * 1024 * 1024;
/// Default total request timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
/// Default connect timeout.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Redirect hops allowed before the request is stopped.
const MAX_REDIRECTS: usize = 5;
/// Most bytes read into one line buffer while normalising a list. A hostname
/// is at most 253 bytes, so a longer physical line is rejected as a whole
/// rather than growing the buffer with the body.
const MAX_LINE_BYTES: u64 = 64 * 1024;

/// DNS lookup used by [`PublicResolver`]; a trait so tests can simulate a
/// hostname resolving to an internal address.
trait HostLookup: Send + Sync {
    fn lookup(&self, host: String)
    -> Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send>>;
}

struct SystemLookup;

impl HostLookup for SystemLookup {
    fn lookup(
        &self,
        host: String,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send>> {
        Box::pin(async move {
            let addrs = tokio::net::lookup_host((host.as_str(), 0)).await?;
            Ok(addrs.map(|addr| addr.ip()).collect())
        })
    }
}

/// Resolver that refuses a hostname resolving to a non-public address.
/// reqwest consults it for the initial request and every redirect hop, and
/// connects to the addresses it approved, so a DNS answer cannot swap a
/// public address for an internal one between check and connect.
struct PublicResolver {
    lookup: Arc<dyn HostLookup>,
}

/// Err unless every resolved address is public; an empty set is refused too.
fn check_resolved(host: &str, addrs: &[IpAddr]) -> Result<(), String> {
    if resolved_addresses_public(addrs) {
        Ok(())
    } else {
        Err(format!("{host} resolves to a private or internal address"))
    }
}

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let lookup = Arc::clone(&self.lookup);
        Box::pin(async move {
            let addrs = lookup.lookup(host.clone()).await?;
            check_resolved(&host, &addrs).map_err(io::Error::other)?;
            let resolved: Addrs = Box::new(addrs.into_iter().map(|ip| SocketAddr::new(ip, 0)));
            Ok(resolved)
        })
    }
}

/// Caps applied to one download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FetchLimits {
    /// Hard cap on the response body in bytes.
    pub max_bytes: u64,
    /// Total time allowed for one request.
    pub timeout: Duration,
    /// Time allowed to establish the TLS connection.
    pub connect_timeout: Duration,
}

impl Default for FetchLimits {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_BYTES,
            timeout: DEFAULT_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
        }
    }
}

/// Whether a redirect target still satisfies the SSRF guard.
fn redirect_target_allowed(url: &reqwest::Url) -> bool {
    BlocklistUrl::from_str(url.as_str()).is_ok()
}

fn client_builder(limits: FetchLimits) -> reqwest::ClientBuilder {
    let policy = Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS || !redirect_target_allowed(attempt.url()) {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });
    Client::builder()
        .redirect(policy)
        .timeout(limits.timeout)
        .connect_timeout(limits.connect_timeout)
        .user_agent(concat!("informant/", env!("CARGO_PKG_VERSION")))
}

fn build_with_lookup(
    limits: FetchLimits,
    lookup: Arc<dyn HostLookup>,
) -> Result<Client, FetchError> {
    client_builder(limits)
        .https_only(true)
        .dns_resolver(Arc::new(PublicResolver { lookup }))
        .build()
        .map_err(|error| FetchError::Network(error.to_string()))
}

fn build_client(limits: FetchLimits) -> Result<Client, FetchError> {
    build_with_lookup(limits, Arc::new(SystemLookup))
}

/// reqwest/rustls client that downloads and normalises blocklists.
#[derive(Debug, Clone)]
pub struct BlocklistFetcher {
    client: Client,
    limits: FetchLimits,
}

impl BlocklistFetcher {
    /// Build a fetcher with the default size cap and timeouts.
    ///
    /// # Errors
    /// Fails when the HTTPS client cannot be built.
    pub fn new() -> Result<Self, FetchError> {
        Self::with_limits(FetchLimits::default())
    }

    /// Build a fetcher with explicit limits (tests use a tiny byte cap).
    ///
    /// # Errors
    /// Fails when the HTTPS client cannot be built.
    pub fn with_limits(limits: FetchLimits) -> Result<Self, FetchError> {
        Ok(Self {
            client: build_client(limits)?,
            limits,
        })
    }

    /// A client that also reaches loopback HTTP, so tests can point the
    /// fetcher at a `wiremock` server. The production path keeps
    /// `https_only(true)` and only ever sees a [`BlocklistUrl`].
    #[cfg(test)]
    fn for_test(limits: FetchLimits) -> Result<Self, FetchError> {
        Ok(Self {
            client: client_builder(limits)
                .build()
                .map_err(|error| FetchError::Network(error.to_string()))?,
            limits,
        })
    }

    /// Fetch an already-parsed URL into `dir`. Split from [`ListFetcher::fetch`]
    /// so tests can point it at a loopback HTTP mock, which the domain
    /// [`BlocklistUrl`] guard refuses; the production path always parses the
    /// URL through that guard first.
    async fn fetch_url(
        &self,
        url: &reqwest::Url,
        kind: BlocklistKind,
        validators: &Validators,
        dir: &Path,
    ) -> Result<FetchOutcome, FetchError> {
        let mut request = self.client.get(url.clone());
        if let Some(etag) = validators.etag.as_deref() {
            request = request.header(IF_NONE_MATCH, etag);
        }
        if let Some(last_modified) = validators.last_modified.as_deref() {
            request = request.header(IF_MODIFIED_SINCE, last_modified);
        }
        let mut response = request
            .send()
            .await
            .map_err(|error| FetchError::Network(error.to_string()))?;
        let status = response.status();
        if status == StatusCode::NOT_MODIFIED {
            return Ok(FetchOutcome::NotModified);
        }
        if status != StatusCode::OK {
            return Err(FetchError::Status(status.as_u16()));
        }
        if let Some(length) = response.content_length()
            && length > self.limits.max_bytes
        {
            return Err(FetchError::Oversize(self.limits.max_bytes));
        }
        let etag = response
            .headers()
            .get(ETAG)
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned);
        let last_modified = response
            .headers()
            .get(LAST_MODIFIED)
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned);

        let pid = std::process::id();
        let raw_path = dir.join(format!(".raw.tmp{pid}"));
        let tmp_list = dir.join(format!(".list.tmp{pid}"));
        let final_path = dir.join(LIST_FILE);

        let streamed = self.stream_body(&mut response, &raw_path).await;
        if let Err(error) = streamed {
            let _ = fs::remove_file(&raw_path);
            return Err(error);
        }
        let parsed = tokio::task::spawn_blocking(move || {
            parse_into_list(&raw_path, &tmp_list, &final_path, kind)
        })
        .await;
        let entry_count = match parsed {
            Ok(result) => result?,
            Err(join_error) => {
                let _ = fs::remove_file(dir.join(format!(".raw.tmp{pid}")));
                return Err(FetchError::Io(join_error.to_string()));
            }
        };
        Ok(FetchOutcome::Fetched {
            entry_count,
            validators: Validators {
                etag,
                last_modified,
            },
        })
    }

    async fn stream_body(
        &self,
        response: &mut reqwest::Response,
        path: &Path,
    ) -> Result<(), FetchError> {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(FetchError::Io(error.to_string())),
        }
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .await
            .map_err(|error| FetchError::Io(error.to_string()))?;
        let mut total: u64 = 0;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| FetchError::Network(error.to_string()))?
        {
            let len = u64::try_from(chunk.len())
                .map_err(|_| FetchError::Oversize(self.limits.max_bytes))?;
            total = total.saturating_add(len);
            if total > self.limits.max_bytes {
                return Err(FetchError::Oversize(self.limits.max_bytes));
            }
            file.write_all(&chunk)
                .await
                .map_err(|error| FetchError::Io(error.to_string()))?;
        }
        file.sync_all()
            .await
            .map_err(|error| FetchError::Io(error.to_string()))?;
        Ok(())
    }
}

impl ListFetcher for BlocklistFetcher {
    async fn fetch(
        &self,
        url: &BlocklistUrl,
        kind: BlocklistKind,
        validators: &Validators,
        dir: &Path,
    ) -> Result<FetchOutcome, FetchError> {
        // The port type already passed BlocklistUrl's SSRF guard; parse to
        // reqwest's URL without relaxing any part of it.
        let parsed = reqwest::Url::parse(url.as_str())
            .map_err(|error| FetchError::Network(error.to_string()))?;
        self.fetch_url(&parsed, kind, validators, dir).await
    }
}

impl From<std::io::Error> for FetchError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

fn write_entry(out: &mut File, entry: &Entry) -> Result<(), FetchError> {
    match entry {
        Entry::Host(host) | Entry::Domain(host) => {
            out.write_all(host.as_str().as_bytes())?;
            out.write_all(b"\n")?;
        }
        Entry::Ip(ip) => {
            writeln!(out, "{ip}")?;
        }
        Entry::Net(cidr) => {
            writeln!(out, "{cidr}")?;
        }
    }
    Ok(())
}

/// Stream `raw_path` line by line into a normalised `tmp_path`. One line
/// buffer is reused for the whole file; entries are written as they are
/// accepted, so a huge list never lives in memory, and parsing stops once
/// [`crate::domain::blocklist::MAX_ENTRIES`] is reached (truncating the list).
fn write_normalised(
    raw_path: &Path,
    tmp_path: &Path,
    kind: BlocklistKind,
) -> Result<u32, FetchError> {
    match fs::remove_file(tmp_path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let raw = File::open(raw_path)?;
    let mut reader = BufReader::new(raw);
    let mut tmp = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(tmp_path)?;
    let mut line = String::new();
    let mut stats = ParseStats::default();
    let mut discarding = false;
    loop {
        line.clear();
        let read = reader.by_ref().take(MAX_LINE_BYTES).read_line(&mut line)?;
        if read == 0 {
            break;
        }
        let complete = line.ends_with('\n');
        if discarding {
            if complete {
                discarding = false;
            }
            continue;
        }
        if !complete && u64::try_from(read).map_or(true, |n| n >= MAX_LINE_BYTES) {
            // One physical line longer than the cap is rejected as a whole and
            // its tail is discarded instead of being parsed as new lines.
            stats.record(&LineOutcome::Invalid);
            discarding = true;
            if stats.would_exceed() {
                break;
            }
            continue;
        }
        let outcome = parse_line(kind, &line);
        stats.record(&outcome);
        if let LineOutcome::Entry(entry) = outcome {
            write_entry(&mut tmp, &entry)?;
        }
        if stats.would_exceed() {
            break;
        }
    }
    tmp.sync_all()?;
    u32::try_from(stats.entries).map_err(|_| FetchError::Io("entry count overflow".to_owned()))
}

fn parse_into_list(
    raw_path: &Path,
    tmp_path: &Path,
    final_path: &Path,
    kind: BlocklistKind,
) -> Result<u32, FetchError> {
    let parsed = write_normalised(raw_path, tmp_path, kind);
    let _ = fs::remove_file(raw_path);
    let entry_count = match parsed {
        Ok(count) => count,
        Err(error) => {
            let _ = fs::remove_file(tmp_path);
            return Err(error);
        }
    };
    if let Err(error) = fs::rename(tmp_path, final_path) {
        let _ = fs::remove_file(tmp_path);
        return Err(error.into());
    }
    if let Some(dir) = final_path.parent()
        && let Ok(directory) = File::open(dir)
    {
        let _ = directory.sync_all();
    }
    Ok(entry_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    type R = Result<(), Box<dyn std::error::Error>>;

    fn dir_names(dir: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let mut names: Vec<String> = fs::read_dir(dir)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, std::io::Error>>()?;
        names.sort();
        Ok(names)
    }

    #[tokio::test]
    async fn not_modified_leaves_the_list_files_untouched() -> R {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let list = dir.join(LIST_FILE);
        fs::write(&list, "old.example\n")?;
        let before = fs::metadata(&list)?.modified()?;

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/list.txt"))
            .respond_with(ResponseTemplate::new(304))
            .mount(&server)
            .await;

        let fetcher = BlocklistFetcher::for_test(FetchLimits::default())?;
        let url = reqwest::Url::parse(&format!("{}/list.txt", server.uri()))?;
        let validators = Validators {
            etag: Some("\"v1\"".into()),
            last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".into()),
        };
        let outcome = fetcher
            .fetch_url(&url, BlocklistKind::Hosts, &validators, dir)
            .await?;
        assert_eq!(outcome, FetchOutcome::NotModified);
        assert_eq!(fs::read_to_string(&list)?, "old.example\n");
        assert_eq!(fs::metadata(&list)?.modified()?, before);
        assert_eq!(dir_names(dir)?, vec![LIST_FILE.to_owned()]);
        let requests = server.received_requests().await.ok_or("no requests")?;
        assert_eq!(requests.len(), 1);
        let sent = requests.first().ok_or("missing request")?;
        let header = |name: &str| -> Result<String, Box<dyn std::error::Error>> {
            let value = sent.headers.get(name).ok_or("missing header")?;
            Ok(value.to_str()?.to_owned())
        };
        assert_eq!(header("if-none-match")?, "\"v1\"");
        assert_eq!(
            header("if-modified-since")?,
            "Mon, 01 Jan 2024 00:00:00 GMT"
        );
        Ok(())
    }

    #[tokio::test]
    async fn oversize_body_is_rejected_and_the_old_list_stays() -> R {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let list = dir.join(LIST_FILE);
        fs::write(&list, "keep.example\n")?;

        let server = MockServer::start().await;
        let big = "0.0.0.0 a.example.com\n".repeat(64);
        Mock::given(method("GET"))
            .and(path("/big.txt"))
            .respond_with(ResponseTemplate::new(200).set_body_string(big))
            .mount(&server)
            .await;

        let fetcher = BlocklistFetcher::for_test(FetchLimits {
            max_bytes: 64,
            ..FetchLimits::default()
        })?;
        let url = reqwest::Url::parse(&format!("{}/big.txt", server.uri()))?;
        let result = fetcher
            .fetch_url(&url, BlocklistKind::Hosts, &Validators::default(), dir)
            .await;
        assert_eq!(result, Err(FetchError::Oversize(64)));
        assert_eq!(fs::read_to_string(&list)?, "keep.example\n");
        assert_eq!(dir_names(dir)?, vec![LIST_FILE.to_owned()]);
        Ok(())
    }

    #[test]
    fn parse_failure_leaves_the_old_list_intact() -> R {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let list = dir.join(LIST_FILE);
        fs::write(&list, "old.example\n")?;
        // No raw download exists, so parsing fails before the rename.
        let raw = dir.join(".raw.tmp-test");
        let tmp_list = dir.join(".list.tmp-test");
        let result = parse_into_list(&raw, &tmp_list, &list, BlocklistKind::Hosts);
        assert!(matches!(result, Err(FetchError::Io(_))));
        assert_eq!(fs::read_to_string(&list)?, "old.example\n");
        assert_eq!(dir_names(dir)?, vec![LIST_FILE.to_owned()]);
        Ok(())
    }

    #[tokio::test]
    async fn fetched_list_is_normalised_and_replaced_atomically() -> R {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let list = dir.join(LIST_FILE);
        fs::write(&list, "stale.example\n")?;

        let server = MockServer::start().await;
        let body = "# comment\n127.0.0.1 localhost\n0.0.0.0 Ads.Example.com\n0.0.0.0 b.example.com # trailing\nnot a host\n";
        Mock::given(method("GET"))
            .and(path("/list.txt"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "\"v7\"")
                    .insert_header("last-modified", "Tue, 02 Jan 2024 00:00:00 GMT")
                    .set_body_string(body),
            )
            .mount(&server)
            .await;

        let fetcher = BlocklistFetcher::for_test(FetchLimits::default())?;
        let url = reqwest::Url::parse(&format!("{}/list.txt", server.uri()))?;
        let outcome = fetcher
            .fetch_url(&url, BlocklistKind::Hosts, &Validators::default(), dir)
            .await?;
        assert_eq!(
            outcome,
            FetchOutcome::Fetched {
                entry_count: 2,
                validators: Validators {
                    etag: Some("\"v7\"".into()),
                    last_modified: Some("Tue, 02 Jan 2024 00:00:00 GMT".into()),
                },
            }
        );
        assert_eq!(
            fs::read_to_string(&list)?,
            "ads.example.com\nb.example.com\n"
        );
        assert_eq!(fs::metadata(&list)?.permissions().mode() & 0o777, 0o644);
        assert_eq!(dir_names(dir)?, vec![LIST_FILE.to_owned()]);
        Ok(())
    }

    #[tokio::test]
    async fn bad_status_leaves_the_old_list_and_no_temp_files() -> R {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let list = dir.join(LIST_FILE);
        fs::write(&list, "keep.example\n")?;

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/missing.txt"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let fetcher = BlocklistFetcher::for_test(FetchLimits::default())?;
        let url = reqwest::Url::parse(&format!("{}/missing.txt", server.uri()))?;
        assert_eq!(
            fetcher
                .fetch_url(&url, BlocklistKind::Hosts, &Validators::default(), dir)
                .await,
            Err(FetchError::Status(404))
        );
        assert_eq!(fs::read_to_string(&list)?, "keep.example\n");
        assert_eq!(dir_names(dir)?, vec![LIST_FILE.to_owned()]);
        Ok(())
    }

    #[test]
    fn redirects_are_revalidated_by_the_ssrf_guard() -> R {
        let ok = reqwest::Url::parse("https://example.com/list.txt")?;
        assert!(redirect_target_allowed(&ok));
        for bad in [
            "http://example.com/list.txt",
            "https://127.0.0.1/list.txt",
            "https://10.0.0.5/list.txt",
            "https://localhost/list.txt",
            "https://169.254.169.254/latest",
            "file:///etc/passwd",
        ] {
            let url = reqwest::Url::parse(bad)?;
            assert!(!redirect_target_allowed(&url), "{bad}");
        }
        // A loopback or plain-HTTP URL cannot even be constructed as a
        // BlocklistUrl, so the production port never accepts one.
        for raw in [
            "http://127.0.0.1:1234/list.txt",
            "https://127.0.0.1/list.txt",
            "https://localhost/list.txt",
        ] {
            assert!(raw.parse::<BlocklistUrl>().is_err(), "{raw}");
        }
        Ok(())
    }

    /// Lookup that answers every name with a fixed address list.
    struct StaticLookup {
        addresses: Vec<IpAddr>,
    }

    impl HostLookup for StaticLookup {
        fn lookup(
            &self,
            _host: String,
        ) -> Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send>> {
            let addresses = self.addresses.clone();
            Box::pin(async move { Ok(addresses) })
        }
    }

    #[test]
    fn resolution_check_refuses_internal_addresses() -> R {
        let public = ["93.184.216.34".parse::<IpAddr>()?];
        assert!(check_resolved("example.com", &public).is_ok());
        assert!(resolved_addresses_public(&public));
        for internal in [
            "169.254.169.254",
            "127.0.0.1",
            "10.0.0.5",
            "192.168.1.10",
            "172.16.0.1",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
        ] {
            let addr = internal.parse::<IpAddr>()?;
            let err = check_resolved("metadata.example", &[addr])
                .err()
                .ok_or("accepted")?;
            assert!(err.contains("private or internal"), "{internal}: {err}");
            assert!(!resolved_addresses_public(&[addr]), "{internal}");
        }
        // Default deny on an empty answer, and one bad address poisons a set.
        assert!(check_resolved("empty.example", &[]).is_err());
        let mixed = [
            "93.184.216.34".parse::<IpAddr>()?,
            "169.254.169.254".parse::<IpAddr>()?,
        ];
        assert!(check_resolved("mixed.example", &mixed).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn a_hostname_resolving_to_metadata_is_refused() -> R {
        let resolver = PublicResolver {
            lookup: Arc::new(StaticLookup {
                addresses: vec!["169.254.169.254".parse()?],
            }),
        };
        let name: Name = "metadata.example".parse()?;
        let err = resolver.resolve(name).await.err().ok_or("accepted")?;
        assert!(
            err.to_string().contains("private or internal"),
            "unexpected error: {err}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn fetch_through_the_public_resolver_never_reaches_metadata() -> R {
        let tmp = tempfile::tempdir()?;
        let limits = FetchLimits::default();
        let client = build_with_lookup(
            limits,
            Arc::new(StaticLookup {
                addresses: vec!["169.254.169.254".parse()?],
            }),
        )?;
        let fetcher = BlocklistFetcher { client, limits };
        let url = "https://metadata.example/latest/meta-data".parse::<BlocklistUrl>()?;
        let result = fetcher
            .fetch(
                &url,
                BlocklistKind::Domains,
                &Validators::default(),
                tmp.path(),
            )
            .await;
        assert!(matches!(result, Err(FetchError::Network(_))), "{result:?}");
        assert_eq!(dir_names(tmp.path())?, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn an_over_long_line_is_rejected_without_growing_the_buffer() -> R {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let raw = dir.join("raw.txt");
        let out = dir.join("out.txt");
        let long = "a".repeat(usize::try_from(MAX_LINE_BYTES)? * 3);
        fs::write(&raw, format!("{long}\ngood.example\n"))?;
        let count = write_normalised(&raw, &out, BlocklistKind::Domains)?;
        assert_eq!(count, 1);
        assert_eq!(fs::read_to_string(&out)?, "good.example\n");
        Ok(())
    }
}

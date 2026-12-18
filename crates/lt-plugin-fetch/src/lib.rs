//! Fetches the signed plugin index and plugin packages over HTTPS (RFC 176).
//! May use lt-format-host's plugin API, ureq, rustls with ring and the
//! system's root certificates.
//!
//! [`HttpsSource`] is an [`IndexSource`] and a [`PackageSource`] for the
//! plugin manager, which verifies what it returns. A request is a `GET` of
//! one URL with a `Host` header and nothing else: no user agent, accepted
//! types or encodings, cookie, credentials or body. The proxy environment is
//! ignored. Each request uses a client of its own, so no connection, cookie
//! or TLS session links one request to another. A redirect is followed only
//! to another `https` URL, at most [`MAX_REDIRECTS`] times. The server must
//! prove its name to the system's root certificates, or to the roots the
//! caller gave with [`HttpsSource::trusting`]. A response larger than its
//! limit is refused as soon as the limit is passed.

use std::io::{Read as _, Write};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use lt_format_host::plugins::{
    IndexEntry, IndexSource, MAX_INDEX_BYTES, MAX_SIGNATURE_BYTES, PackageSource, plain_https_url,
};
use rustls_native_certs::CertificateResult;
use ureq::Agent;
use ureq::config::AutoHeaderValue;
use ureq::http::Uri;
use ureq::tls::{Certificate, RootCerts, TlsConfig, TlsProvider};

/// The most redirects one request follows.
pub const MAX_REDIRECTS: u32 = 5;
/// How long resolving a name, and then connecting with the TLS handshake,
/// may each take.
const CONNECT: Duration = Duration::from_secs(30);
/// How long the server may take to start answering, and to send each part
/// of its answer: a download of any size goes on while bytes arrive.
const STALL: Duration = Duration::from_secs(60);
/// How long fetching the index or its signature may take in all.
const INDEX_DEADLINE: Duration = Duration::from_secs(120);

/// The plugin index and its signature at two `https` URLs, and the
/// packages its entries list.
#[derive(Clone, Debug)]
pub struct HttpsSource {
    index: String,
    signature: String,
    roots: Option<Arc<Vec<Certificate<'static>>>>,
    /// The system's roots, read at the first request.
    system: OnceLock<Arc<Vec<Certificate<'static>>>>,
}

impl HttpsSource {
    /// The index at `index`, signed by the file of the same name with
    /// `.minisig` added to its path.
    ///
    /// # Errors
    ///
    /// Why `index` is not a URL a fetch requests, or names no file.
    pub fn new(index: &str) -> Result<Self, String> {
        check_url(index)?;
        if index
            .parse::<Uri>()
            .is_ok_and(|uri| uri.path().ends_with('/'))
        {
            return Err(format!("{index} names no file to add .minisig to"));
        }
        let (path, query) = index.split_at(index.find('?').unwrap_or(index.len()));
        Self::with_signature(index, &format!("{path}.minisig{query}"))
    }

    /// The index at `index`, signed by the file at `signature`.
    ///
    /// # Errors
    ///
    /// Why either is not a URL a fetch requests.
    pub fn with_signature(index: &str, signature: &str) -> Result<Self, String> {
        check_url(index)?;
        check_url(signature)?;
        Ok(Self {
            index: index.to_owned(),
            signature: signature.to_owned(),
            roots: None,
            system: OnceLock::new(),
        })
    }

    /// Trusts only the certificate authorities in `roots`, each in DER,
    /// instead of the system's: for an index the user serves under a
    /// certificate authority of their own, and for tests.
    #[must_use]
    pub fn trusting(mut self, roots: &[&[u8]]) -> Self {
        let roots = roots
            .iter()
            .map(|der| Certificate::from_der(der).to_owned())
            .collect();
        self.roots = Some(Arc::new(roots));
        self
    }

    /// The URL of the index.
    #[must_use]
    pub fn index_url(&self) -> &str {
        &self.index
    }

    /// The URL of its signature.
    #[must_use]
    pub fn signature_url(&self) -> &str {
        &self.signature
    }

    /// A client for one request.
    fn agent(&self, deadline: Option<Duration>) -> Result<Agent, String> {
        let roots = match (&self.roots, self.system.get()) {
            (Some(roots), _) | (None, Some(roots)) => Arc::clone(roots),
            (None, None) => {
                let roots = system_roots(rustls_native_certs::load_native_certs())?;
                Arc::clone(self.system.get_or_init(|| roots))
            }
        };
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::Specific(roots))
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .build();
        Ok(Agent::config_builder()
            .tls_config(tls)
            .https_only(true)
            .proxy(None)
            .user_agent(AutoHeaderValue::None)
            .accept(AutoHeaderValue::None)
            .accept_encoding(AutoHeaderValue::None)
            .max_redirects(MAX_REDIRECTS)
            .save_redirect_history(false)
            .max_idle_connections(0)
            .max_idle_connections_per_host(0)
            .timeout_global(deadline)
            .timeout_resolve(Some(CONNECT))
            .timeout_connect(Some(CONNECT))
            .timeout_recv_response(Some(STALL))
            .timeout_per_read(Some(STALL))
            .build()
            .new_agent())
    }

    /// The body at `url`, refusing more than `limit` bytes.
    fn read(&self, url: &str, limit: u64) -> Result<Vec<u8>, String> {
        let mut response = self
            .agent(Some(INDEX_DEADLINE))?
            .get(url)
            .call()
            .map_err(|error| describe(url, &error))?;
        let mut body = Vec::new();
        response
            .body_mut()
            .with_config()
            .limit(limit)
            .reader()
            .read_to_end(&mut body)
            .map_err(|error| describe(url, &error))?;
        Ok(body)
    }
}

impl IndexSource for HttpsSource {
    fn fetch(&self) -> Result<(Vec<u8>, String), String> {
        let index = self.read(&self.index, MAX_INDEX_BYTES as u64)?;
        let signature = self.read(&self.signature, MAX_SIGNATURE_BYTES)?;
        let signature = String::from_utf8(signature)
            .map_err(|_| format!("{}: the signature is not UTF-8", self.signature))?;
        Ok((index, signature))
    }
}

impl PackageSource for HttpsSource {
    fn download(&self, entry: &IndexEntry, out: &mut dyn Write) -> Result<(), String> {
        let url = &entry.url;
        check_url(url)?;
        let mut response = self
            .agent(None)?
            .get(url)
            .call()
            .map_err(|error| describe(url, &error))?;
        let limit = entry.package_limit();
        let mut body = response.body_mut().with_config().limit(limit).reader();
        std::io::copy(&mut body, out).map_err(|error| describe(url, &error))?;
        Ok(())
    }
}

/// Checks that `url` is an `https` URL with a host and no user name,
/// password or fragment, so that requesting it sends nothing but its host
/// and path.
fn check_url(url: &str) -> Result<(), String> {
    // The index's rule, and a URL the client can parse.
    if plain_https_url(url) && url.parse::<Uri>().is_ok() {
        Ok(())
    } else {
        Err(format!(
            "{url} is not an https URL with a host and no user name, password or fragment"
        ))
    }
}

/// The root certificates the system provides, refusing to go on without
/// any: an empty set would fail every handshake with a less useful error.
fn system_roots(found: CertificateResult) -> Result<Arc<Vec<Certificate<'static>>>, String> {
    let roots: Vec<_> = found
        .certs
        .iter()
        .map(|der| Certificate::from_der(der.as_ref()).to_owned())
        .collect();
    if roots.is_empty() {
        let why = found
            .errors
            .first()
            .map(|error| format!(": {error}"))
            .unwrap_or_default();
        return Err(format!(
            "no root certificates were found on this system{why}"
        ));
    }
    Ok(Arc::new(roots))
}

fn describe(url: &str, error: &dyn std::fmt::Display) -> String {
    format!("{url}: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_https_urls_are_requested() {
        for good in [
            "https://plugins.example.org/index.json",
            "https://127.0.0.1:8443/index.json?channel=stable",
            "https://plugins.example.org",
        ] {
            assert_eq!(check_url(good), Ok(()), "{good}");
        }
        for bad in [
            "http://plugins.example.org/index.json",
            "https://user:pass@plugins.example.org/index.json",
            "https://user@plugins.example.org/index.json",
            "https://plugins.example.org/index.json#top",
            "https:///index.json",
            "/index.json",
            "https://plugins example.org/",
            "https://[::1/index.json",
            "",
        ] {
            let error = check_url(bad).unwrap_err();
            assert!(
                error.ends_with("no user name, password or fragment"),
                "{bad}: {error}"
            );
        }
        assert!(HttpsSource::new("http://example.org/index.json").is_err());
        assert!(
            HttpsSource::with_signature("https://example.org/i.json", "https://a@example.org/")
                .is_err()
        );
    }

    #[test]
    fn the_signature_sits_beside_the_index_with_the_query_kept() {
        let source = HttpsSource::new("https://example.org/v1/index.json").unwrap();
        assert_eq!(source.index_url(), "https://example.org/v1/index.json");
        assert_eq!(
            source.signature_url(),
            "https://example.org/v1/index.json.minisig"
        );
        let source = HttpsSource::new("https://example.org/index.json?channel=beta").unwrap();
        assert_eq!(
            source.signature_url(),
            "https://example.org/index.json.minisig?channel=beta"
        );
        let source =
            HttpsSource::with_signature("https://example.org/i", "https://cdn.example.org/s")
                .unwrap();
        assert_eq!(source.signature_url(), "https://cdn.example.org/s");
        for folder in ["https://example.org", "https://example.org/v1/?q=1"] {
            assert_eq!(
                HttpsSource::new(folder).unwrap_err(),
                format!("{folder} names no file to add .minisig to")
            );
        }
    }

    #[test]
    fn a_system_without_root_certificates_is_reported() {
        assert_eq!(
            system_roots(CertificateResult::default()).unwrap_err(),
            "no root certificates were found on this system"
        );
        let mut found = CertificateResult::default();
        found.errors.push(rustls_native_certs::Error {
            context: "failed to read PEM from file",
            kind: rustls_native_certs::ErrorKind::Io {
                inner: std::io::Error::other("unreadable"),
                path: "/etc/ssl/certs".into(),
            },
        });
        assert!(
            system_roots(found)
                .unwrap_err()
                .starts_with("no root certificates were found on this system: ")
        );
        let mut found = CertificateResult::default();
        found
            .certs
            .push(rustls::pki_types::CertificateDer::from(vec![0x30, 0x00]));
        assert_eq!(system_roots(found).unwrap().len(), 1);
    }
}

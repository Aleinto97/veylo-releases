//! Every HTTP client in Veylo starts here.
//!
//! reqwest's rustls mode verifies against the operating system's certificate store, which on
//! Android needs JNI set-up and Java classes the APK does not carry. These builders instead trust
//! Mozilla's root certificates (bundled, as before) with the ring crypto provider, so TLS behaves
//! the same on every platform. Build clients only through [`client`] and [`blocking_client`]:
//! clippy refuses `reqwest::Client::new` and friends elsewhere (see `clippy.toml`).

use std::sync::OnceLock;

pub use reqwest;

/// Mozilla's root certificates, parsed once.
fn roots() -> Vec<reqwest::Certificate> {
    static ROOTS: OnceLock<Vec<reqwest::Certificate>> = OnceLock::new();
    ROOTS
        .get_or_init(|| {
            webpki_root_certs::TLS_SERVER_ROOT_CERTS
                .iter()
                .filter_map(|der| reqwest::Certificate::from_der(der).ok())
                .collect()
        })
        .clone()
}

/// Makes ring the process's rustls crypto provider (reqwest panics without one).
fn install_provider() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        // ring, as reqwest 0.12 used: aws-lc (post-quantum key exchange) needs a C/CMake build
        // on every target, Android and Windows included. rustls deprecates ring's provider for
        // lacking post-quantum algorithms; it is otherwise current.
        // Err only when a provider is already installed, which is just as good.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// An async client builder that trusts Mozilla's roots.
#[allow(clippy::disallowed_methods)]
pub fn client() -> reqwest::ClientBuilder {
    install_provider();
    reqwest::Client::builder().tls_certs_only(roots())
}

/// A blocking client builder that trusts Mozilla's roots.
#[cfg(feature = "blocking")]
#[allow(clippy::disallowed_methods)]
pub fn blocking_client() -> reqwest::blocking::ClientBuilder {
    install_provider();
    reqwest::blocking::Client::builder().tls_certs_only(roots())
}

#[cfg(test)]
mod tests {
    #[test]
    fn roots_load_and_a_client_builds() {
        assert!(super::roots().len() > 100);
        super::client().build().expect("client");
        #[cfg(feature = "blocking")]
        super::blocking_client().build().expect("blocking client");
    }
}

//! Every HTTP client in Veylo starts here.
//!
//! reqwest's rustls mode verifies against the operating system's certificate store, which on
//! Android needs JNI set-up and Java classes the APK does not carry. These builders instead trust
//! Mozilla's root certificates (bundled, as before) with the ring crypto provider, so TLS behaves
//! the same on every platform. Build clients only through [`client`] and [`blocking_client`]:
//! clippy refuses `reqwest::Client::new` and friends elsewhere (see `clippy.toml`).

pub mod json;
mod names;
pub mod packed;
mod place;

use std::sync::OnceLock;

pub use names::ask_the_router_too;
pub use place::{ip_place, is_here, may_follow, may_lead, may_name, place_of, Place};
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
        let mut provider = rustls::crypto::ring::default_provider();
        if cfg!(target_arch = "arm") {
            prefer_light_ciphers(&mut provider.cipher_suites);
        }
        let _ = provider.install_default();
    });
}

/// Asks servers for ChaCha20 before AES, and AES-128 before AES-256.
///
/// ring has no hardware AES on 32-bit ARM (televisions): AES-GCM there costs a third of a core
/// while a 4K film's read-ahead fills. Nothing is dropped, so a server that wants AES still
/// gets it. The sort is stable and keeps TLS 1.3 first.
fn prefer_light_ciphers(suites: &mut [rustls::SupportedCipherSuite]) {
    suites.sort_by_key(|suite| {
        let name = format!("{:?}", suite.suite());
        let cost = if name.contains("CHACHA20") {
            0
        } else if name.contains("AES_128") {
            1
        } else {
            2
        };
        (suite.tls13().is_none(), cost)
    });
}

/// Where a redirect may lead: anywhere [`may_follow`] says, a few times. Over plain http whoever
/// is on the line could read the address, with any key in it, and answer in its place. (Code that
/// follows redirects itself switches this off.)
pub fn redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|next| {
        let from = next.previous().last();
        let refused = from.is_some_and(|from| !may_follow(from, next.url()));
        if next.previous().len() > 10 {
            next.error("too many redirects")
        } else if refused {
            next.error("redirect to a place it may not name")
        } else {
            next.follow()
        }
    })
}

/// An async client builder that trusts Mozilla's roots. It tells no server which address led to
/// it: a picture's or an add-on's address can hold a key, and would go in the `Referer`.
#[allow(clippy::disallowed_methods)]
pub fn client() -> reqwest::ClientBuilder {
    install_provider();
    let builder = reqwest::Client::builder()
        .tls_certs_only(roots())
        .referer(false)
        .redirect(redirects());
    match names::resolver() {
        Some(names) => builder.dns_resolver(names),
        None => builder,
    }
}

/// A blocking client builder that trusts Mozilla's roots; see [`client`].
#[cfg(feature = "blocking")]
#[allow(clippy::disallowed_methods)]
pub fn blocking_client() -> reqwest::blocking::ClientBuilder {
    install_provider();
    let builder = reqwest::blocking::Client::builder()
        .tls_certs_only(roots())
        .referer(false)
        .redirect(redirects());
    match names::resolver() {
        Some(names) => builder.dns_resolver(names),
        None => builder,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[allow(deprecated)]
    fn light_ciphers_come_first_and_none_is_lost() {
        let all = rustls::crypto::ring::default_provider().cipher_suites;
        let mut sorted = all.clone();
        super::prefer_light_ciphers(&mut sorted);
        assert_eq!(sorted.len(), all.len());
        assert!(all.iter().all(|s| sorted.contains(s)));
        let names: Vec<String> = sorted.iter().map(|s| format!("{:?}", s.suite())).collect();
        assert_eq!(names[0], "TLS13_CHACHA20_POLY1305_SHA256");
        assert_eq!(names[1], "TLS13_AES_128_GCM_SHA256");
        assert!(names[3].starts_with("TLS_ECDHE") && names[3].contains("CHACHA20"));
        assert!(names[4].contains("CHACHA20"), "{names:?}");
    }

    #[test]
    fn roots_load_and_a_client_builds() {
        assert!(super::roots().len() > 100);
        super::client().build().expect("client");
        #[cfg(feature = "blocking")]
        super::blocking_client().build().expect("blocking client");
    }
}

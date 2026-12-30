//! What is asked of a server that is spoken to in secret: Mozilla's roots, with ring's ciphers, the same on every
//! system. (The systems' own stores of certificates would need classes of Java on Android.)

use rustls::crypto::ring;
use rustls::{ClientConfig, RootCertStore, SupportedCipherSuite};
use std::sync::{Arc, LazyLock};

/// One for all: a server that was spoken to a moment ago need not prove itself in full again.
pub(crate) fn config() -> Arc<ClientConfig> {
    static CONFIG: LazyLock<Arc<ClientConfig>> = LazyLock::new(|| {
        // (ring, because the newer kinds of key exchange come with a C library and its build on every system.
        // rustls calls that outdated; it is current in all else.)
        #[allow(deprecated)]
        let mut provider = ring::default_provider();
        if cfg!(target_arch = "arm") {
            prefer_light_ciphers(&mut provider.cipher_suites);
        }
        #[allow(unused_mut)]
        let mut roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        #[cfg(test)]
        roots.add(crate::tests::authority()).unwrap();
        let mut config = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .expect("ring has ciphers for every version")
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Arc::new(config)
    });
    CONFIG.clone()
}

/// Asks servers for ChaCha20 before AES, and AES-128 before AES-256.
///
/// ring has no hardware AES on 32-bit ARM (televisions): AES-GCM there costs a third of a core
/// while a 4K film's read-ahead fills. Nothing is dropped, so a server that wants AES still
/// gets it. The sort is stable and keeps TLS 1.3 first.
fn prefer_light_ciphers(suites: &mut [SupportedCipherSuite]) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(deprecated)]
    fn light_ciphers_come_first_and_none_is_lost() {
        let all = ring::default_provider().cipher_suites;
        let mut sorted = all.clone();
        prefer_light_ciphers(&mut sorted);
        assert_eq!(sorted.len(), all.len());
        assert!(all.iter().all(|s| sorted.contains(s)));
        let names: Vec<String> = sorted.iter().map(|s| format!("{:?}", s.suite())).collect();
        assert_eq!(names[0], "TLS13_CHACHA20_POLY1305_SHA256");
        assert_eq!(names[1], "TLS13_AES_128_GCM_SHA256");
        assert!(names[3].starts_with("TLS_ECDHE") && names[3].contains("CHACHA20"));
        assert!(names[4].contains("CHACHA20"), "{names:?}");
    }
    #[test]
    fn the_roots_are_there() {
        assert!(webpki_roots::TLS_SERVER_ROOTS.len() > 100);
        assert_eq!(config().alpn_protocols, [b"http/1.1"]);
    }
}

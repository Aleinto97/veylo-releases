//! Who made a release: the list of its files' checksums (`SHA256SUMS.txt`) is signed with Veylo's
//! own key, which is not among what a GitHub account can do with a release (`tools/release.sh`
//! signs, `install.sh` and `install.ps1` check the same signature with `ssh-keygen -Y verify`).
//!
//! The signature is OpenSSH's (PROTOCOL.sshsig): Ed25519 over the text's digest, for one purpose.
use anyhow::{ensure, Context, Result};
use base64::Engine;

/// The key's public half, as an `authorized_keys` line has it.
pub const KEY: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIOJlPi/M2mqe0EfwHYT4I0ZxtJwAeRWs6uQSMTAb3HRZ";
/// What it signs: a signature made for anything else is none.
const PURPOSE: &str = "veylo-release";
const MAGIC: &[u8] = b"SSHSIG";
const KIND: &[u8] = b"ssh-ed25519";

/// Reads the fields one after the other: each is its length and its bytes.
struct Fields<'a>(&'a [u8]);
impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn next(&mut self) -> Option<&'a [u8]> {
        let length = u32::from_be_bytes(self.take(4)?.try_into().ok()?);
        self.take(length as usize)
    }
}
fn field(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend((bytes.len() as u32).to_be_bytes());
    out.extend(bytes);
}

/// Whether `signature` (an armoured one) is `key`'s over `text`.
pub fn check(text: &[u8], signature: &str, key: &str) -> Result<()> {
    use sha2::{Digest, Sha512};
    let decode = |text: &str| base64::engine::general_purpose::STANDARD.decode(text);
    let lines = signature.lines().map(str::trim);
    let body: String = lines.filter(|l| !l.starts_with("-----")).collect();
    let blob = decode(&body).context("not a signature")?;
    let key = decode(key).context("not a key")?;
    let read = || {
        let mut fields = Fields(&blob);
        let (magic, version) = (fields.take(MAGIC.len())?, fields.take(4)?);
        (magic == MAGIC && version == 1u32.to_be_bytes()).then_some(())?;
        let signer = fields.next()?;
        let (purpose, _, digest) = (fields.next()?, fields.next()?, fields.next()?);
        let mut made = Fields(fields.next()?);
        (made.next()? == KIND).then_some((signer, purpose, digest, made.next()?))
    };
    let (signer, purpose, digest, made) = read().context("not a signature")?;
    ensure!(signer == key, "signed with another key");
    ensure!(purpose == PURPOSE.as_bytes(), "signed for something else");
    ensure!(digest == b"sha512", "signed over another digest");
    let mut signed = MAGIC.to_vec();
    for part in [purpose, b"", digest, &Sha512::digest(text)] {
        field(&mut signed, part);
    }
    let mut key = Fields(&key);
    let raw = key
        .next()
        .filter(|kind| *kind == KIND)
        .and_then(|_| key.next());
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, raw.context("not a key")?)
        .verify(&signed, made)
        .ok()
        .context("the signature is not of this text")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "# Veylo 0.0.1\n2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881  nothing.bin\n";
    const SIGNATURE: &str = "U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAg4mU+L8zaap7QR/AdhPgjRnG0nAB5Fazq5BIxMBvcdFkAAAANdmV5bG8tcmVsZWFzZQAAAAAAAAAGc2hhNTEyAAAAUwAAAAtzc2gtZWQyNTUxOQAAAEDTwX4z3Afx0dQioPweevA2hpSLtOm1BBgXPN2LoBw6H15O3BI1Orrf1WfWbvrEdhmZ9QG57m7yW61Ai6kCoPkF";

    #[test]
    fn a_list_counts_only_with_the_keys_own_signature() {
        assert!(check(LIST.as_bytes(), SIGNATURE, KEY).is_ok());
        let changed = LIST.replace("2d71", "2d72");
        assert!(check(changed.as_bytes(), SIGNATURE, KEY).is_err());
        let newer = LIST.replace("0.0.1", "9.0.0");
        assert!(check(newer.as_bytes(), SIGNATURE, KEY).is_err());
        // Another key's, one for another purpose, and what is none.
        let other = "AAAAC3NzaC1lZDI1NTE5AAAAIOJlPi/M2mqe0EfwHYT4I0ZxtJwAeRWs6uQSMTAb3HRa";
        assert!(check(LIST.as_bytes(), SIGNATURE, other).is_err());
        assert!(check(LIST.as_bytes(), "U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAg4mU+L8zaap7QR/AdhPgjRnG0nAB5Fazq5BIxMBvcdFkAAAAOc29tZXRoaW5nLWVsc2UAAAAAAAAABnNoYTUxMgAAAFMAAAALc3NoLWVkMjU1MTkAAABAzOjKW3ECsFKOimvAFjuv6l8pnKHMaSxDShLxRkDczk0RtDo0ytmjJkPdenIdVT439FOcbRQUMIO06qHu+4YbAA==", KEY).is_err());
        for none in ["", "nonsense", "U1NIU0lHAAAAAQ=="] {
            assert!(check(LIST.as_bytes(), none, KEY).is_err(), "{none}");
        }
    }

    #[test]
    fn the_installers_know_the_same_key() {
        for script in [
            include_str!("../../../../install.sh"),
            include_str!("../../../../install.ps1"),
        ] {
            assert!(script.contains(KEY));
        }
    }
}

//! Offline signature verification for the release checksum manifest (`SHA256SUMS.txt`).
//!
//! Releases are signed with [minisign](https://jedisct1.github.io/minisign/), which uses Ed25519.
//! The private key stays on an offline machine and never enters CI.
//!
//! # State
//!
//! [`RELEASE_PUBLIC_KEYS`] is empty because the release key does not exist yet. Until a key is
//! added, updates are checked against the SHA-256 manifest only, and Burnstick says so. After a key
//! is added, a missing or invalid signature stops the update.
//!
//! # Create the key (once, on an offline machine)
//!
//! ```text
//! minisign -G -E -p burnstick-release.pub -s burnstick-release.key
//! ```
//!
//! `-E` selects Ed25519. minisign 2 otherwise creates a key type that Burnstick cannot verify.
//!
//! Keep `burnstick-release.key` and its password offline. Copy the second line of
//! `burnstick-release.pub` (it starts with `RW`) into [`RELEASE_PUBLIC_KEYS`]. To rotate the key,
//! ship a release that lists both keys before you sign with the new one.
//!
//! # Sign a release
//!
//! ```text
//! gh release download v1.2.3 --pattern SHA256SUMS.txt
//! minisign -S -s burnstick-release.key -m SHA256SUMS.txt -t "burnstick tag:v1.2.3"
//! gh release upload v1.2.3 SHA256SUMS.txt.minisig
//! ```
//!
//! The trusted comment must contain `tag:<release tag>`. It stops an attacker who can edit releases
//! from reusing an old signed manifest under a newer tag.

use anyhow::{anyhow, bail, Context, Result};
use minisign_verify::{PublicKey, Signature};

/// Trusted minisign public keys (base64, as in line 2 of the `.pub` file).
pub const RELEASE_PUBLIC_KEYS: &[&str] = &[];

/// Suffix of the detached signature that sits beside `SHA256SUMS.txt`.
pub const SIGNATURE_SUFFIX: &str = ".minisig";

/// How far the authenticity of a checksum manifest was proven.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestTrust {
    /// A trusted offline key signed the manifest.
    Signed,
    /// This build has no release key, so only the SHA-256 digests protect the download.
    ChecksumOnly,
}

/// Download `SHA256SUMS.txt` and verify its signature against the embedded keys.
pub(crate) fn fetch_manifest(
    checksums_url: &str,
    tag: Option<&str>,
) -> Result<(String, ManifestTrust)> {
    let manifest = crate::net::get_text(checksums_url)?;
    if RELEASE_PUBLIC_KEYS.is_empty() {
        return Ok((manifest, ManifestTrust::ChecksumOnly));
    }
    let signature = crate::net::get_text(&format!("{checksums_url}{SIGNATURE_SUFFIX}"))
        .context("download the release manifest signature")?;
    verify_manifest(RELEASE_PUBLIC_KEYS, manifest.as_bytes(), &signature, tag)?;
    Ok((manifest, ManifestTrust::Signed))
}

/// Verify a minisign signature over `manifest`. When `tag` is set, the signed trusted comment must
/// name that release.
pub fn verify_manifest(
    keys: &[&str],
    manifest: &[u8],
    signature: &str,
    tag: Option<&str>,
) -> Result<()> {
    let signature =
        Signature::decode(signature).map_err(|e| anyhow!("malformed manifest signature: {e}"))?;
    let mut trusted = false;
    for key in keys {
        let key =
            PublicKey::from_base64(key).map_err(|e| anyhow!("invalid release public key: {e}"))?;
        trusted |= key.verify(manifest, &signature, false).is_ok();
    }
    if !trusted {
        bail!("the release manifest signature does not match a trusted Burnstick release key");
    }
    if let Some(tag) = tag {
        let expected = format!("tag:{tag}");
        if !signature
            .trusted_comment()
            .split_whitespace()
            .any(|word| word == expected)
        {
            bail!("the release manifest signature is not for {tag}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixture made with minisign and a throwaway key that was deleted afterwards.
    const PUBLIC_KEY: &str = "RWThUZKlXRlIpzTKaLtFelf73cJOhvHkVOj6jUevrYCN7e0Q3nzZgcaD";
    const MANIFEST: &[u8] = b"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  burnstick-linux-x86_64\n";
    const SIGNATURE: &str = "untrusted comment: signature from minisign secret key\nRUThUZKlXRlIp6Sfl2bTdBA1g0hperswMkJqxrVgiuctiW+SMsbKI9d5UZt5wrCGK2k7J9AtgMkGlHa5yIQprmIR/J6dzCXpgws=\ntrusted comment: burnstick tag:v1.2.3\nt8XkFuSPo8c2SvGa0wTsg1ELxHsR3faNm7gHxKgdiLsKvhJH/7KpJg4smbS9emrsihChYTt+DoKrx5clku9dDQ==\n";

    #[test]
    fn accepts_a_manifest_signed_for_the_expected_tag() {
        verify_manifest(&[PUBLIC_KEY], MANIFEST, SIGNATURE, Some("v1.2.3")).unwrap();
        verify_manifest(&[PUBLIC_KEY], MANIFEST, SIGNATURE, None).unwrap();
    }

    #[test]
    fn rejects_altered_replayed_or_untrusted_manifests() {
        let mut altered = MANIFEST.to_vec();
        altered[0] ^= 1;
        assert!(verify_manifest(&[PUBLIC_KEY], &altered, SIGNATURE, None).is_err());
        // A genuine signature for an older release must not authorise a newer tag.
        assert!(verify_manifest(&[PUBLIC_KEY], MANIFEST, SIGNATURE, Some("v1.2.4")).is_err());
        assert!(verify_manifest(&[PUBLIC_KEY], MANIFEST, SIGNATURE, Some("v1.2")).is_err());
        assert!(verify_manifest(&[], MANIFEST, SIGNATURE, None).is_err());
        assert!(verify_manifest(&[PUBLIC_KEY], MANIFEST, "not a signature", None).is_err());
    }

    #[test]
    fn embedded_release_keys_are_well_formed() {
        for key in RELEASE_PUBLIC_KEYS {
            PublicKey::from_base64(key).unwrap();
        }
    }
}

//! Minisign signing for tests: deterministic Ed25519 keys and prehashed
//! signatures in the format the `minisign` tool writes.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use blake2::{Blake2b512, Digest as _};
use ed25519_compact::{KeyPair, Seed};

/// A test signing key derived from one seed byte.
pub(crate) struct TestKey {
    pair: KeyPair,
    id: [u8; 8],
}

impl TestKey {
    pub(crate) fn new(seed: u8) -> Self {
        Self {
            pair: KeyPair::from_seed(Seed::new([seed; 32])),
            id: [seed; 8],
        }
    }

    /// A key with its own ID, to share one with another key.
    pub(crate) fn with_id(seed: u8, id: [u8; 8]) -> Self {
        Self {
            id,
            ..Self::new(seed)
        }
    }

    /// The public key as `minisign.pub`'s second line spells it.
    pub(crate) fn public(&self) -> String {
        let mut bytes = b"Ed".to_vec();
        bytes.extend_from_slice(&self.id);
        bytes.extend_from_slice(&self.pair.pk[..]);
        STANDARD.encode(bytes)
    }

    /// A prehashed (`ED`) signature of `bytes`, the format current minisign
    /// writes by default.
    pub(crate) fn sign(&self, bytes: &[u8]) -> String {
        self.signature(b"ED", &Blake2b512::digest(bytes))
    }

    /// A legacy (`Ed`) signature over the raw bytes.
    pub(crate) fn sign_legacy(&self, bytes: &[u8]) -> String {
        self.signature(b"Ed", bytes)
    }

    fn signature(&self, algorithm: &[u8; 2], message: &[u8]) -> String {
        let trusted = "timestamp:1764115200\tfile:test";
        let signature = self.pair.sk.sign(message, None);
        let mut line = algorithm.to_vec();
        line.extend_from_slice(&self.id);
        line.extend_from_slice(&signature[..]);
        let mut global = signature.to_vec();
        global.extend_from_slice(trusted.as_bytes());
        let global = self.pair.sk.sign(global, None);
        format!(
            "untrusted comment: signature from a test key\n{}\ntrusted comment: {trusted}\n{}\n",
            STANDARD.encode(line),
            STANDARD.encode(&global[..])
        )
    }
}

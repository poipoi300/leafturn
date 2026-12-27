//! Fixtures for tests of code that verifies plugins: minisign keys that
//! sign as the `minisign` tool does (deterministic Ed25519, prehashed), a
//! Wasm manifest and an index.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use blake2::{Blake2b512, Digest as _};
use ed25519_compact::{KeyPair, Seed};

/// A test signing key derived from one seed byte.
pub struct TestKey {
    pair: KeyPair,
    id: [u8; 8],
}

impl TestKey {
    /// The key derived from `seed`, with an ID of eight `seed` bytes.
    #[must_use]
    pub fn new(seed: u8) -> Self {
        Self {
            pair: KeyPair::from_seed(Seed::new([seed; 32])),
            id: [seed; 8],
        }
    }

    /// A key with its own ID, to share one with another key.
    #[must_use]
    pub fn with_id(seed: u8, id: [u8; 8]) -> Self {
        Self {
            id,
            ..Self::new(seed)
        }
    }

    /// The public key as `minisign.pub`'s second line spells it.
    #[must_use]
    pub fn public(&self) -> String {
        let mut bytes = b"Ed".to_vec();
        bytes.extend_from_slice(&self.id);
        bytes.extend_from_slice(&self.pair.pk[..]);
        STANDARD.encode(bytes)
    }

    /// A prehashed (`ED`) signature of `bytes`, the format current minisign
    /// writes by default.
    #[must_use]
    pub fn sign(&self, bytes: &[u8]) -> String {
        self.signature(b"ED", &Blake2b512::digest(bytes))
    }

    /// A legacy (`Ed`) signature over the raw bytes.
    #[must_use]
    pub fn sign_legacy(&self, bytes: &[u8]) -> String {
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

/// A complete Wasm manifest for `id`, version 1.2.0, whose payload is the
/// file `payload`.
#[must_use]
pub fn wasm_manifest(id: &str, payload: &str) -> String {
    format!(
        r#"schema = 1

[plugin]
id = "{id}"
name = "Test plugin"
version = "1.2.0"
api = "1.0"
kind = "wasm"
payload = "{payload}"
license = "MIT"

[provides]
media = ["still"]
extensions = ["tst"]
"#
    )
}

/// An index at `serial` listing `entries`, each one entry's JSON.
#[must_use]
pub fn index_json(serial: u64, entries: &[String]) -> String {
    format!(
        r#"{{"schema": 1, "serial": {serial}, "plugins": [{}]}}"#,
        entries.join(", ")
    )
}

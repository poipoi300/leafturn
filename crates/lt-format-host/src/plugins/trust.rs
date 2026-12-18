//! Trust levels (PLAN §6.3) and the minisign keys that make a plugin or the
//! plugin index `signed`.
//!
//! A key is trusted when the application bundles it or the user pins it.
//! Only a key the application bundles as an index key, with the oldest
//! index serial its release accepts, may sign the plugin index.
//! Only prehashed signatures (minisign 0.8 and later) verify; legacy ones
//! are refused rather than checked over the raw bytes.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use minisign_verify::{Error as MinisignError, PublicKey, Signature};

use super::discovery::MAX_SIGNATURE_BYTES;
use super::index::MAX_SERIAL;
use super::manifest::PluginKind;

/// How far Leafturn trusts a provider, stored with its approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TrustLevel {
    /// Compiled into the application.
    Builtin,
    /// Its manifest carries a valid signature from a trusted key.
    Signed,
    /// An unsigned Wasm component the user enabled; shows a banner while
    /// active.
    UserWasm,
    /// An unsigned native worker, off unless its exact hash is approved;
    /// shows a banner while active.
    UserNative,
}

impl TrustLevel {
    /// Every level, most trusted first.
    pub const ALL: [Self; 4] = [
        Self::Builtin,
        Self::Signed,
        Self::UserWasm,
        Self::UserNative,
    ];

    /// The spelling the plugin state file stores.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Signed => "signed",
            Self::UserWasm => "user-wasm",
            Self::UserNative => "user-native",
        }
    }

    /// Reads a stored spelling.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|level| level.name() == name)
    }

    /// What the plugin manager calls it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Builtin => "Built-in",
            Self::Signed => "Signed",
            Self::UserWasm => "Unsigned Wasm",
            Self::UserNative => "Unsigned native",
        }
    }

    /// Whether an active provider at this level keeps a banner on screen.
    #[must_use]
    pub const fn shows_banner(self) -> bool {
        matches!(self, Self::UserWasm | Self::UserNative)
    }

    /// The level of an unsigned plugin of `kind`.
    #[must_use]
    pub const fn unsigned(kind: PluginKind) -> Self {
        match kind {
            PluginKind::Wasm => Self::UserWasm,
            PluginKind::Native => Self::UserNative,
        }
    }
}

/// Where a trusted key comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyOrigin {
    /// Shipped with the application.
    Bundled,
    /// Pinned by the user in the plugin manager.
    Pinned,
}

/// A minisign public key Leafturn trusts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedKey {
    /// Who the key belongs to, as the user or the application names it.
    pub name: String,
    /// The key's base64 line, as `minisign.pub` holds it.
    pub encoded: String,
    /// Where it comes from.
    pub origin: KeyOrigin,
    key: PublicKey,
    index_floor: Option<u64>,
}

impl TrustedKey {
    /// For a key bundled to sign the plugin index, the oldest index serial
    /// its release accepts; `None` for a key that may not sign the index.
    #[must_use]
    pub const fn index_floor(&self) -> Option<u64> {
        self.index_floor
    }
}

/// A key the trust store refuses.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TrustError {
    /// Not a minisign Ed25519 public key.
    #[error("`{0}` is not a minisign public key")]
    Malformed(String),
    /// A key without a name to show.
    #[error("a trusted key needs a name of 1-64 characters on one line")]
    Name,
    /// The key is already trusted.
    #[error("key {0} is already trusted")]
    Duplicate(String),
    /// Bundled keys cannot be removed, and unknown ones are not there.
    #[error("key {0} is not a pinned key")]
    NotPinned(String),
    /// An index floor beyond any serial an index may carry.
    #[error("index floor {0} is above the largest index serial")]
    Floor(u64),
}

/// The outcome of checking a signature against the trust store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// A trusted key signed exactly these bytes.
    Trusted {
        /// The key's name.
        name: String,
        /// The key's base64 line.
        encoded: String,
        /// Whether Leafturn ships the key or the user pinned it.
        origin: KeyOrigin,
    },
    /// A well-formed signature from a key Leafturn does not trust.
    UnknownKey,
    /// The signature does not hold: changed bytes, a legacy signature or an
    /// unreadable file.
    Invalid(String),
}

/// The keys whose signatures make a plugin, or the plugin index, `signed`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustStore {
    keys: Vec<TrustedKey>,
}

/// Reads a key from its base64 line, or from a whole `minisign.pub` file,
/// whose last line is the key.
fn read_key(text: &str) -> Result<(String, PublicKey), TrustError> {
    let line = text
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or_default();
    PublicKey::from_base64(line)
        .map(|key| (line.to_owned(), key))
        .map_err(|_| TrustError::Malformed(line.to_owned()))
}

/// The key ID and Ed25519 key of an encoded minisign public key, without the
/// algorithm header, whose spelling (`Ed` or `ED`) names no other key.
fn key_material(encoded: &str) -> Option<Vec<u8>> {
    let bytes = STANDARD.decode(encoded).ok()?;
    (bytes.len() == 42).then(|| bytes[2..].to_vec())
}

impl TrustStore {
    /// Trusts the application's bundled keys.
    ///
    /// # Errors
    ///
    /// The first key that does not read, or a duplicate.
    pub fn bundled<'a>(
        keys: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self, TrustError> {
        let mut store = Self::default();
        for (name, key) in keys {
            store.add(name, key, KeyOrigin::Bundled)?;
        }
        Ok(store)
    }

    /// Trusts `key`, from its base64 line or a whole `minisign.pub` file.
    ///
    /// # Errors
    ///
    /// [`TrustError`] for a malformed or duplicate key or a missing name.
    pub fn add(&mut self, name: &str, key: &str, origin: KeyOrigin) -> Result<(), TrustError> {
        self.insert(name, key, origin, None)
    }

    /// Bundles `key` as one that may sign the plugin index. `min_serial` is
    /// the serial of the newest index published when the release was cut:
    /// an index older than the highest floor in the store is refused, even
    /// on a profile's first fetch, so an old signed index cannot be replayed
    /// to it.
    ///
    /// # Errors
    ///
    /// [`TrustError::Floor`] for a floor above 2^53 - 1, and the errors of
    /// [`Self::add`].
    pub fn add_index_key(
        &mut self,
        name: &str,
        key: &str,
        min_serial: u64,
    ) -> Result<(), TrustError> {
        if min_serial > MAX_SERIAL {
            return Err(TrustError::Floor(min_serial));
        }
        self.insert(name, key, KeyOrigin::Bundled, Some(min_serial))
    }

    fn insert(
        &mut self,
        name: &str,
        key: &str,
        origin: KeyOrigin,
        index_floor: Option<u64>,
    ) -> Result<(), TrustError> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
            return Err(TrustError::Name);
        }
        let (encoded, key) = read_key(key)?;
        let material = key_material(&encoded);
        if self.keys.iter().any(|known| {
            known.encoded == encoded
                || material.is_some() && key_material(&known.encoded) == material
        }) {
            return Err(TrustError::Duplicate(encoded));
        }
        self.keys.push(TrustedKey {
            name: name.to_owned(),
            encoded,
            origin,
            key,
            index_floor,
        });
        Ok(())
    }

    /// The oldest index serial accepted: the highest floor among the index
    /// keys, whichever of them signed. `None` when no key may sign the index.
    #[must_use]
    pub fn index_floor(&self) -> Option<u64> {
        self.keys.iter().filter_map(TrustedKey::index_floor).max()
    }

    /// Stops trusting a pinned key.
    ///
    /// # Errors
    ///
    /// [`TrustError::NotPinned`] for a bundled or unknown key.
    pub fn remove(&mut self, encoded: &str) -> Result<TrustedKey, TrustError> {
        let index = self
            .keys
            .iter()
            .position(|key| key.encoded == encoded && key.origin == KeyOrigin::Pinned)
            .ok_or_else(|| TrustError::NotPinned(encoded.to_owned()))?;
        Ok(self.keys.remove(index))
    }

    /// The trusted keys, bundled and pinned, in the order they were added.
    #[must_use]
    pub fn keys(&self) -> &[TrustedKey] {
        &self.keys
    }

    /// Checks a minisign signature of exactly `bytes`. Keys may share a key
    /// ID, so every key is tried before the signature is called invalid.
    #[must_use]
    pub fn verify(&self, bytes: &[u8], signature: &str) -> Verdict {
        if signature.len() > usize::try_from(MAX_SIGNATURE_BYTES).unwrap_or(usize::MAX) {
            return Verdict::Invalid(format!(
                "the signature is larger than {MAX_SIGNATURE_BYTES} bytes"
            ));
        }
        let signature = match Signature::decode(signature) {
            Ok(signature) => signature,
            Err(error) => return Verdict::Invalid(format!("unreadable signature: {error}")),
        };
        let mut failure = None;
        for key in &self.keys {
            match key.key.verify(bytes, &signature, false) {
                Ok(()) => {
                    return Verdict::Trusted {
                        name: key.name.clone(),
                        encoded: key.encoded.clone(),
                        origin: key.origin,
                    };
                }
                Err(MinisignError::UnexpectedKeyId) => {}
                Err(MinisignError::UnexpectedAlgorithm) => {
                    return Verdict::Invalid(
                        "a legacy signature; sign again with a current minisign, without `-l`"
                            .into(),
                    );
                }
                Err(error) => {
                    failure.get_or_insert_with(|| error.to_string());
                }
            }
        }
        failure.map_or(Verdict::UnknownKey, Verdict::Invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::testing::TestKey;

    /// A real minisign signature and key, from minisign-verify's
    /// documentation, so the test signer is held to the actual tool.
    const MINISIGN_KEY: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
    const MINISIGN_SIGNATURE: &str = "untrusted comment: signature from minisign secret key
RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=
trusted comment: timestamp:1633700835\tfile:test\tprehashed
wLMDjy9FLAuxZ3q4NlEvkgtyhrr0gtTu6KC4KBJdITbbOeAi1zBIYo0v4iTgt8jJpIidRJnp94ABQkJAgAooBQ==";

    #[test]
    fn levels_round_trip_and_only_unsigned_ones_show_a_banner() {
        for level in TrustLevel::ALL {
            assert_eq!(TrustLevel::parse(level.name()), Some(level));
            assert!(!level.label().is_empty());
        }
        assert_eq!(TrustLevel::parse("trusted"), None);
        let banners: Vec<_> = TrustLevel::ALL
            .into_iter()
            .filter(|level| level.shows_banner())
            .collect();
        assert_eq!(banners, [TrustLevel::UserWasm, TrustLevel::UserNative]);
        assert_eq!(TrustLevel::unsigned(PluginKind::Wasm), TrustLevel::UserWasm);
        assert_eq!(
            TrustLevel::unsigned(PluginKind::Native),
            TrustLevel::UserNative
        );
    }

    #[test]
    fn a_signature_made_by_the_minisign_tool_verifies() {
        let store = TrustStore::bundled([("minisign docs", MINISIGN_KEY)]).unwrap();
        assert_eq!(
            store.verify(b"test", MINISIGN_SIGNATURE),
            Verdict::Trusted {
                name: "minisign docs".into(),
                encoded: MINISIGN_KEY.into(),
                origin: KeyOrigin::Bundled
            }
        );
        assert!(matches!(
            store.verify(b"tesT", MINISIGN_SIGNATURE),
            Verdict::Invalid(_)
        ));
    }

    #[test]
    fn trusted_keys_verify_their_own_signatures_only() {
        let (ours, theirs) = (TestKey::new(1), TestKey::new(2));
        let mut store = TrustStore::bundled([("Leafturn", ours.public().as_str())]).unwrap();
        let manifest = b"schema = 1\n";
        assert!(matches!(
            store.verify(manifest, &ours.sign(manifest)),
            Verdict::Trusted { name, .. } if name == "Leafturn"
        ));
        assert_eq!(
            store.verify(manifest, &theirs.sign(manifest)),
            Verdict::UnknownKey
        );
        assert_eq!(
            store.verify(b"schema = 2\n", &ours.sign(manifest)),
            Verdict::Invalid("The signature verification failed".into())
        );
        assert_eq!(
            store.verify(manifest, &ours.sign_legacy(manifest)),
            Verdict::Invalid(
                "a legacy signature; sign again with a current minisign, without `-l`".into()
            )
        );
        assert!(matches!(
            store.verify(manifest, "not a signature"),
            Verdict::Invalid(reason) if reason.starts_with("unreadable signature")
        ));
        let pub_file = format!(
            "untrusted comment: minisign public key\n{}\n\n",
            theirs.public()
        );
        store
            .add(" Example Co ", &pub_file, KeyOrigin::Pinned)
            .unwrap();
        assert!(matches!(
            store.verify(manifest, &theirs.sign(manifest)),
            Verdict::Trusted { name, encoded, origin: KeyOrigin::Pinned }
                if name == "Example Co" && encoded == theirs.public()
        ));
        assert_eq!(store.keys().len(), 2);
    }

    #[test]
    fn keys_sharing_a_key_id_are_all_tried() {
        let (first, second, stranger) = (
            TestKey::with_id(5, [9; 8]),
            TestKey::with_id(6, [9; 8]),
            TestKey::with_id(7, [9; 8]),
        );
        let mut store = TrustStore::default();
        store
            .add("First", &first.public(), KeyOrigin::Bundled)
            .unwrap();
        store
            .add("Second", &second.public(), KeyOrigin::Pinned)
            .unwrap();
        let manifest = b"schema = 1\n";
        for (key, name) in [(&first, "First"), (&second, "Second")] {
            assert!(matches!(
                store.verify(manifest, &key.sign(manifest)),
                Verdict::Trusted { name: found, .. } if found == name
            ));
        }
        // Wrong bytes, or a key nobody trusts: invalid, not unknown, since
        // a trusted key's ID matched.
        for signature in [second.sign(b"other"), stranger.sign(manifest)] {
            assert_eq!(
                store.verify(manifest, &signature),
                Verdict::Invalid("The signature verification failed".into())
            );
        }
        // A key ID no trusted key has stays unknown.
        assert_eq!(
            store.verify(manifest, &TestKey::new(8).sign(manifest)),
            Verdict::UnknownKey
        );
    }

    #[test]
    fn one_key_is_never_trusted_twice_under_either_header_spelling() {
        use base64::Engine as _;
        let key = TestKey::new(10).public();
        let mut bytes = STANDARD.decode(&key).unwrap();
        bytes[1] = b'D';
        let respelled = STANDARD.encode(&bytes);
        assert_ne!(respelled, key);
        let mut store = TrustStore::default();
        store.add("one", &key, KeyOrigin::Pinned).unwrap();
        assert_eq!(
            store.add("two", &respelled, KeyOrigin::Pinned),
            Err(TrustError::Duplicate(respelled))
        );
        assert_eq!(store.keys().len(), 1);
    }

    #[test]
    fn a_signature_over_the_size_limit_is_refused_unread() {
        let key = TestKey::new(11);
        let store = TrustStore::bundled([("k", key.public().as_str())]).unwrap();
        let big = "a".repeat(usize::try_from(MAX_SIGNATURE_BYTES).unwrap() + 1);
        assert_eq!(
            store.verify(b"x", &big),
            Verdict::Invalid("the signature is larger than 4096 bytes".into())
        );
        let fine = key.sign(b"x");
        assert!(fine.len() < 1024);
        assert!(matches!(store.verify(b"x", &fine), Verdict::Trusted { .. }));
    }

    #[test]
    fn the_store_refuses_bad_names_malformed_and_duplicate_keys() {
        let key = TestKey::new(3).public();
        let mut store = TrustStore::default();
        assert_eq!(
            store.add("", &key, KeyOrigin::Pinned),
            Err(TrustError::Name)
        );
        assert_eq!(
            store.add("a\nb", &key, KeyOrigin::Pinned),
            Err(TrustError::Name)
        );
        assert_eq!(
            store.add("x", "RWQ", KeyOrigin::Pinned),
            Err(TrustError::Malformed("RWQ".into()))
        );
        store.add("x", &key, KeyOrigin::Bundled).unwrap();
        assert_eq!(
            store.add("y", &key, KeyOrigin::Pinned),
            Err(TrustError::Duplicate(key.clone()))
        );
        assert_eq!(store.remove(&key), Err(TrustError::NotPinned(key.clone())));
        let pinned = TestKey::new(4).public();
        store.add("pinned", &pinned, KeyOrigin::Pinned).unwrap();
        assert_eq!(store.remove(&pinned).unwrap().name, "pinned");
        assert!(TrustStore::bundled([("bad", "x")]).is_err());
    }

    #[test]
    fn index_keys_carry_the_floor_their_release_accepts() {
        let mut store = TrustStore::default();
        assert_eq!(store.index_floor(), None);
        let plugins = TestKey::new(3).public();
        store.add("Plugins", &plugins, KeyOrigin::Bundled).unwrap();
        assert_eq!(store.index_floor(), None, "a plugin key has no floor");
        assert_eq!(store.keys()[0].index_floor(), None);
        let (old, new) = (TestKey::new(4).public(), TestKey::new(5).public());
        store.add_index_key("Current", &new, 12).unwrap();
        store.add_index_key("Retiring", &old, 3).unwrap();
        assert_eq!(store.index_floor(), Some(12), "the highest floor holds");
        let key = &store.keys()[2];
        assert_eq!(
            (key.origin, key.index_floor()),
            (KeyOrigin::Bundled, Some(3))
        );
        assert_eq!(store.remove(&old), Err(TrustError::NotPinned(old.clone())));
        assert_eq!(
            store.add_index_key("Again", &plugins, 1),
            Err(TrustError::Duplicate(plugins))
        );
        let largest = (1 << 53) - 1;
        let edge = TestKey::new(6).public();
        assert_eq!(
            store.add_index_key("Beyond", &edge, largest + 1),
            Err(TrustError::Floor(largest + 1))
        );
        assert_eq!(
            TrustError::Floor(largest + 1).to_string(),
            "index floor 9007199254740992 is above the largest index serial"
        );
        store.add_index_key("Edge", &edge, largest).unwrap();
        assert_eq!(store.index_floor(), Some(largest));
    }
}

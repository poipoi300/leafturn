use std::fs;
use std::time::{Duration, SystemTime};

use lt_format_api::{
    AccessClass, ByteSource, FormatProvider, MediaClass, ProbeResult, ProviderError, Session,
};

use super::*;
use crate::plugins::discovery::tests::{plugin, wasm_plugin};
use crate::plugins::index::tests::{entry_json, index_json};
use crate::plugins::index::{FileSource, IndexEntry, PackageSource};
use crate::plugins::load::{Loader, PluginError};
use crate::plugins::manifest::tests::wasm_manifest;
use crate::plugins::stage::tests::{package, zip};
use crate::plugins::testing::TestKey;
use crate::registry::{Executor, Registration};

struct Setup {
    dir: tempfile::TempDir,
    bundled: TrustStore,
    runnable: Vec<PluginKind>,
}

impl Setup {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            bundled: TrustStore::default(),
            runnable: vec![PluginKind::Wasm, PluginKind::Native],
        }
    }

    fn user(&self) -> PathBuf {
        self.dir.path().join("user")
    }

    fn state_path(&self) -> PathBuf {
        self.dir.path().join("config/plugins.toml")
    }

    fn store(&self) -> Store {
        Store::new(self.dir.path().join("store"))
    }

    fn config(&self) -> ManagerConfig {
        ManagerConfig {
            state_path: Some(self.state_path()),
            bundled_keys: self.bundled.clone(),
            builtins: vec![ProviderInfo {
                id: "org.leafturn.png".into(),
                version: "1".into(),
                media: vec![MediaClass::Still],
                extensions: vec!["png".into()],
            }],
            runnable: self.runnable.clone(),
            ..ManagerConfig::new(Roots::new([], None, Some(self.user()), None), self.store())
        }
    }

    fn open(&self) -> PluginManager {
        PluginManager::open(self.config()).unwrap()
    }

    /// Drops an unsigned Wasm plugin into the user directory.
    fn drop_wasm(&self, folder: &str, id: &str, payload: &[u8]) {
        wasm_plugin(&self.user().join(folder), id, payload);
    }
}

fn review(manager: &PluginManager, id: &str) -> Review {
    manager.status(id).unwrap().review().unwrap()
}

fn detail<'a>(manager: &'a PluginManager, id: &str) -> &'a PluginDetail {
    manager.status(id).unwrap().plugin.as_ref().unwrap()
}

#[test]
fn a_dropped_plugin_starts_disabled_showing_its_hash_and_request() {
    let setup = Setup::new();
    setup.drop_wasm("a", "org.example.a", b"payload");
    let manager = setup.open();
    let status = manager.status("org.example.a").unwrap();
    assert_eq!(status.activation, Activation::Disabled);
    assert_eq!(status.trust, TrustLevel::UserWasm);
    assert!(!status.is_active());
    let plugin = status.plugin.as_ref().unwrap();
    assert_eq!(plugin.hash, PayloadHash::of(b"payload"));
    assert_eq!(plugin.requested, Grant::new([MediaClass::Still], [], 256));
    assert_eq!(plugin.root, RootKind::User);
    assert!(plugin.problems.is_empty());
    assert_eq!(
        status.review(),
        Some(Review {
            id: "org.example.a".into(),
            hash: PayloadHash::of(b"payload"),
            grant: Grant::new([MediaClass::Still], [], 256),
        })
    );
    assert!(manager.banner().is_empty());
    assert_eq!(
        manager.load("org.example.a", &Loader::new()).err(),
        Some(PluginError::NotEnabled("org.example.a".into()))
    );
    assert!(
        !setup.store().contains(PayloadHash::of(b"payload")),
        "nothing copied yet"
    );
    assert!(!setup.state_path().exists(), "nothing saved yet");
    let ids: Vec<_> = manager
        .statuses()
        .iter()
        .map(|status| status.id.as_str())
        .collect();
    assert_eq!(
        ids,
        ["org.leafturn.png", "org.example.a"],
        "built-ins first"
    );
}

#[test]
fn enabling_takes_the_exact_review_and_survives_a_restart() {
    let setup = Setup::new();
    setup.drop_wasm("a", "org.example.a", b"payload");
    let mut manager = setup.open();
    let shown = review(&manager, "org.example.a");
    let mut stale = shown.clone();
    stale.hash = PayloadHash::of(b"other");
    assert_eq!(
        manager.enable(&stale),
        Err(ManagerError::Stale("org.example.a".into()))
    );
    let mut wider = shown.clone();
    wider.grant = Grant::new([MediaClass::Still], [], 512);
    assert_eq!(
        manager.enable(&wider),
        Err(ManagerError::Stale("org.example.a".into()))
    );
    manager.enable(&shown).unwrap();
    assert_eq!(
        manager.status("org.example.a").unwrap().activation,
        Activation::Enabled
    );
    assert!(setup.store().contains(shown.hash));
    let approval = manager.approval("org.example.a").unwrap();
    assert_eq!(
        (approval.hash, approval.trust, approval.enabled),
        (shown.hash, TrustLevel::UserWasm, true)
    );
    let banner: Vec<_> = manager
        .banner()
        .iter()
        .map(|(status, trust, _)| (status.id.as_str(), *trust))
        .collect();
    assert_eq!(
        banner,
        [("org.example.a", TrustLevel::UserWasm)],
        "an unsigned plugin keeps a banner up"
    );

    let reopened = setup.open();
    assert_eq!(
        reopened.status("org.example.a").unwrap().activation,
        Activation::Enabled
    );
    let unknown = Review {
        id: "org.example.none".into(),
        ..shown
    };
    assert_eq!(
        manager.enable(&unknown),
        Err(ManagerError::Unknown("org.example.none".into()))
    );
    let builtin = Review {
        id: "org.leafturn.png".into(),
        ..unknown
    };
    assert_eq!(
        manager.enable(&builtin),
        Err(ManagerError::Builtin("org.leafturn.png".into()))
    );
}

#[test]
fn a_changed_payload_waits_for_review_while_the_approved_copy_serves() {
    let setup = Setup::new();
    setup.drop_wasm("a", "org.example.a", b"v1");
    let mut manager = setup.open();
    manager.enable(&review(&manager, "org.example.a")).unwrap();

    // An update that changes the payload and asks for more memory.
    let manifest =
        wasm_manifest("org.example.a", "plugin.wasm") + "\n[capabilities]\nmemory-mib = 512\n";
    plugin(&setup.user().join("a"), &manifest, "plugin.wasm", b"v2");
    manager.rescan();
    let status = manager.status("org.example.a").unwrap();
    let Activation::Pending(pending) = &status.activation else {
        panic!("{:?}", status.activation);
    };
    assert_eq!(pending.approved, PayloadHash::of(b"v1"));
    assert!(pending.keeps_running);
    assert!(pending.payload_changed);
    assert_eq!(pending.added.memory_mib, Some((256, 512)));
    assert!(status.is_active());
    let active = manager.active(status).unwrap();
    assert_eq!(
        active.hash,
        PayloadHash::of(b"v1"),
        "the approved copy serves"
    );
    assert_eq!(
        active.grant.memory_mib(),
        256,
        "with the approved grant only"
    );
    assert_eq!(
        active.source, None,
        "never re-stocked from the changed folder"
    );

    // Accepting the update approves exactly what is there now.
    manager.enable(&review(&manager, "org.example.a")).unwrap();
    let status = manager.status("org.example.a").unwrap();
    assert_eq!(status.activation, Activation::Enabled);
    assert_eq!(manager.active(status).unwrap().grant.memory_mib(), 512);
    assert_eq!(
        manager.collect_garbage(),
        Ok(1),
        "the old copy is no longer needed"
    );
    assert!(!setup.store().contains(PayloadHash::of(b"v1")));
}

#[test]
fn a_grown_request_waits_even_when_the_payload_is_unchanged() {
    let setup = Setup::new();
    setup.drop_wasm("a", "org.example.a", b"same");
    let mut manager = setup.open();
    manager.enable(&review(&manager, "org.example.a")).unwrap();
    let wider = wasm_manifest("org.example.a", "plugin.wasm")
        .replace("[\"still\"]", "[\"still\", \"archive\"]");
    fs::write(setup.user().join("a").join(MANIFEST_FILE), wider).unwrap();
    manager.rescan();
    let Activation::Pending(pending) = &manager.status("org.example.a").unwrap().activation else {
        panic!("a new media class needs review");
    };
    assert!(!pending.payload_changed);
    assert_eq!(pending.added.media, [MediaClass::Archive]);

    // Asking for less than was approved needs no review.
    let smaller =
        wasm_manifest("org.example.a", "plugin.wasm") + "\n[capabilities]\nmemory-mib = 64\n";
    fs::write(setup.user().join("a").join(MANIFEST_FILE), smaller).unwrap();
    manager.rescan();
    let status = manager.status("org.example.a").unwrap();
    assert_eq!(status.activation, Activation::Enabled);
    assert_eq!(
        manager.active(status).unwrap().grant.memory_mib(),
        64,
        "runs with what it asks for"
    );
}

#[test]
fn an_update_with_problems_waits_while_the_approved_copy_serves() {
    let setup = Setup::new();
    setup.drop_wasm("a", "org.example.a", b"v1");
    let mut manager = setup.open();
    manager.enable(&review(&manager, "org.example.a")).unwrap();
    let clock =
        wasm_manifest("org.example.a", "plugin.wasm") + "\n[capabilities]\nrequest = [\"clock\"]\n";
    plugin(&setup.user().join("a"), &clock, "plugin.wasm", b"v2");
    manager.rescan();
    let status = manager.status("org.example.a").unwrap();
    let Activation::Pending(pending) = &status.activation else {
        panic!("{:?}", status.activation);
    };
    assert!(pending.keeps_running);
    assert_eq!(pending.added.capabilities, [Capability::Clock]);
    assert_eq!(status.review(), None, "the update cannot be accepted");
    assert_eq!(
        manager.active(status).unwrap().hash,
        PayloadHash::of(b"v1"),
        "the approved copy serves"
    );
    let forced = Review {
        id: "org.example.a".into(),
        hash: PayloadHash::of(b"v2"),
        grant: detail(&manager, "org.example.a").requested.clone(),
    };
    assert!(matches!(
        manager.enable(&forced),
        Err(ManagerError::Blocked { .. })
    ));
}

#[test]
fn an_approved_copy_of_a_kind_the_application_no_longer_runs_stays_off() {
    let setup = Setup::new();
    let native = wasm_manifest("org.example.native", "worker")
        .replace("kind = \"wasm\"", "kind = \"native\"")
        + "\n[capabilities]\nrequest = [\"fd\"]\n";
    let dir = setup.user().join("native");
    plugin(&dir, &native, "worker", b"v1");
    // The state can have been written by another build that ran native plugins.
    let id = "org.example.native";
    let hash = PayloadHash::of(b"v1");
    let mut state = PluginState::default();
    let grant = detail(&setup.open(), id).requested.clone();
    state.approvals.insert(
        id.into(),
        Approval {
            kind: PluginKind::Native,
            hash,
            grant,
            trust: TrustLevel::UserNative,
            enabled: true,
        },
    );
    setup
        .store()
        .admit(&dir.join("worker"), hash, true)
        .unwrap();
    state.save(&setup.state_path()).unwrap();
    fs::write(dir.join("worker"), b"v2").unwrap();
    let mut config = setup.config();
    if Loader::supports_native_plugins() {
        config.runnable = vec![PluginKind::Wasm];
    }
    let manager = PluginManager::open(config).unwrap();
    let status = manager.status("org.example.native").unwrap();
    assert!(
        matches!(&status.activation, Activation::Pending(pending) if !pending.keeps_running),
        "{:?}",
        status.activation
    );
    assert!(!status.is_active());
    assert_eq!(
        manager.load("org.example.native", &Loader::new()).err(),
        Some(PluginError::NotEnabled("org.example.native".into()))
    );
    let mut registry = Registry::default();
    assert!(
        manager
            .register_active(&mut registry, &Loader::new())
            .is_empty()
    );
    assert!(
        registry.candidates(b"x", None).is_empty(),
        "nothing started"
    );
}

#[test]
fn a_pending_change_without_an_approved_copy_runs_nothing() {
    let setup = Setup::new();
    setup.drop_wasm("a", "org.example.a", b"v1");
    let mut manager = setup.open();
    manager.enable(&review(&manager, "org.example.a")).unwrap();
    setup.drop_wasm("a", "org.example.a", b"v2");
    fs::remove_file(setup.store().path(PayloadHash::of(b"v1"))).unwrap();
    manager.rescan();
    let status = manager.status("org.example.a").unwrap();
    assert!(matches!(&status.activation, Activation::Pending(pending) if !pending.keeps_running));
    assert!(!status.is_active());
    assert_eq!(
        manager.load("org.example.a", &Loader::new()).err(),
        Some(PluginError::NotEnabled("org.example.a".into()))
    );
}

#[test]
fn disabling_keeps_the_approval_and_forgetting_drops_it() {
    let setup = Setup::new();
    setup.drop_wasm("a", "org.example.a", b"payload");
    let mut manager = setup.open();
    manager.disable("org.example.a").unwrap();
    assert!(
        manager.approval("org.example.a").is_none(),
        "nothing to keep yet"
    );
    manager.enable(&review(&manager, "org.example.a")).unwrap();
    manager.disable("org.example.a").unwrap();
    assert_eq!(
        manager.status("org.example.a").unwrap().activation,
        Activation::Disabled
    );
    assert!(!manager.approval("org.example.a").unwrap().enabled);
    assert!(setup.store().contains(PayloadHash::of(b"payload")));
    manager.forget("org.example.a").unwrap();
    assert!(manager.approval("org.example.a").is_none());
    manager.forget("org.example.a").unwrap();
    assert_eq!(manager.collect_garbage(), Ok(1));
    assert_eq!(
        manager.disable("org.example.none"),
        Err(ManagerError::Unknown("org.example.none".into()))
    );
}

#[test]
fn built_ins_can_be_turned_off_and_on() {
    let setup = Setup::new();
    let mut manager = setup.open();
    let png = manager.status("org.leafturn.png").unwrap();
    assert_eq!(
        (png.trust, &png.activation),
        (TrustLevel::Builtin, &Activation::Enabled)
    );
    assert_eq!(png.review(), None, "a built-in has nothing to review");
    assert!(manager.builtin_enabled("org.leafturn.png"));
    manager.disable("org.leafturn.png").unwrap();
    assert!(!manager.builtin_enabled("org.leafturn.png"));
    assert_eq!(
        setup.open().status("org.leafturn.png").unwrap().activation,
        Activation::Disabled
    );
    manager.set_builtin("org.leafturn.png", true).unwrap();
    manager.set_builtin("org.leafturn.png", true).unwrap();
    assert!(manager.builtin_enabled("org.leafturn.png"));
    assert_eq!(
        manager.set_builtin("org.example.a", false),
        Err(ManagerError::Unknown("org.example.a".into()))
    );
    assert_eq!(
        manager.load("org.leafturn.png", &Loader::new()).err(),
        Some(PluginError::Builtin("org.leafturn.png".into()))
    );
    assert_eq!(
        manager.load("org.example.none", &Loader::new()).err(),
        Some(PluginError::Unknown("org.example.none".into()))
    );
}

#[test]
fn problems_block_enabling_and_loading() {
    let mut setup = Setup::new();
    setup.runnable = vec![PluginKind::Wasm];
    setup.drop_wasm("png", "org.leafturn.png", b"impostor");
    setup.drop_wasm("reserved", "org.leafturn.extra", b"unsigned");
    let clock = wasm_manifest("org.example.clock", "plugin.wasm")
        + "\n[capabilities]\nrequest = [\"clock\"]\n";
    plugin(&setup.user().join("clock"), &clock, "plugin.wasm", b"clock");
    let native = wasm_manifest("org.example.native", "worker")
        .replace("kind = \"wasm\"", "kind = \"native\"")
        + "\n[capabilities]\nrequest = [\"fd\"]\n";
    plugin(
        &setup.user().join("native"),
        &native,
        "worker",
        b"#!/bin/sh\n",
    );
    let mut manager = setup.open();
    let problems = |id: &str| detail(&manager, id).problems.clone();
    // The built-in keeps its ID; the impostor is listed apart and never runs.
    assert_eq!(
        manager.status("org.leafturn.png").unwrap().trust,
        TrustLevel::Builtin
    );
    assert_eq!(problems("org.leafturn.extra"), [Problem::ReservedId]);
    assert_eq!(
        problems("org.example.clock"),
        [Problem::Unprovided(Capability::Clock)]
    );
    assert_eq!(
        problems("org.example.native"),
        [Problem::NoExecutor(PluginKind::Native)]
    );
    for id in [
        "org.leafturn.extra",
        "org.example.clock",
        "org.example.native",
    ] {
        let status = manager.status(id).unwrap();
        assert_eq!(status.activation, Activation::Blocked);
        assert_eq!(status.review(), None);
        assert_eq!(
            manager.load(id, &Loader::new()).err(),
            Some(PluginError::Blocked(id.into()))
        );
        let forced = Review {
            id: id.into(),
            hash: status.plugin.as_ref().unwrap().hash,
            grant: status.plugin.as_ref().unwrap().requested.clone(),
        };
        assert!(matches!(
            manager.enable(&forced),
            Err(ManagerError::Blocked { .. })
        ));
    }
    let message = manager
        .enable(&Review {
            id: "org.example.clock".into(),
            hash: PayloadHash::of(b"clock"),
            grant: Grant::new([MediaClass::Still], [Capability::Clock], 256),
        })
        .unwrap_err()
        .to_string();
    assert_eq!(
        message,
        "org.example.clock cannot be enabled: Asks for `clock`, which this version of Leafturn does not provide"
    );
    // Every problem describes itself.
    for problem in [
        Problem::ReservedId,
        Problem::BadSignature("x".into()),
        Problem::UnpinnedSignedPayload,
        Problem::Unprovided(Capability::Random),
        Problem::NoExecutor(PluginKind::Native),
    ] {
        assert!(!problem.describe().is_empty());
    }
    let collisions: Vec<_> = manager
        .builtin_collisions()
        .iter()
        .map(|found| found.dir.clone())
        .collect();
    assert_eq!(collisions, [setup.user().join("png")]);
    assert_eq!(
        manager
            .statuses()
            .iter()
            .filter(|status| status.id == "org.leafturn.png")
            .count(),
        1,
        "listed once, as the built-in"
    );
}

fn signed_manifest(id: &str, payload: &[u8]) -> String {
    wasm_manifest(id, "plugin.wasm").replace(
        "license = \"MIT\"",
        &format!(
            "license = \"MIT\"\nsha256 = \"{}\"",
            PayloadHash::of(payload)
        ),
    )
}

#[test]
fn signatures_from_trusted_keys_make_a_plugin_signed() {
    let setup = Setup::new();
    let publisher = TestKey::new(11);
    let manifest = signed_manifest("org.example.signed", b"signed");
    let dir = setup.user().join("signed");
    plugin(&dir, &manifest, "plugin.wasm", b"signed");
    fs::write(
        dir.join(SIGNATURE_FILE),
        publisher.sign(manifest.as_bytes()),
    )
    .unwrap();
    let mut manager = setup.open();
    let status = manager.status("org.example.signed").unwrap();
    assert_eq!(
        status.trust,
        TrustLevel::UserWasm,
        "the key is not trusted yet"
    );
    assert!(status.plugin.as_ref().unwrap().foreign_signature);

    manager.pin_key("Example", &publisher.public()).unwrap();
    let status = manager.status("org.example.signed").unwrap();
    assert_eq!(status.trust, TrustLevel::Signed);
    assert_eq!(
        status.plugin.as_ref().unwrap().signer.as_deref(),
        Some("Example")
    );
    manager
        .enable(&review(&manager, "org.example.signed"))
        .unwrap();
    assert!(manager.banner().is_empty(), "signed plugins need no banner");
    assert_eq!(
        manager.approval("org.example.signed").unwrap().trust,
        TrustLevel::Signed
    );
    assert_eq!(setup.open().trust().keys().len(), 1, "the pin is saved");

    assert!(matches!(
        manager.pin_key("Again", &publisher.public()),
        Err(ManagerError::Trust(TrustError::Duplicate(_)))
    ));
    // Unpinning the key leaves the approved payload running, now as
    // unsigned, so the banner names it.
    manager.unpin_key(&publisher.public()).unwrap();
    let banner: Vec<_> = manager
        .banner()
        .iter()
        .map(|(status, trust, _)| (status.id.as_str(), *trust))
        .collect();
    assert_eq!(banner, [("org.example.signed", TrustLevel::UserWasm)]);
    assert!(setup.open().trust().keys().is_empty());
    assert!(matches!(
        manager.unpin_key(&publisher.public()),
        Err(ManagerError::Trust(_))
    ));

    // An update whose files are unsigned keeps the approved copy running,
    // which can no longer show its signature and so counts as unsigned.
    manager.pin_key("Example", &publisher.public()).unwrap();
    fs::remove_file(dir.join(SIGNATURE_FILE)).unwrap();
    plugin(
        &dir,
        &wasm_manifest("org.example.signed", "plugin.wasm"),
        "plugin.wasm",
        b"unsigned",
    );
    manager.rescan();
    let status = manager.status("org.example.signed").unwrap();
    let Activation::Pending(pending) = &status.activation else {
        panic!("{:?}", status.activation);
    };
    assert_eq!(pending.approved_trust, TrustLevel::Signed);
    assert_eq!(
        manager.banner()[0].1,
        TrustLevel::UserWasm,
        "the banner names the approved copy"
    );
}

/// The bare `org.leafturn` is reserved like the IDs under it: unsigned, or
/// signed by a key a user pinned, it is blocked; a shipped key may use it.
#[test]
fn the_bare_namespace_id_is_as_reserved_as_the_ids_under_it() {
    let mut setup = Setup::new();
    let shipped = TestKey::new(28);
    setup
        .bundled
        .add("Leafturn", &shipped.public(), KeyOrigin::Bundled)
        .unwrap();
    let publisher = TestKey::new(29);
    setup.drop_wasm("bare", "org.leafturn", b"unsigned");
    let mut manager = setup.open();
    assert_eq!(
        detail(&manager, "org.leafturn").problems,
        [Problem::ReservedId]
    );
    assert_eq!(
        manager.status("org.leafturn").unwrap().activation,
        Activation::Blocked
    );

    manager.pin_key("Publisher", &publisher.public()).unwrap();
    let manifest = signed_manifest("org.leafturn", b"unsigned");
    let dir = setup.user().join("bare");
    plugin(&dir, &manifest, "plugin.wasm", b"unsigned");
    fs::write(
        dir.join(SIGNATURE_FILE),
        publisher.sign(manifest.as_bytes()),
    )
    .unwrap();
    manager.rescan();
    let status = manager.status("org.leafturn").unwrap();
    assert_eq!(status.trust, TrustLevel::Signed, "the signature verifies");
    assert_eq!(status.activation, Activation::Blocked);
    assert_eq!(
        detail(&manager, "org.leafturn").problems,
        [Problem::ReservedId]
    );

    fs::write(dir.join(SIGNATURE_FILE), shipped.sign(manifest.as_bytes())).unwrap();
    manager.rescan();
    assert_eq!(
        manager.status("org.leafturn").unwrap().activation,
        Activation::Disabled
    );
}

#[test]
fn only_keys_leafturn_ships_may_sign_reserved_ids() {
    let mut setup = Setup::new();
    let shipped = TestKey::new(18);
    setup
        .bundled
        .add("Leafturn", &shipped.public(), KeyOrigin::Bundled)
        .unwrap();
    let publisher = TestKey::new(19);
    for (folder, id, key) in [
        ("first", "org.leafturn.first", &shipped),
        ("claimed", "org.leafturn.claimed", &publisher),
    ] {
        let manifest = signed_manifest(id, folder.as_bytes());
        let dir = setup.user().join(folder);
        plugin(&dir, &manifest, "plugin.wasm", folder.as_bytes());
        fs::write(dir.join(SIGNATURE_FILE), key.sign(manifest.as_bytes())).unwrap();
    }
    let mut manager = setup.open();
    manager.pin_key("Publisher", &publisher.public()).unwrap();
    let claimed = manager.status("org.leafturn.claimed").unwrap();
    assert_eq!(claimed.trust, TrustLevel::Signed, "the signature verifies");
    assert_eq!(claimed.activation, Activation::Blocked);
    assert_eq!(
        detail(&manager, "org.leafturn.claimed").problems,
        [Problem::ReservedId]
    );
    let first = manager.status("org.leafturn.first").unwrap();
    assert_eq!(
        (first.trust, &first.activation),
        (TrustLevel::Signed, &Activation::Disabled)
    );
    manager
        .enable(&review(&manager, "org.leafturn.first"))
        .unwrap();

    // The approved files signed again by a key the user pinned, not one
    // Leafturn ships: blocked, not running.
    fs::write(
        setup.user().join("first").join(SIGNATURE_FILE),
        publisher.sign(signed_manifest("org.leafturn.first", b"first").as_bytes()),
    )
    .unwrap();
    manager.rescan();
    let first = manager.status("org.leafturn.first").unwrap();
    assert_eq!(first.activation, Activation::Blocked);
    assert!(!first.is_active());
    assert_eq!(
        manager.load("org.leafturn.first", &Loader::new()).err(),
        Some(PluginError::Blocked("org.leafturn.first".into()))
    );
}

#[test]
fn a_pinned_key_saved_as_a_whole_minisign_pub_unpins_for_good() {
    let setup = Setup::new();
    let key = TestKey::new(21);
    fs::create_dir_all(setup.state_path().parent().unwrap()).unwrap();
    fs::write(
        setup.state_path(),
        format!(
            "schema = 1\n\n[[trusted-key]]\nname = \"Publisher\"\nkey = \"untrusted comment: minisign public key\\n{}\\n\"\n",
            key.public()
        ),
    )
    .unwrap();
    let mut manager = setup.open();
    assert_eq!(manager.trust().keys().len(), 1);
    manager.unpin_key(&key.public()).unwrap();
    assert!(
        setup.open().trust().keys().is_empty(),
        "the saved entry went with the key"
    );
}

#[test]
fn a_pinned_key_a_release_ships_is_trusted_as_shipped() {
    let mut setup = Setup::new();
    let key = TestKey::new(20);
    setup.open().pin_key("Publisher", &key.public()).unwrap();
    setup
        .bundled
        .add("Leafturn", &key.public(), KeyOrigin::Bundled)
        .unwrap();
    let mut manager = setup.open();
    let keys = manager.trust().keys();
    assert_eq!(keys.len(), 1);
    assert_eq!(
        (keys[0].name.as_str(), keys[0].origin),
        ("Leafturn", KeyOrigin::Bundled)
    );
    assert!(
        matches!(
            manager.unpin_key(&key.public()),
            Err(ManagerError::Trust(_))
        ),
        "a shipped key cannot be unpinned"
    );
    // The next save drops the pin a release made redundant.
    manager
        .set_fetch_policy(FetchPolicy::interval(1).unwrap())
        .unwrap();
    setup.bundled = TrustStore::default();
    assert!(setup.open().trust().keys().is_empty());
}

#[test]
fn broken_or_unpinned_signatures_block_the_plugin() {
    let mut setup = Setup::new();
    let key = TestKey::new(12);
    setup
        .bundled
        .add("Leafturn", &key.public(), KeyOrigin::Bundled)
        .unwrap();
    let pinned = signed_manifest("org.example.pinned", b"one");
    let unpinned = wasm_manifest("org.example.unpinned", "plugin.wasm");
    for (folder, manifest, payload, signed) in [
        (
            "pinned",
            &pinned,
            b"one".as_slice(),
            pinned.replace("Test plugin", "Tampered"),
        ),
        ("unpinned", &unpinned, b"two", unpinned.clone()),
    ] {
        let dir = setup.user().join(folder);
        plugin(&dir, manifest, "plugin.wasm", payload);
        fs::write(dir.join(SIGNATURE_FILE), key.sign(signed.as_bytes())).unwrap();
    }
    let manager = setup.open();
    assert!(matches!(
        detail(&manager, "org.example.pinned").problems[..],
        [Problem::BadSignature(_)]
    ));
    assert_eq!(
        detail(&manager, "org.example.unpinned").problems,
        [Problem::UnpinnedSignedPayload]
    );
}

#[test]
fn settings_are_checked_stored_and_reset() {
    let setup = Setup::new();
    let manifest = wasm_manifest("org.example.a", "plugin.wasm")
        + "\n[[settings]]\nkey = \"gamma\"\nlabel = \"Gamma\"\ntype = \"float\"\ndefault = 1.0\nmin = 0.5\nmax = 2.0\n";
    plugin(
        &setup.user().join("a"),
        &manifest,
        "plugin.wasm",
        b"payload",
    );
    let mut manager = setup.open();
    let gamma = |manager: &PluginManager| {
        manager.settings("org.example.a").unwrap().values[0]
            .1
            .clone()
    };
    assert_eq!(gamma(&manager), SettingValue::Float(1.0));
    assert_eq!(
        manager.set_setting("org.example.a", "gamma", SettingValue::Int(2)),
        Ok(SettingValue::Float(2.0))
    );
    assert_eq!(gamma(&setup.open()), SettingValue::Float(2.0), "saved");
    assert!(matches!(
        manager.set_setting("org.example.a", "gamma", SettingValue::Float(9.0)),
        Err(ManagerError::Value(ValueError::OutOfRange { .. }))
    ));
    assert!(matches!(
        manager.set_setting("org.example.a", "nope", SettingValue::Bool(true)),
        Err(ManagerError::Value(ValueError::UnknownKey(_)))
    ));
    assert_eq!(
        manager.set_setting("org.leafturn.png", "x", SettingValue::Bool(true)),
        Err(ManagerError::Builtin("org.leafturn.png".into()))
    );
    manager.reset_setting("org.example.a", "gamma").unwrap();
    assert_eq!(gamma(&manager), SettingValue::Float(1.0));
    manager.reset_setting("org.example.a", "gamma").unwrap();
    assert_eq!(manager.settings("org.leafturn.png"), None);
}

#[test]
fn open_with_choices_route_through_the_registry() {
    let setup = Setup::new();
    setup.drop_wasm("a", "org.example.a", b"payload");
    let mut manager = setup.open();
    manager.enable(&review(&manager, "org.example.a")).unwrap();
    assert_eq!(
        manager.pin_extension("pn g", Some("org.example.a")),
        Err(ManagerError::Extension("pn g".into()))
    );
    assert_eq!(
        manager.pin_extension("png", Some("org.example.none")),
        Err(ManagerError::Unknown("org.example.none".into()))
    );
    manager
        .pin_extension(".PNG", Some("org.example.a"))
        .unwrap();
    assert_eq!(manager.extension_pin("png"), Some("org.example.a"));
    assert_eq!(
        setup.open().extension_pin(".Png"),
        Some("org.example.a"),
        "saved"
    );
    let choices = manager.open_with_choices("png");
    let listed: Vec<_> = choices
        .iter()
        .map(|choice| (choice.id.as_str(), choice.lists_extension, choice.pinned))
        .collect();
    assert_eq!(
        listed,
        [
            ("org.leafturn.png", true, false),
            ("org.example.a", false, true)
        ]
    );

    assert_eq!(manager.pin_book("", None), Err(ManagerError::BookKey));
    assert_eq!(manager.book_pin("/books/a.cbz"), None);

    let mut registry = Registry::default();
    // Unpinned, the built-in comes first.
    for (id, priority) in [("org.leafturn.png", 0), ("org.example.a", -1)] {
        registry
            .register(Registration {
                provider: Box::new(Claims(ProviderInfo {
                    id: id.into(),
                    version: "1".into(),
                    media: vec![MediaClass::Still],
                    extensions: Vec::new(),
                })),
                executor: Executor::Builtin,
                priority,
            })
            .unwrap();
    }
    let order = |registry: &mut Registry| -> Vec<String> {
        registry
            .candidates(b"x", Some("page.png"))
            .into_iter()
            .map(|candidate| candidate.id)
            .collect()
    };
    manager.apply_pins(&mut registry, None);
    assert_eq!(
        order(&mut registry),
        ["org.example.a", "org.leafturn.png"],
        "the extension pin"
    );
    manager
        .pin_book("/books/a.cbz", Some("org.leafturn.png"))
        .unwrap();
    manager.apply_pins(&mut registry, Some("/books/a.cbz"));
    assert_eq!(
        order(&mut registry),
        ["org.leafturn.png", "org.example.a"],
        "the book pin comes first"
    );
    manager.apply_pins(&mut registry, Some("/books/other.cbz"));
    assert_eq!(order(&mut registry)[0], "org.example.a");

    // Applying again replaces what the registry held.
    manager.pin_extension("png", None).unwrap();
    manager.pin_book("/books/a.cbz", None).unwrap();
    assert_eq!(manager.extension_pin("png"), None);
    assert_eq!(manager.book_pin("/books/a.cbz"), None);
    manager.apply_pins(&mut registry, Some("/books/a.cbz"));
    assert_eq!(order(&mut registry)[0], "org.leafturn.png");
}

/// A provider that claims every source.
struct Claims(ProviderInfo);

impl FormatProvider for Claims {
    fn info(&self) -> &ProviderInfo {
        &self.0
    }

    fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(ProbeResult {
            score: 50,
            media: MediaClass::Still,
            access: AccessClass::Random,
        })
    }

    fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        Err(ProviderError::Unsupported)
    }
}

#[test]
fn installing_copies_the_package_and_runs_nothing() {
    let setup = Setup::new();
    let staged = setup.dir.path().join("download/netpbm");
    let marker = setup.dir.path().join("ran");
    let script = format!("#!/bin/sh\nprintf ran > '{}'\n", marker.display());
    let native = wasm_manifest("org.example.native", "worker")
        .replace("kind = \"wasm\"", "kind = \"native\"")
        + "\n[capabilities]\nrequest = [\"fd\"]\n";
    plugin(&staged, &native, "worker", script.as_bytes());
    fs::write(staged.join("README.md"), "not copied").unwrap();
    set_executable(&staged.join("worker"));
    let mut manager = setup.open();
    if !Loader::supports_native_plugins() {
        assert_eq!(
            manager.install(&staged),
            Err(ManagerError::Install(
                Problem::NoExecutor(PluginKind::Native).describe(),
            ))
        );
        assert!(!setup.user().join("org.example.native").exists());
        return;
    }
    let target = manager.install(&staged).unwrap();
    assert_eq!(target, setup.user().join("org.example.native"));
    assert!(
        !target.join("README.md").exists(),
        "only the package files are copied"
    );
    let status = manager.status("org.example.native").unwrap();
    assert_eq!(status.activation, Activation::Disabled);
    assert_eq!(status.trust, TrustLevel::UserNative);
    manager
        .enable(&review(&manager, "org.example.native"))
        .unwrap();
    assert!(
        !marker.exists(),
        "discovery, install and enable executed nothing"
    );

    // Installing an update replaces the folder, and it waits for review.
    let updated = script.replace("ran", "ran2");
    fs::write(staged.join("worker"), &updated).unwrap();
    manager.install(&staged).unwrap();
    assert!(matches!(
        manager.status("org.example.native").unwrap().activation,
        Activation::Pending(_)
    ));
    assert_eq!(fs::read_to_string(target.join("worker")).unwrap(), updated);
    let leftovers: Vec<_> = fs::read_dir(setup.user())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(leftovers, ["org.example.native"]);
    assert!(!marker.exists());

    assert!(matches!(
        manager.install(&setup.dir.path().join("absent")),
        Err(ManagerError::Discovery(_))
    ));
    let mut no_root = ManagerConfig::new(Roots::new([], None, None, None), setup.store());
    no_root.runnable = vec![PluginKind::Wasm];
    let mut manager = PluginManager::open(no_root).unwrap();
    assert_eq!(manager.install(&staged), Err(ManagerError::NoInstallRoot));
}

#[test]
fn an_install_replaces_the_folder_its_id_has_and_nothing_else() {
    let setup = Setup::new();
    setup.drop_wasm("dropped", "org.example.a", b"v1");
    let staged = setup.dir.path().join("download");
    wasm_plugin(&staged.join("a"), "org.example.a", b"v2");
    // Left by an earlier process with this one's ID that stopped midway.
    let leftovers = ["installing", "replaced"].map(|end| {
        setup
            .user()
            .join(format!(".org.example.a.{}.{end}", std::process::id()))
    });
    for leftover in &leftovers {
        wasm_plugin(leftover, "org.example.a", b"v0");
    }
    let mut manager = setup.open();
    let target = manager.install(&staged.join("a")).unwrap();
    assert_eq!(target, setup.user().join("dropped"), "never a second copy");
    assert_eq!(
        detail(&manager, "org.example.a").hash,
        PayloadHash::of(b"v2")
    );
    let mut names: Vec<_> = fs::read_dir(setup.user())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["dropped"]);
    // One that holds anything else stays as it is, and the install stops.
    for leftover in &leftovers {
        wasm_plugin(leftover, "org.example.a", b"v0");
        fs::write(leftover.join("notes.txt"), "mine").unwrap();
        let error = manager.install(&staged.join("a")).unwrap_err();
        assert!(
            matches!(&error, ManagerError::Install(message) if message.ends_with("is in the way; move it first")),
            "{error}"
        );
        assert_eq!(fs::read(leftover.join("notes.txt")).unwrap(), b"mine");
        assert_eq!(fs::read(leftover.join("plugin.wasm")).unwrap(), b"v0");
        assert!(leftover.join(LICENSE_FILE).exists());
        fs::remove_dir_all(leftover).unwrap();
    }

    // A folder named after the ID that holds something else stays.
    setup.drop_wasm("org.example.b", "org.example.c", b"c");
    wasm_plugin(&staged.join("b"), "org.example.b", b"b");
    let error = manager.install(&staged.join("b")).unwrap_err();
    assert!(
        matches!(&error, ManagerError::Install(message) if message.ends_with("does not hold org.example.b; move it first")),
        "{error}"
    );
    assert_eq!(
        fs::read(setup.user().join("org.example.b/plugin.wasm")).unwrap(),
        b"c"
    );

    // A plugin built in place holds more than its package, and an install
    // never deletes the rest.
    let dev = setup.user().join("dev");
    wasm_plugin(&dev, "org.example.dev", b"dev");
    fs::create_dir_all(dev.join("src")).unwrap();
    fs::write(dev.join("src/lib.rs"), "// sources").unwrap();
    fs::write(dev.join("Cargo.toml"), "[package]").unwrap();
    wasm_plugin(&staged.join("dev"), "org.example.dev", b"release");
    let error = manager.install(&staged.join("dev")).unwrap_err();
    assert!(
        matches!(&error, ManagerError::Install(message) if message.ends_with("holds more than the plugin (Cargo.toml, src/); move that elsewhere first")),
        "{error}"
    );
    assert_eq!(fs::read(dev.join("src/lib.rs")).unwrap(), b"// sources");
    assert_eq!(fs::read(dev.join("plugin.wasm")).unwrap(), b"dev");
    // A folder is not a package file, even under a package file's name.
    let named = setup.user().join("org.example.named");
    wasm_plugin(&named, "org.example.named", b"old");
    fs::remove_file(named.join(LICENSE_FILE)).unwrap();
    fs::create_dir(named.join(LICENSE_FILE)).unwrap();
    fs::write(named.join(LICENSE_FILE).join("letter.txt"), "mine").unwrap();
    wasm_plugin(&staged.join("named"), "org.example.named", b"new");
    let error = manager.install(&staged.join("named")).unwrap_err();
    assert!(
        matches!(&error, ManagerError::Install(message) if message.ends_with("holds more than the plugin (LICENSE/); move that elsewhere first")),
        "{error}"
    );
    assert_eq!(
        fs::read(named.join(LICENSE_FILE).join("letter.txt")).unwrap(),
        b"mine"
    );

    // A copy discovery refuses is still the plugin's when its manifest
    // names the ID, so installing repairs it.
    let broken = setup.user().join("org.example.broken");
    wasm_plugin(&broken, "org.example.broken", b"old");
    fs::remove_file(broken.join(LICENSE_FILE)).unwrap();
    wasm_plugin(&staged.join("broken"), "org.example.broken", b"new");
    assert_eq!(manager.install(&staged.join("broken")).unwrap(), broken);
    assert_eq!(
        detail(&manager, "org.example.broken").hash,
        PayloadHash::of(b"new")
    );

    // An ID the root holds twice is not installed a third time.
    setup.drop_wasm("d1", "org.example.d", b"d1");
    setup.drop_wasm("d2", "org.example.d", b"d2");
    wasm_plugin(&staged.join("d"), "org.example.d", b"d3");
    let error = manager.install(&staged.join("d")).unwrap_err();
    assert!(
        matches!(&error, ManagerError::Install(message) if message.ends_with("holds org.example.d twice; remove one copy first")),
        "{error}"
    );
}

/// A leftover folder with a link where a package file belongs is not a
/// package: the install stops, and not one of its files is deleted.
#[cfg(unix)]
#[test]
fn a_leftover_holding_a_link_is_kept_whole() {
    let setup = Setup::new();
    let staged = setup.dir.path().join("download");
    wasm_plugin(&staged, "org.example.a", b"v1");
    let outside = setup.dir.path().join("mine.txt");
    fs::write(&outside, "mine").unwrap();
    let mut manager = setup.open();
    for end in ["installing", "replaced"] {
        let leftover = setup
            .user()
            .join(format!(".org.example.a.{}.{end}", std::process::id()));
        wasm_plugin(&leftover, "org.example.a", b"v0");
        fs::remove_file(leftover.join(LICENSE_FILE)).unwrap();
        std::os::unix::fs::symlink(&outside, leftover.join(LICENSE_FILE)).unwrap();
        let error = manager.install(&staged).unwrap_err();
        assert!(
            matches!(&error, ManagerError::Install(message) if message.ends_with("is in the way; move it first")),
            "{error}"
        );
        for kept in [MANIFEST_FILE, "plugin.wasm"] {
            assert!(leftover.join(kept).is_file(), "{kept} survives");
        }
        assert!(
            fs::symlink_metadata(leftover.join(LICENSE_FILE))
                .unwrap()
                .is_symlink()
        );
        assert_eq!(fs::read(&outside).unwrap(), b"mine");
        fs::remove_dir_all(&leftover).unwrap();
    }
    // Entries `extras` cannot read are an error, not an empty folder.
    let missing = setup.dir.path().join("missing");
    assert!(extras(&missing).is_err());
}

#[cfg(unix)]
fn set_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn set_executable(_: &Path) {}

#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn only_loading_an_enabled_native_plugin_starts_it() {
    let setup = Setup::new();
    // A program that exits at once, so the worker never says hello.
    let binary = fs::read("/bin/true").unwrap();
    let hash = PayloadHash::of(&binary);
    let native = wasm_manifest("org.example.native", "worker")
        .replace("kind = \"wasm\"", "kind = \"native\"")
        + "\n[capabilities]\nrequest = [\"fd\"]\n";
    plugin(&setup.user().join("native"), &native, "worker", &binary);
    let mut manager = setup.open();
    assert_eq!(
        manager.load("org.example.native", &Loader::new()).err(),
        Some(PluginError::NotEnabled("org.example.native".into()))
    );
    manager
        .enable(&review(&manager, "org.example.native"))
        .unwrap();
    // The store copy goes missing; the approved payload in the folder
    // re-stocks it, and the start fails at the handshake.
    fs::remove_file(setup.store().path(hash)).unwrap();
    let error = manager
        .load("org.example.native", &Loader::new())
        .err()
        .unwrap();
    assert!(matches!(error, PluginError::Worker(_)), "{error:?}");
    assert!(setup.store().contains(hash));
    let mut registry = Registry::default();
    let failures = manager.register_active(&mut registry, &Loader::new());
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].0, "org.example.native");
}

/// An application can start its active plugins kind by kind: the filter
/// sees each one's kind before anything starts.
#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    feature = "wasm"
))]
#[test]
fn the_application_chooses_which_kinds_start() {
    let setup = Setup::new();
    setup.drop_wasm("wasm", "org.example.wasm", b"w");
    let native = wasm_manifest("org.example.native", "worker")
        .replace("kind = \"wasm\"", "kind = \"native\"")
        + "\n[capabilities]\nrequest = [\"fd\"]\n";
    plugin(&setup.user().join("native"), &native, "worker", b"worker");
    let config = ManagerConfig {
        state_path: Some(setup.state_path()),
        ..ManagerConfig::new(
            Roots::new([], None, Some(setup.user()), None),
            setup.store(),
        )
    }
    .with_native();
    let mut manager = PluginManager::open(config).unwrap();
    for id in ["org.example.wasm", "org.example.native"] {
        manager.enable(&review(&manager, id)).unwrap();
    }
    // Neither can start with a bare loader, so the failures show which
    // were tried.
    let tried = |kind: PluginKind| {
        let (running, failures) =
            manager.start_active(&Loader::new(), |started, _| started == kind);
        assert!(running.is_empty());
        failures.into_iter().map(|(id, _)| id).collect::<Vec<_>>()
    };
    assert_eq!(tried(PluginKind::Wasm), ["org.example.wasm"]);
    assert_eq!(tried(PluginKind::Native), ["org.example.native"]);
}

/// A default configuration leaves native plugins off even with a saved approval.
#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    feature = "wasm"
))]
#[test]
fn native_workers_are_off_unless_the_application_opts_in() {
    let setup = Setup::new();
    let config = || ManagerConfig {
        state_path: Some(setup.state_path()),
        ..ManagerConfig::new(
            Roots::new([], None, Some(setup.user()), None),
            setup.store(),
        )
    };
    assert_eq!(config().runnable, [PluginKind::Wasm]);
    assert_eq!(config().with_native().runnable, Loader::runnable_kinds());

    setup.drop_wasm("wasm", "org.example.wasm", b"w");
    let native = wasm_manifest("org.example.native", "worker")
        .replace("kind = \"wasm\"", "kind = \"native\"")
        + "\n[capabilities]\nrequest = [\"fd\"]\n";
    plugin(&setup.user().join("native"), &native, "worker", b"worker");
    let ids = ["org.example.wasm", "org.example.native"];

    // Without the opt-in the native plugin cannot even be approved.
    let mut manager = PluginManager::open(config()).unwrap();
    assert_eq!(
        detail(&manager, ids[1]).problems,
        [Problem::NoExecutor(PluginKind::Native)]
    );
    assert_eq!(manager.status(ids[1]).unwrap().review(), None);
    let forced = Review {
        id: ids[1].into(),
        hash: PayloadHash::of(b"worker"),
        grant: detail(&manager, ids[1]).requested.clone(),
    };
    assert!(matches!(
        manager.enable(&forced),
        Err(ManagerError::Blocked { .. })
    ));
    drop(manager);

    // Approved by an application that opted in, both are enabled.
    let mut manager = PluginManager::open(config().with_native()).unwrap();
    for id in ids {
        manager.enable(&review(&manager, id)).unwrap();
        assert_eq!(manager.status(id).unwrap().activation, Activation::Enabled);
    }
    drop(manager);

    // The same approvals, under a default configuration: Wasm still runs,
    // and nothing native starts.
    let manager = PluginManager::open(config()).unwrap();
    assert_eq!(
        manager.status(ids[0]).unwrap().activation,
        Activation::Enabled
    );
    assert_eq!(
        manager.status(ids[1]).unwrap().activation,
        Activation::Blocked
    );
    assert_eq!(
        manager.load(ids[1], &Loader::new()).err(),
        Some(PluginError::Blocked(ids[1].into()))
    );
    let mut registry = Registry::default();
    let failures = manager.register_active(&mut registry, &Loader::new());
    assert!(
        failures.iter().all(|(id, _)| id != ids[1]),
        "nothing native was tried: {failures:?}"
    );
}

#[cfg(feature = "wasm")]
#[test]
fn an_enabled_payload_that_is_not_a_component_fails_to_load() {
    let setup = Setup::new();
    setup.drop_wasm("a", "org.example.a", b"not wasm");
    let mut manager = setup.open();
    manager.enable(&review(&manager, "org.example.a")).unwrap();
    let loader = Loader::new().with_wasm(crate::wasm::WasmRuntime::new(None).unwrap());
    let error = manager.load("org.example.a", &loader).err().unwrap();
    assert!(
        matches!(&error, PluginError::Wasm(message) if message.starts_with("compile failed")),
        "{error}"
    );
    fs::write(
        setup.store().path(PayloadHash::of(b"not wasm")),
        b"tampered",
    )
    .unwrap();
    assert!(matches!(
        manager.load("org.example.a", &loader),
        Err(PluginError::Store(StoreError::Changed { .. }))
    ));
}

#[test]
fn the_index_is_verified_with_bundled_keys_and_never_rolls_back() {
    let mut setup = Setup::new();
    let index_key = TestKey::new(13);
    setup
        .bundled
        .add_index_key("Leafturn index", &index_key.public(), 0)
        .unwrap();
    let staged = setup.dir.path().join("download/a");
    wasm_plugin(&staged, "org.example.a", b"payload");
    let write = |serial: u64, sha: PayloadHash, key: &TestKey| {
        let json = index_json(serial, &[entry_json("org.example.a", sha)]);
        let source = FileSource {
            index: setup.dir.path().join(format!("index-{serial}.json")),
            signature: setup
                .dir
                .path()
                .join(format!("index-{serial}.json.minisig")),
        };
        fs::write(&source.index, &json).unwrap();
        fs::write(&source.signature, key.sign(json.as_bytes())).unwrap();
        source
    };
    let mut manager = setup.open();
    assert_eq!(
        manager.install_from_index("org.example.a", &staged),
        Err(ManagerError::NoIndex)
    );
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let index = manager
        .refresh_index(&write(5, PayloadHash::of(b"payload"), &index_key), now)
        .unwrap();
    assert_eq!((index.serial, index.signer.as_str()), (5, "Leafturn index"));
    assert_eq!(manager.index().unwrap().entries.len(), 1);
    assert_eq!(
        manager.refresh_index(&write(4, PayloadHash::of(b"payload"), &index_key), now),
        Err(ManagerError::Index(IndexError::Rollback {
            serial: 4,
            last: 5
        }))
    );
    // A user-pinned key may sign plugins but not the index.
    let pinned = TestKey::new(14);
    manager.pin_key("Publisher", &pinned.public()).unwrap();
    assert_eq!(
        manager.refresh_index(&write(6, PayloadHash::of(b"payload"), &pinned), now),
        Err(ManagerError::Index(IndexError::Untrusted))
    );
    assert!(matches!(
        manager.refresh_index(
            &FileSource {
                index: setup.dir.path().join("absent.json"),
                signature: setup.dir.path().join("absent.json.minisig"),
            },
            now
        ),
        Err(ManagerError::Index(IndexError::Fetch(_)))
    ));

    let installed = manager
        .install_from_index("org.example.a", &staged)
        .unwrap();
    assert_eq!(installed, setup.user().join("org.example.a"));
    manager
        .refresh_index(&write(7, PayloadHash::of(b"other"), &index_key), now)
        .unwrap();
    assert_eq!(
        manager.install_from_index("org.example.a", &staged),
        Err(ManagerError::NotInIndex(
            "the download's payload SHA-256 differs from the index".into()
        ))
    );
    let other = setup.dir.path().join("download/b");
    wasm_plugin(&other, "org.example.b", b"payload");
    assert_eq!(
        manager.install_from_index("org.example.b", &other),
        Err(ManagerError::NotInIndex(
            "the index does not list org.example.b".into()
        ))
    );
    // A download is installed only as the plugin it was asked for.
    manager
        .refresh_index(&write(7, PayloadHash::of(b"payload"), &index_key), now)
        .unwrap();
    assert_eq!(
        manager.install_from_index("org.example.a", &other),
        Err(ManagerError::NotInIndex(
            "the download's provider ID differs from the index".into()
        ))
    );
    let later_api = index_json(
        8,
        &[entry_json("org.example.a", PayloadHash::of(b"payload"))
            .replace("\"api\": \"1.0\"", "\"api\": \"2.0\"")],
    );
    let source = FileSource {
        index: setup.dir.path().join("index-8.json"),
        signature: setup.dir.path().join("index-8.json.minisig"),
    };
    fs::write(&source.index, &later_api).unwrap();
    fs::write(&source.signature, index_key.sign(later_api.as_bytes())).unwrap();
    manager.refresh_index(&source, now).unwrap();
    assert_eq!(
        manager.install_from_index("org.example.a", &staged),
        Err(ManagerError::NotInIndex(
            "the index lists org.example.a for another Leafturn API".into()
        ))
    );
    assert_eq!(
        detail(&manager, "org.example.a").hash,
        PayloadHash::of(b"payload"),
        "the installed copy stays"
    );
    let reopened = setup.open();
    assert_eq!(reopened.index(), None, "the index lives for the session");
    assert_eq!(
        reopened.state.last_serial,
        Some(8),
        "but its serial is remembered"
    );
}

#[test]
fn a_profile_never_accepts_an_index_older_than_its_release_shipped_with() {
    let mut setup = Setup::new();
    let index_key = TestKey::new(13);
    let source = |serial: u64| {
        let json = index_json(serial, &[]);
        let source = FileSource {
            index: setup.dir.path().join(format!("index-{serial}.json")),
            signature: setup.dir.path().join(format!("index-{serial}.minisig")),
        };
        fs::write(&source.index, &json).unwrap();
        fs::write(&source.signature, index_key.sign(json.as_bytes())).unwrap();
        source
    };
    let (three, four, five) = (source(3), source(4), source(5));
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let release = |floor| {
        let mut keys = TrustStore::default();
        keys.add_index_key("Leafturn index", &index_key.public(), floor)
            .unwrap();
        keys
    };
    setup.bundled = release(5);
    let mut fresh = setup.open();
    assert_eq!(
        fresh.refresh_index(&four, now),
        Err(ManagerError::Index(IndexError::Stale {
            serial: 4,
            minimum: 5
        })),
        "a first fetch"
    );
    assert_eq!((fresh.index(), fresh.state.last_serial), (None, None));
    assert!(!setup.state_path().exists(), "nothing is saved");

    // A profile an older release fetched with keeps its lower serial on
    // disk until the next index the floor allows.
    setup.bundled = release(0);
    setup.open().refresh_index(&three, now).unwrap();
    setup.bundled = release(5);
    let mut upgraded = setup.open();
    assert_eq!(upgraded.state.last_serial, Some(3));
    assert_eq!(
        upgraded.refresh_index(&four, now),
        Err(ManagerError::Index(IndexError::Stale {
            serial: 4,
            minimum: 5
        }))
    );
    assert_eq!(upgraded.state.last_serial, Some(3));
    assert_eq!(upgraded.refresh_index(&five, now).unwrap().serial, 5);
    assert_eq!(setup.open().state.last_serial, Some(5));
}

#[test]
fn fetches_follow_the_saved_policy() {
    let setup = Setup::new();
    let mut manager = setup.open();
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(30 * 86_400);
    assert_eq!(manager.fetch_policy(), FetchPolicy::Manual);
    assert!(!manager.index_due(now), "manual never fetches by itself");
    manager
        .set_fetch_policy(FetchPolicy::interval(7).unwrap())
        .unwrap();
    assert!(manager.index_due(now));
    let manager = setup.open();
    assert_eq!(manager.fetch_policy(), FetchPolicy::Interval { days: 7 });
}

#[test]
fn a_state_file_that_does_not_read_stops_the_manager_and_failed_saves_change_nothing() {
    let setup = Setup::new();
    fs::create_dir_all(setup.state_path().parent().unwrap()).unwrap();
    fs::write(setup.state_path(), "schema = 9\n").unwrap();
    assert!(matches!(
        PluginManager::open(setup.config()),
        Err(ManagerError::State(StateError::Invalid { .. }))
    ));
    fs::write(
        setup.state_path(),
        "schema = 1\n[[trusted-key]]\nname = \"x\"\nkey = \"bad\"\n",
    )
    .unwrap();
    assert!(matches!(
        PluginManager::open(setup.config()),
        Err(ManagerError::Trust(_))
    ));

    // A state file that cannot be replaced: a directory is in its way.
    fs::remove_file(setup.state_path()).unwrap();
    setup.drop_wasm("a", "org.example.a", b"payload");
    let mut manager = setup.open();
    fs::create_dir(setup.state_path()).unwrap();
    fs::write(setup.state_path().join("x"), "").unwrap();
    let shown = review(&manager, "org.example.a");
    assert!(matches!(
        manager.enable(&shown),
        Err(ManagerError::State(StateError::Write { .. }))
    ));
    assert!(manager.approval("org.example.a").is_none());
    assert!(manager.set_builtin("org.leafturn.png", false).is_err());
    assert!(manager.builtin_enabled("org.leafturn.png"));
    assert!(
        manager
            .set_setting("org.example.a", "x", SettingValue::Bool(true))
            .is_err()
    );
    assert!(manager.pin_extension("png", Some("org.example.a")).is_err());
    assert_eq!(manager.extension_pin("png"), None);
    assert!(manager.pin_book("b", Some("org.example.a")).is_err());
    assert_eq!(manager.book_pin("b"), None);
    assert!(
        manager
            .set_fetch_policy(FetchPolicy::interval(1).unwrap())
            .is_err()
    );
    assert_eq!(manager.fetch_policy(), FetchPolicy::Manual);
    let key = TestKey::new(15);
    assert!(manager.pin_key("k", &key.public()).is_err());
    assert!(manager.trust().keys().is_empty());
}

#[test]
fn failed_saves_roll_back_approvals_pins_and_settings() {
    let setup = Setup::new();
    let manifest = wasm_manifest("org.example.a", "plugin.wasm")
        + "\n[[settings]]\nkey = \"on\"\nlabel = \"On\"\ntype = \"bool\"\ndefault = false\n";
    plugin(
        &setup.user().join("a"),
        &manifest,
        "plugin.wasm",
        b"payload",
    );
    setup.drop_wasm("b", "org.example.b", b"other");
    let key = TestKey::new(16);
    let mut manager = setup.open();
    manager.enable(&review(&manager, "org.example.a")).unwrap();
    manager.enable(&review(&manager, "org.example.b")).unwrap();
    manager.disable("org.example.b").unwrap();
    manager
        .set_setting("org.example.a", "on", SettingValue::Bool(true))
        .unwrap();
    manager.pin_extension("tst", Some("org.example.a")).unwrap();
    manager.pin_book("b", Some("org.example.a")).unwrap();
    manager.pin_key("k", &key.public()).unwrap();
    // Make the state file unwritable by putting a directory in the way of
    // the rename.
    fs::remove_file(setup.state_path()).unwrap();
    fs::create_dir(setup.state_path()).unwrap();
    fs::write(setup.state_path().join("x"), "").unwrap();
    assert!(manager.disable("org.example.a").is_err());
    assert!(manager.approval("org.example.a").unwrap().enabled);
    assert!(manager.disable("org.example.b").is_err());
    assert!(
        !manager.approval("org.example.b").unwrap().enabled,
        "a failed save turns nothing on"
    );
    assert!(manager.forget("org.example.a").is_err());
    assert!(manager.approval("org.example.a").is_some());
    assert!(manager.reset_setting("org.example.a", "on").is_err());
    assert_eq!(
        manager.settings("org.example.a").unwrap().get("on"),
        Some(&SettingValue::Bool(true))
    );
    assert!(manager.pin_extension("tst", None).is_err());
    assert_eq!(manager.extension_pin("tst"), Some("org.example.a"));
    assert!(manager.pin_book("b", None).is_err());
    assert_eq!(manager.book_pin("b"), Some("org.example.a"));
    assert!(manager.unpin_key(&key.public()).is_err());
    assert_eq!(manager.trust().keys().len(), 1);
    assert!(manager.set_builtin("org.leafturn.png", false).is_err());
    let now = SystemTime::UNIX_EPOCH;
    let index_key = TestKey::new(17);
    let mut setup2 = Setup::new();
    setup2
        .bundled
        .add_index_key("Index", &index_key.public(), 0)
        .unwrap();
    let json = index_json(1, &[]);
    let source = FileSource {
        index: setup2.dir.path().join("index.json"),
        signature: setup2.dir.path().join("index.json.minisig"),
    };
    fs::write(&source.index, &json).unwrap();
    fs::write(&source.signature, index_key.sign(json.as_bytes())).unwrap();
    let mut indexed = setup2.open();
    fs::create_dir_all(setup2.state_path()).unwrap();
    fs::write(setup2.state_path().join("x"), "").unwrap();
    assert!(indexed.refresh_index(&source, now).is_err());
    assert_eq!(indexed.state.last_serial, None);
    assert_eq!(indexed.index(), None);
}

/// A save that fails leaves the disk as it was, not only the memory: a
/// failed enable must not take effect at the next start.
#[cfg(unix)]
#[test]
fn a_failed_save_changes_nothing_on_disk_either() {
    use std::os::unix::fs::PermissionsExt as _;

    let setup = Setup::new();
    setup.drop_wasm("a", "org.example.a", b"payload");
    let mut manager = setup.open();
    manager.set_builtin("org.leafturn.png", false).unwrap();
    // Writable but not readable: the file could be replaced, but the
    // directory cannot be opened to make the replacement durable.
    let config = setup.state_path().parent().unwrap().to_owned();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o300)).unwrap();
    let enforced = fs::read_dir(&config).is_err();
    let result = manager.enable(&review(&manager, "org.example.a"));
    fs::set_permissions(&config, fs::Permissions::from_mode(0o755)).unwrap();
    if !enforced {
        // Permissions do not bind this user, as for root.
        return;
    }
    assert!(
        matches!(result, Err(ManagerError::State(StateError::Write { .. }))),
        "{result:?}"
    );
    assert!(manager.approval("org.example.a").is_none());
    let reopened = setup.open();
    assert_eq!(
        reopened.status("org.example.a").unwrap().activation,
        Activation::Disabled
    );
    assert!(
        !reopened.builtin_enabled("org.leafturn.png"),
        "the last good save stays"
    );
}

#[test]
fn shadowed_and_conflicting_directories_stay_visible() {
    let setup = Setup::new();
    setup.drop_wasm("a1", "org.example.a", b"one");
    setup.drop_wasm("a2", "org.example.a", b"two");
    let manager = setup.open();
    assert!(
        manager.status("org.example.a").is_none(),
        "neither is chosen"
    );
    assert_eq!(manager.scan().conflicts.len(), 1);
}

#[test]
fn a_review_code_names_exactly_one_hash_and_grant() {
    let review = Review {
        id: "org.example.a".into(),
        hash: PayloadHash::of(b"a"),
        grant: Grant::new([MediaClass::Still], [Capability::Clock], 256),
    };
    let code = review.code();
    assert_eq!(code.len(), 32);
    assert!(code.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(review.clone().code(), code, "stable");
    for other in [
        Review {
            id: "org.example.b".into(),
            ..review.clone()
        },
        Review {
            hash: PayloadHash::of(b"b"),
            ..review.clone()
        },
        Review {
            grant: Grant::new([MediaClass::Still], [], 256),
            ..review.clone()
        },
        Review {
            grant: Grant::new(
                [MediaClass::Still, MediaClass::Archive],
                [Capability::Clock],
                256,
            ),
            ..review.clone()
        },
        Review {
            grant: Grant::new([MediaClass::Still], [Capability::Clock], 512),
            ..review.clone()
        },
    ] {
        assert_ne!(other.code(), code, "{other:?}");
    }
}

/// A package source that serves fixed bytes and records what it was asked
/// for.
struct Served {
    bytes: Result<Vec<u8>, String>,
    asked: std::cell::RefCell<Vec<String>>,
}

impl Served {
    fn zip(dir: &Path, members: &[(String, Vec<u8>)]) -> Self {
        let path = dir.join("served.zip");
        let members: Vec<_> = members
            .iter()
            .map(|(name, bytes)| {
                (
                    name.as_str(),
                    bytes.as_slice(),
                    lt_provider_zip::builder::Storage::Deflated,
                )
            })
            .collect();
        zip(&path, &members);
        Self::bytes(fs::read(&path).unwrap())
    }

    fn bytes(bytes: Vec<u8>) -> Self {
        Self {
            bytes: Ok(bytes),
            asked: std::cell::RefCell::default(),
        }
    }
}

impl PackageSource for Served {
    fn download(&self, entry: &IndexEntry, out: &mut dyn std::io::Write) -> Result<(), String> {
        self.asked.borrow_mut().push(entry.url.clone());
        let bytes = self.bytes.clone()?;
        // A careless source: it ignores the limit and any write error.
        for chunk in bytes.chunks(4096) {
            if out.write_all(chunk).is_err() {
                break;
            }
        }
        Ok(())
    }
}

/// A manager whose session index lists `entries`, signed by a bundled key.
fn indexed(setup: &mut Setup, entries: &[String]) -> PluginManager {
    let key = TestKey::new(13);
    if setup.bundled.keys().is_empty() {
        setup
            .bundled
            .add_index_key("Leafturn index", &key.public(), 0)
            .unwrap();
    }
    let json = index_json(1, entries);
    let source = FileSource {
        index: setup.dir.path().join("index.json"),
        signature: setup.dir.path().join("index.json.minisig"),
    };
    fs::write(&source.index, &json).unwrap();
    fs::write(&source.signature, key.sign(json.as_bytes())).unwrap();
    let mut manager = setup.open();
    manager.refresh_index(&source, SystemTime::now()).unwrap();
    manager
}

/// What the user directory holds, hidden folders and files included.
fn user_dir(setup: &Setup) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(setup.user())
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn a_listed_download_installs_disabled_and_leaves_nothing_behind() {
    let mut setup = Setup::new();
    let mut manager = indexed(
        &mut setup,
        &[entry_json("org.example.a", PayloadHash::of(b"payload"))],
    );
    let source = Served::zip(setup.dir.path(), &package("org.example.a", b"payload"));
    let installed = manager.install_indexed("org.example.a", &source).unwrap();
    assert_eq!(installed, setup.user().join("org.example.a"));
    assert_eq!(
        *source.asked.borrow(),
        ["https://plugins.example.org/org.example.a.zip"]
    );
    let status = manager.status("org.example.a").unwrap();
    assert_eq!(status.activation, Activation::Disabled, "nothing runs");
    assert!(!status.is_active());
    assert_eq!(manager.approval("org.example.a"), None);
    assert_eq!(
        detail(&manager, "org.example.a").hash,
        PayloadHash::of(b"payload")
    );
    assert_eq!(user_dir(&setup), ["org.example.a"]);
}

#[test]
fn a_download_that_differs_from_its_entry_is_never_installed() {
    let mut setup = Setup::new();
    let mut manager = indexed(
        &mut setup,
        &[
            entry_json("org.example.a", PayloadHash::of(b"payload")),
            entry_json("org.example.b", PayloadHash::of(b"payload")),
        ],
    );
    let dir = setup.dir.path();
    let wider = {
        let mut members = package("org.example.a", b"payload");
        members[0].1 = (wasm_manifest("org.example.a", "plugin.wasm")
            + "\n[capabilities]\nmemory-mib = 512\n")
            .into_bytes();
        members
    };
    let later = {
        let mut members = package("org.example.a", b"payload");
        members[0].1 = wasm_manifest("org.example.a", "plugin.wasm")
            .replace("1.2.0", "1.3.0")
            .into_bytes();
        members
    };
    let limit = manager.index().unwrap().entries[0].package_limit();
    let cases = [
        (
            Served::zip(dir, &package("org.example.a", b"PAYLOAD")),
            ManagerError::NotInIndex(
                "the download's payload SHA-256 differs from the index".into(),
            ),
        ),
        (
            Served::zip(dir, &package("org.example.a", b"payload!")),
            ManagerError::Download(
                "the package's payload is 8 bytes, and the index lists 7".into(),
            ),
        ),
        (
            Served::zip(dir, &wider),
            ManagerError::NotInIndex(
                "the download's requested grant differs from the index".into(),
            ),
        ),
        (
            Served::zip(dir, &later),
            ManagerError::NotInIndex("the download's version differs from the index".into()),
        ),
        (
            Served::zip(dir, &package("org.example.b", b"payload")),
            ManagerError::NotInIndex("the download's provider ID differs from the index".into()),
        ),
        (
            Served::bytes(vec![0; usize::try_from(limit).unwrap() + 1]),
            ManagerError::Download(format!("the package is larger than {limit} bytes")),
        ),
        (
            Served {
                bytes: Err("connection reset".into()),
                asked: std::cell::RefCell::default(),
            },
            ManagerError::Download("connection reset".into()),
        ),
    ];
    for (source, error) in cases {
        assert_eq!(
            manager.install_indexed("org.example.a", &source),
            Err(error)
        );
        assert_eq!(user_dir(&setup), Vec::<String>::new(), "nothing is left");
        assert!(manager.status("org.example.a").is_none());
    }
}

#[test]
fn an_indexed_update_waits_for_review_while_the_approved_copy_serves() {
    let mut setup = Setup::new();
    let mut manager = indexed(
        &mut setup,
        &[entry_json("org.example.a", PayloadHash::of(b"payload"))],
    );
    let first = Served::zip(setup.dir.path(), &package("org.example.a", b"payload"));
    manager.install_indexed("org.example.a", &first).unwrap();
    manager.enable(&review(&manager, "org.example.a")).unwrap();
    let mut manager = indexed(
        &mut setup,
        &[entry_json("org.example.a", PayloadHash::of(b"payloaD"))],
    );
    let update = Served::zip(setup.dir.path(), &package("org.example.a", b"payloaD"));
    manager.install_indexed("org.example.a", &update).unwrap();
    let status = manager.status("org.example.a").unwrap();
    let Activation::Pending(pending) = &status.activation else {
        panic!("{:?}", status.activation);
    };
    assert!(pending.payload_changed && pending.keeps_running);
    assert_eq!(
        manager.active(status).unwrap().hash,
        PayloadHash::of(b"payload"),
        "the approved copy serves until the update is reviewed"
    );
    assert_eq!(user_dir(&setup), ["org.example.a"]);
}

#[test]
fn an_indexed_install_needs_a_listed_loadable_entry_and_a_clear_root() {
    let mut setup = Setup::new();
    let source = Served::zip(setup.dir.path(), &package("org.example.a", b"payload"));
    assert_eq!(
        setup.open().install_indexed("org.example.a", &source),
        Err(ManagerError::NoIndex)
    );
    let later_api = entry_json("org.example.c", PayloadHash::of(b"payload"))
        .replace("\"api\": \"1.0\"", "\"api\": \"2.0\"");
    let mut manager = indexed(
        &mut setup,
        &[
            entry_json("org.example.a", PayloadHash::of(b"payload")),
            later_api,
        ],
    );
    assert_eq!(
        manager.install_indexed("org.example.b", &source),
        Err(ManagerError::NotInIndex(
            "the index does not list org.example.b".into()
        ))
    );
    assert_eq!(
        manager.install_indexed("org.example.c", &source),
        Err(ManagerError::NotInIndex(
            "the index lists org.example.c for another Leafturn API".into()
        ))
    );
    assert!(source.asked.borrow().is_empty(), "nothing was requested");

    // What an earlier process with this ID left is cleared; a folder in the
    // download's place is not, and stops the install.
    let pid = std::process::id();
    let download = setup.user().join(format!(".org.example.a.{pid}.download"));
    let staged = setup.user().join(format!(".org.example.a.{pid}.staged"));
    fs::create_dir_all(&staged).unwrap();
    fs::write(staged.join(MANIFEST_FILE), "old").unwrap();
    fs::write(&download, "old").unwrap();
    manager.install_indexed("org.example.a", &source).unwrap();
    assert_eq!(user_dir(&setup), ["org.example.a"]);
    fs::create_dir(&download).unwrap();
    assert!(matches!(
        manager.install_indexed("org.example.a", &source),
        Err(ManagerError::Install(error)) if error.ends_with("is in the way; move it first")
    ));
    fs::remove_dir(&download).unwrap();
    fs::create_dir(&staged).unwrap();
    fs::write(staged.join("notes.txt"), "mine").unwrap();
    assert!(matches!(
        manager.install_indexed("org.example.a", &source),
        Err(ManagerError::Install(error)) if error.ends_with("is in the way; move it first")
    ));
    assert_eq!(fs::read(staged.join("notes.txt")).unwrap(), b"mine");

    let mut no_root = setup.config();
    no_root.roots = Roots::new([], None, None, None);
    let mut manager = PluginManager::open(no_root).unwrap();
    manager
        .refresh_index(
            &FileSource {
                index: setup.dir.path().join("index.json"),
                signature: setup.dir.path().join("index.json.minisig"),
            },
            SystemTime::now(),
        )
        .unwrap();
    assert_eq!(
        manager.install_indexed("org.example.a", &source),
        Err(ManagerError::NoInstallRoot)
    );
}

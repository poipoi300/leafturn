//! A profile directory for tests: a scripts folder, a review file, and a
//! registry installed over them that runs scripts in this process.

use std::fs;
use std::path::PathBuf;

use gpui_kit::{App, Entity, TestApp};
use lt_script::Script;
use lt_script::registry::{Review, Store};

use super::{Executor, ScriptsModel};

pub(crate) struct Profile {
    dir: tempfile::TempDir,
}

impl Profile {
    pub(crate) fn new() -> Self {
        let profile = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(profile.folder()).unwrap();
        profile
    }

    pub(crate) fn folder(&self) -> PathBuf {
        self.dir.path().join("scripts")
    }

    pub(crate) fn reviews(&self) -> PathBuf {
        self.dir.path().join("script-reviews.json")
    }

    pub(crate) fn write(&self, stem: &str, text: &str) {
        fs::write(self.folder().join(format!("{stem}.luau")), text).unwrap();
    }

    /// Saves a review of `text` as an earlier session would have.
    pub(crate) fn approve(&self, stem: &str, text: &str) {
        let script = Script::new(stem, text).unwrap();
        Store::new(self.reviews())
            .update(|reviews| {
                reviews.insert(
                    stem.to_owned(),
                    Review {
                        digest: script.digest(),
                        grants: script.header().grants.clone(),
                    },
                );
            })
            .unwrap();
    }

    /// The stems with a saved review.
    pub(crate) fn saved(&self) -> Vec<String> {
        Store::new(self.reviews())
            .load()
            .unwrap()
            .stems()
            .map(str::to_owned)
            .collect()
    }

    /// Installs this profile's registry; its first scan starts.
    pub(crate) fn install(&self, cx: &mut App) -> Entity<ScriptsModel> {
        ScriptsModel::install_with(Executor::InProcess(None), self.folder(), self.reviews(), cx)
    }

    /// Starts Leafturn on this profile: installs its registry and waits for
    /// the first scan.
    pub(crate) fn start(&self, app: &mut TestApp) -> Entity<ScriptsModel> {
        let model = app.update(|cx| self.install(cx));
        app.run_until_parked();
        model
    }
}

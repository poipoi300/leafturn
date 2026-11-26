//! Detached OpenPGP signatures through the `gpg` program.
//!
//! Signing and checking go through GnuPG itself rather than a Rust OpenPGP
//! implementation, so the release is signed and verified exactly as a user's
//! `gpg --verify` will.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A `gpg` invocation: which program, which keyring and which key.
#[derive(Clone, Debug, Default)]
pub struct Gpg {
    /// The `gpg` program; `gpg` on `PATH` when unset.
    pub program: Option<PathBuf>,
    /// The keyring directory (`--homedir`); GnuPG's default when unset.
    pub home: Option<PathBuf>,
    /// The signing key (`--local-user`); GnuPG's default key when unset.
    pub key: Option<String>,
}

/// Why `gpg` failed.
#[derive(Debug, thiserror::Error)]
pub enum GpgError {
    /// `gpg` could not be started.
    #[error("cannot run {program}: {source}")]
    Spawn {
        /// The program.
        program: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// `gpg` ran and refused.
    #[error("gpg {action} {path} failed: {message}")]
    Failed {
        /// What was asked.
        action: &'static str,
        /// The file.
        path: String,
        /// What gpg reported.
        message: String,
    },
}

/// Who made a good signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signer {
    /// The fingerprint of the key that signed, which may be a subkey.
    pub fingerprint: String,
    /// The fingerprint of its primary key.
    pub primary: String,
}

impl Signer {
    /// Whether `fingerprint` names the signing key or its primary key.
    pub fn is(&self, fingerprint: &str) -> bool {
        let wanted: String = fingerprint
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_uppercase();
        wanted == self.fingerprint || wanted == self.primary
    }
}

impl Gpg {
    fn command(&self) -> Command {
        let mut command = Command::new(self.program.as_deref().unwrap_or(Path::new("gpg")));
        if let Some(home) = &self.home {
            command.arg("--homedir").arg(home);
        }
        command.args(["--batch", "--no-tty", "--status-fd", "1"]);
        command
    }

    fn run(
        &self,
        mut command: Command,
        action: &'static str,
        path: &Path,
    ) -> Result<String, GpgError> {
        let output = command.output().map_err(|source| GpgError::Spawn {
            program: format!("{:?}", command.get_program()),
            source,
        })?;
        let status = String::from_utf8_lossy(&output.stdout).into_owned();
        if output.status.success() {
            return Ok(status);
        }
        Err(GpgError::Failed {
            action,
            path: path.display().to_string(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }

    /// Writes the ASCII-armoured detached signature of `file` to `signature`.
    pub fn sign(&self, file: &Path, signature: &Path) -> Result<(), GpgError> {
        let mut command = self.command();
        command.args([
            "--yes",
            "--armor",
            "--detach-sign",
            "--digest-algo",
            "SHA512",
        ]);
        if let Some(key) = &self.key {
            command.arg("--local-user").arg(key);
        }
        command.arg("--output").arg(signature).arg(file);
        self.run(command, "sign", file).map(drop)
    }

    /// Checks the detached `signature` of `file` and names who made it.
    pub fn verify(&self, signature: &Path, file: &Path) -> Result<Signer, GpgError> {
        let mut command = self.command();
        command
            .arg("--verify")
            .args([OsString::from(signature), OsString::from(file)]);
        let status = self.run(command, "verify", file)?;
        valid_signature(&status).ok_or_else(|| GpgError::Failed {
            action: "verify",
            path: file.display().to_string(),
            message: "no VALIDSIG status line".to_owned(),
        })
    }
}

/// Reads the signer from GnuPG's machine-readable status lines.
fn valid_signature(status: &str) -> Option<Signer> {
    status.lines().find_map(|line| {
        let fields: Vec<&str> = line
            .strip_prefix("[GNUPG:] VALIDSIG ")?
            .split(' ')
            .collect();
        let fingerprint = (*fields.first()?).to_owned();
        let primary = fields
            .get(9)
            .map_or_else(|| fingerprint.clone(), |&p| p.to_owned());
        Some(Signer {
            fingerprint,
            primary,
        })
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A throwaway keyring holding one signing key with no passphrase. Its
    /// agent is stopped when it is dropped.
    pub(crate) struct Keyring {
        pub dir: tempfile::TempDir,
        pub fingerprint: String,
    }

    impl Keyring {
        pub(crate) fn new() -> Self {
            let dir = tempfile::Builder::new().prefix("lt-gpg").tempdir().unwrap();
            let gpg = Gpg {
                home: Some(dir.path().to_owned()),
                ..Gpg::default()
            };
            let mut command = gpg.command();
            command.args([
                "--passphrase",
                "",
                "--quick-gen-key",
                "Leafturn release test <release-test@invalid>",
                "ed25519",
                "sign",
                "never",
            ]);
            let status = gpg.run(command, "generate a key in", dir.path()).unwrap();
            let fingerprint = status
                .lines()
                .find_map(|line| line.strip_prefix("[GNUPG:] KEY_CREATED P "))
                .expect("gpg reports the new key")
                .to_owned();
            Self { dir, fingerprint }
        }

        pub(crate) fn gpg(&self) -> Gpg {
            Gpg {
                home: Some(self.dir.path().to_owned()),
                ..Gpg::default()
            }
        }
    }

    impl Drop for Keyring {
        fn drop(&mut self) {
            let _ = Command::new("gpgconf")
                .arg("--homedir")
                .arg(self.dir.path())
                .args(["--kill", "all"])
                .output();
        }
    }

    #[test]
    fn signatures_name_their_key_and_tampering_is_refused() {
        let keyring = Keyring::new();
        let gpg = keyring.gpg();
        let file = keyring.dir.path().join("artifact");
        std::fs::write(&file, b"payload").unwrap();
        let signature = keyring.dir.path().join("artifact.asc");
        gpg.sign(&file, &signature).unwrap();
        let signer = gpg.verify(&signature, &file).unwrap();
        assert!(signer.is(&keyring.fingerprint));
        assert!(signer.is(&keyring.fingerprint.to_ascii_lowercase()));
        assert!(!signer.is("0000"));

        let named = Gpg {
            key: Some(keyring.fingerprint.clone()),
            ..keyring.gpg()
        };
        named.sign(&file, &signature).unwrap();
        std::fs::write(&file, b"payloaD").unwrap();
        let refused = gpg.verify(&signature, &file).unwrap_err().to_string();
        assert!(refused.starts_with("gpg verify "), "{refused}");

        let missing = Gpg {
            program: Some(PathBuf::from("/nonexistent/gpg")),
            ..Gpg::default()
        };
        assert!(
            missing
                .sign(&file, &signature)
                .unwrap_err()
                .to_string()
                .starts_with("cannot run ")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_verifier_that_succeeds_without_a_valid_signature_is_refused() {
        let silent = Gpg {
            program: Some(PathBuf::from("true")),
            ..Gpg::default()
        };
        let refused = silent
            .verify(Path::new("a.asc"), Path::new("a"))
            .unwrap_err();
        assert_eq!(
            refused.to_string(),
            "gpg verify a failed: no VALIDSIG status line"
        );
    }

    #[test]
    fn status_lines_without_a_valid_signature_name_no_signer() {
        assert_eq!(valid_signature("[GNUPG:] GOODSIG ABC name\n"), None);
        assert_eq!(
            valid_signature("[GNUPG:] VALIDSIG SUB 2026-01-01 0 0 4 0 22 10 00 PRIMARY\n"),
            Some(Signer {
                fingerprint: "SUB".to_owned(),
                primary: "PRIMARY".to_owned()
            })
        );
        assert_eq!(
            valid_signature("[GNUPG:] VALIDSIG ONLY\n"),
            Some(Signer {
                fingerprint: "ONLY".to_owned(),
                primary: "ONLY".to_owned()
            })
        );
    }
}

//! Detached OpenPGP signatures through the `gpg` program.
//!
//! Signing and checking go through GnuPG itself rather than a Rust OpenPGP
//! implementation, so the release is signed and verified exactly as a user's
//! `gpg --verify` will. A signature counts only when GnuPG's machine-readable
//! status names exactly one good, valid signature by the expected primary key
//! and reports nothing revoked, expired or erroneous.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Why signing or checking failed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GpgError {
    /// `gpg` could not be started.
    #[error("cannot run {program}: {message}")]
    Spawn {
        /// The program.
        program: String,
        /// What the system reported.
        message: String,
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
    /// A fingerprint that is not 40 or 64 hexadecimal digits.
    #[error("`{0}` is not a 40- or 64-digit hexadecimal key fingerprint")]
    Fingerprint(String),
}

/// A full OpenPGP key fingerprint: upper-case hexadecimal, 40 digits for a
/// v4 key or 64 for a v5 or v6 key. Spaces are dropped, so the grouped form
/// `gpg --fingerprint` prints is accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint(String);

impl Fingerprint {
    /// Parses and normalises a fingerprint.
    pub fn parse(text: &str) -> Result<Self, GpgError> {
        let digits: String = text
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_uppercase();
        let hex = digits.bytes().all(|b| b.is_ascii_hexdigit());
        if hex && matches!(digits.len(), 40 | 64) {
            Ok(Self(digits))
        } else {
            Err(GpgError::Fingerprint(text.to_owned()))
        }
    }

    /// The normalised digits.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Who made a good signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signer {
    /// The fingerprint of the key that signed, which may be a subkey.
    pub fingerprint: String,
    /// The fingerprint of its primary key.
    pub primary: String,
}

/// Status keywords that disqualify a signature even when GnuPG exits 0.
const REFUSED: [&str; 10] = [
    "REVKEYSIG",
    "KEYREVOKED",
    "EXPKEYSIG",
    "KEYEXPIRED",
    "EXPSIG",
    "SIGEXPIRED",
    "BADSIG",
    "ERRSIG",
    "NODATA",
    "UNEXPECTED",
];

/// Checks GnuPG's `--status-fd` output for exactly one good, valid signature
/// whose primary key is `expected`, and names its signer.
pub fn check_status(status: &str, expected: &Fingerprint) -> Result<Signer, String> {
    let keywords: Vec<(&str, Vec<&str>)> = status
        .lines()
        .filter_map(|line| line.strip_prefix("[GNUPG:] "))
        .map(|line| {
            let mut words = line.split(' ');
            (words.next().unwrap_or_default(), words.collect())
        })
        .collect();
    if let Some((refused, _)) = keywords.iter().find(|(k, _)| REFUSED.contains(k)) {
        return Err(format!("gpg reported {refused}"));
    }
    let count = |keyword: &str| keywords.iter().filter(|(k, _)| *k == keyword).count();
    if count("NEWSIG") != 1 {
        return Err(format!(
            "expected one signature, gpg saw {}",
            count("NEWSIG")
        ));
    }
    if count("GOODSIG") != 1 {
        return Err("no GOODSIG status line".to_owned());
    }
    let valid: Vec<&Vec<&str>> = keywords
        .iter()
        .filter(|(k, _)| *k == "VALIDSIG")
        .map(|(_, fields)| fields)
        .collect();
    let [fields] = valid.as_slice() else {
        return Err("no single VALIDSIG status line".to_owned());
    };
    let (Some(fingerprint), Some(primary)) = (fields.first(), fields.get(9)) else {
        return Err("VALIDSIG names no primary key".to_owned());
    };
    if *primary != expected.as_str() {
        return Err(format!("signed by {primary}, not {}", expected.as_str()));
    }
    Ok(Signer {
        fingerprint: (*fingerprint).to_owned(),
        primary: (*primary).to_owned(),
    })
}

/// Makes and checks detached signatures.
pub trait Signing {
    /// Writes the ASCII-armoured detached signature of `file` to `signature`.
    fn sign(&self, file: &Path, signature: &Path) -> Result<(), GpgError>;

    /// Checks the detached `signature` of `file`, which `expected` must have
    /// made, and names the signer.
    fn verify(
        &self,
        signature: &Path,
        file: &Path,
        expected: &Fingerprint,
    ) -> Result<Signer, GpgError>;
}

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
        let output = command.output().map_err(|error| GpgError::Spawn {
            program: format!("{:?}", command.get_program()),
            message: error.to_string(),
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
}

impl Signing for Gpg {
    fn sign(&self, file: &Path, signature: &Path) -> Result<(), GpgError> {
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
        command.arg("--output").arg(signature).arg("--").arg(file);
        self.run(command, "sign", file).map(drop)
    }

    fn verify(
        &self,
        signature: &Path,
        file: &Path,
        expected: &Fingerprint,
    ) -> Result<Signer, GpgError> {
        let mut command = self.command();
        command.args(["--verify", "--"]).arg(signature).arg(file);
        let status = self.run(command, "verify", file)?;
        check_status(&status, expected).map_err(|message| GpgError::Failed {
            action: "verify",
            path: file.display().to_string(),
            message,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const FINGERPRINT: &str = "0123456789ABCDEF0123456789ABCDEF01234567";

    /// A stand-in for GnuPG on lanes without it: the "signature" is the
    /// file's SHA-256, and checking it feeds GnuPG-shaped status lines
    /// through [`check_status`].
    pub(crate) struct Digest;

    impl Signing for Digest {
        fn sign(&self, file: &Path, signature: &Path) -> Result<(), GpgError> {
            let bytes = std::fs::read(file).map_err(|e| GpgError::Spawn {
                program: "digest".to_owned(),
                message: e.to_string(),
            })?;
            std::fs::write(signature, crate::sha256(&bytes)).unwrap();
            Ok(())
        }

        fn verify(
            &self,
            signature: &Path,
            file: &Path,
            expected: &Fingerprint,
        ) -> Result<Signer, GpgError> {
            let signed = std::fs::read_to_string(signature).unwrap_or_default();
            let actual = crate::sha256(&std::fs::read(file).unwrap_or_default());
            let failed = |message: String| GpgError::Failed {
                action: "verify",
                path: file.display().to_string(),
                message,
            };
            if signed != actual {
                return Err(failed("BAD signature".to_owned()));
            }
            let status = format!(
                "[GNUPG:] NEWSIG\n[GNUPG:] GOODSIG 89ABCDEF01234567 Test\n[GNUPG:] VALIDSIG {FINGERPRINT} 2026-11-25 0 0 4 0 22 10 00 {FINGERPRINT}\n"
            );
            check_status(&status, expected).map_err(failed)
        }
    }

    /// A throwaway keyring holding one signing key with no passphrase. Its
    /// agent is stopped when it is dropped.
    #[cfg(target_os = "linux")]
    pub(crate) struct Keyring {
        pub dir: tempfile::TempDir,
        pub fingerprint: Fingerprint,
    }

    #[cfg(target_os = "linux")]
    impl Keyring {
        pub(crate) fn new() -> Self {
            // A short path under /tmp keeps gpg-agent's sockets inside the
            // 108-byte Unix socket path limit whatever $TMPDIR is.
            let dir = tempfile::Builder::new()
                .prefix("ltg-")
                .tempdir_in("/tmp")
                .unwrap();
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
                .expect("gpg reports the new key");
            Self {
                dir,
                fingerprint: Fingerprint::parse(fingerprint).unwrap(),
            }
        }

        pub(crate) fn gpg(&self) -> Gpg {
            Gpg {
                home: Some(self.dir.path().to_owned()),
                ..Gpg::default()
            }
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for Keyring {
        fn drop(&mut self) {
            let _ = Command::new("gpgconf")
                .arg("--homedir")
                .arg(self.dir.path())
                .args(["--kill", "all"])
                .output();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signatures_name_their_key_and_tampering_is_refused() {
        let keyring = Keyring::new();
        let gpg = keyring.gpg();
        let file = keyring.dir.path().join("-artifact");
        std::fs::write(&file, b"payload").unwrap();
        let signature = keyring.dir.path().join("-artifact.asc");
        gpg.sign(&file, &signature).unwrap();
        let signer = gpg.verify(&signature, &file, &keyring.fingerprint).unwrap();
        assert_eq!(signer.primary, keyring.fingerprint.as_str());

        let other = Fingerprint::parse(FINGERPRINT).unwrap();
        let wrong = gpg.verify(&signature, &file, &other).unwrap_err();
        assert!(wrong.to_string().contains(", not 0123"), "{wrong}");

        let named = Gpg {
            key: Some(keyring.fingerprint.as_str().to_owned()),
            ..keyring.gpg()
        };
        named.sign(&file, &signature).unwrap();
        std::fs::write(&file, b"payloaD").unwrap();
        let refused = gpg
            .verify(&signature, &file, &keyring.fingerprint)
            .unwrap_err()
            .to_string();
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
        let expected = Fingerprint::parse(FINGERPRINT).unwrap();
        let refused = silent
            .verify(Path::new("a.asc"), Path::new("a"), &expected)
            .unwrap_err();
        assert_eq!(
            refused.to_string(),
            "gpg verify a failed: expected one signature, gpg saw 0"
        );
    }

    #[test]
    fn fingerprints_are_normalised_and_checked() {
        let grouped = "0123 4567 89ab cdef 0123  4567 89AB CDEF 0123 4567";
        assert_eq!(Fingerprint::parse(grouped).unwrap().as_str(), FINGERPRINT);
        assert_eq!(
            Fingerprint::parse(&"A".repeat(64)).unwrap().as_str().len(),
            64
        );
        for bad in ["", "0000", &"G".repeat(40), &"A".repeat(41)] {
            assert_eq!(
                Fingerprint::parse(bad),
                Err(GpgError::Fingerprint(bad.to_owned()))
            );
        }
    }

    fn status(extra: &str, valid: &str) -> String {
        format!(
            "[GNUPG:] NEWSIG\n[GNUPG:] KEY_CONSIDERED {FINGERPRINT} 0\n[GNUPG:] GOODSIG 89ABCDEF01234567 Test\n{valid}{extra}[GNUPG:] TRUST_ULTIMATE 0 pgp\n"
        )
    }

    const VALID: &str = "[GNUPG:] VALIDSIG SUBKEY 2026-11-25 0 0 4 0 22 10 00 0123456789ABCDEF0123456789ABCDEF01234567\n";

    #[test]
    fn only_one_good_valid_unrevoked_signature_by_the_primary_key_counts() {
        let expected = Fingerprint::parse(FINGERPRINT).unwrap();
        assert_eq!(
            check_status(&status("", VALID), &expected),
            Ok(Signer {
                fingerprint: "SUBKEY".to_owned(),
                primary: FINGERPRINT.to_owned(),
            })
        );
        for refused in REFUSED {
            let line = format!("[GNUPG:] {refused} 89ABCDEF01234567 Test\n");
            assert_eq!(
                check_status(&status(&line, VALID), &expected),
                Err(format!("gpg reported {refused}"))
            );
        }
        let twice = format!("{}{}", status("", VALID), status("", VALID));
        assert_eq!(
            check_status(&twice, &expected),
            Err("expected one signature, gpg saw 2".to_owned())
        );
        let no_good = status("", VALID).replace("GOODSIG", "KEYID");
        assert_eq!(
            check_status(&no_good, &expected),
            Err("no GOODSIG status line".to_owned())
        );
        assert_eq!(
            check_status(&status("", ""), &expected),
            Err("no single VALIDSIG status line".to_owned())
        );
        let short = "[GNUPG:] VALIDSIG SUBKEY 2026-11-25 0 0 4 0 22 10 00\n";
        assert_eq!(
            check_status(&status("", short), &expected),
            Err("VALIDSIG names no primary key".to_owned())
        );
        let other = Fingerprint::parse(&"B".repeat(40)).unwrap();
        assert_eq!(
            check_status(&status("", VALID), &other),
            Err(format!("signed by {FINGERPRINT}, not {}", "B".repeat(40)))
        );
    }

    #[test]
    fn the_digest_stand_in_signs_and_refuses_like_gpg() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("artifact");
        let signature = dir.path().join("artifact.asc");
        let expected = Fingerprint::parse(FINGERPRINT).unwrap();
        assert!(Digest.sign(&file, &signature).is_err(), "no file to sign");
        std::fs::write(&file, b"payload").unwrap();
        Digest.sign(&file, &signature).unwrap();
        assert_eq!(
            Digest.verify(&signature, &file, &expected).unwrap().primary,
            FINGERPRINT
        );
        std::fs::write(&file, b"payloaD").unwrap();
        assert!(Digest.verify(&signature, &file, &expected).is_err());
    }
}

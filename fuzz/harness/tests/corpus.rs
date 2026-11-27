//! The fuzz package, the harness and the checked-in corpus agree: each
//! harness target has a libFuzzer binary in `fuzz/Cargo.toml`, a source in
//! `fuzz/fuzz_targets/` that runs it, and a corpus directory with seeds;
//! dictionaries name existing targets and parse as libFuzzer reads them.
//! Every seed and dictionary also survives the repository's hygiene hooks
//! byte for byte, so committing one never rewrites it.

use std::path::{Path, PathBuf};

use lt_fuzz::TARGETS;

fn fuzz() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// File names in `directory`, sorted.
fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("{}: {error}", directory.display()))
        .map(|entry| {
            entry
                .expect("a readable directory")
                .file_name()
                .into_string()
                .expect("UTF-8 names")
        })
        .collect();
    names.sort();
    names
}

fn targets() -> Vec<String> {
    let mut targets: Vec<String> = TARGETS
        .iter()
        .map(|target| target.name.to_owned())
        .collect();
    targets.sort();
    targets
}

#[test]
fn every_target_has_a_binary_a_source_and_seeds() {
    let fuzz = fuzz();
    let manifest: toml::Table = std::fs::read_to_string(fuzz.join("Cargo.toml"))
        .expect("the fuzz manifest")
        .parse()
        .expect("the fuzz manifest is TOML");
    let mut binaries = Vec::new();
    for bin in manifest["bin"].as_array().expect("[[bin]] entries") {
        let name = bin["name"].as_str().expect("a binary name");
        assert_eq!(
            bin["path"].as_str(),
            Some(format!("fuzz_targets/{name}.rs").as_str())
        );
        for flag in ["test", "doc", "bench"] {
            assert_eq!(
                bin.get(flag).and_then(toml::Value::as_bool),
                Some(false),
                "{name}: {flag}"
            );
        }
        let source = std::fs::read_to_string(fuzz.join("fuzz_targets").join(format!("{name}.rs")))
            .expect("the target source");
        assert!(
            source.contains(&format!("lt_fuzz::{name}(data)")),
            "{name}.rs runs another harness"
        );
        binaries.push(name.to_owned());
    }
    binaries.sort();
    assert_eq!(
        binaries,
        targets(),
        "fuzz/Cargo.toml lists other binaries than TARGETS"
    );
    let sources: Vec<String> = names(&fuzz.join("fuzz_targets"))
        .iter()
        .map(|name| name.strip_suffix(".rs").expect("Rust sources").to_owned())
        .collect();
    assert_eq!(
        sources,
        targets(),
        "fuzz/fuzz_targets holds other sources than TARGETS"
    );
    assert_eq!(
        names(&fuzz.join("corpus")),
        targets(),
        "fuzz/corpus holds other targets"
    );
    for target in targets() {
        assert!(
            !names(&fuzz.join("corpus").join(&target)).is_empty(),
            "{target} has no seeds"
        );
    }
}

/// Parses one libFuzzer dictionary line: blank, a `#` comment, or an
/// optional `name=` before a quoted value with `\\`, `\"` and `\xHH`
/// escapes. Returns the value's bytes.
fn entry(line: &str) -> Result<Option<Vec<u8>>, String> {
    let line = line.trim_start();
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }
    let quoted = line.find('"').ok_or("no quoted value")?;
    let name = line[..quoted].strip_suffix('=').unwrap_or(&line[..quoted]);
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(format!("the name {name:?} is not a word"));
    }
    let body = line[quoted + 1..]
        .trim_end()
        .strip_suffix('"')
        .ok_or("the value is not closed")?;
    let mut value = Vec::new();
    let mut bytes = body.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\\' => match bytes.next() {
                Some(escaped @ (b'\\' | b'"')) => value.push(escaped),
                Some(b'x') => {
                    let digits = [bytes.next(), bytes.next()];
                    let hex = digits
                        .iter()
                        .map(|digit| digit.map(char::from).and_then(|digit| digit.to_digit(16)))
                        .collect::<Option<Vec<u32>>>()
                        .ok_or("a \\x escape without two hex digits")?;
                    value.push(u8::try_from(hex[0] * 16 + hex[1]).expect("two hex digits"));
                }
                _ => return Err("an unknown escape".into()),
            },
            b'"' => return Err("an unescaped quote".into()),
            other => value.push(other),
        }
    }
    if value.is_empty() {
        return Err("an empty value".into());
    }
    Ok(Some(value))
}

#[test]
fn dictionaries_parse_and_name_targets() {
    let fuzz = fuzz();
    let targets = targets();
    for file in names(&fuzz.join("dict")) {
        let target = file
            .strip_suffix(".dict")
            .expect("dictionaries end in .dict");
        assert!(
            targets.iter().any(|known| known == target),
            "{file} names no target"
        );
        let text = std::fs::read_to_string(fuzz.join("dict").join(&file)).expect("UTF-8");
        let mut entries = 0;
        for (number, line) in text.lines().enumerate() {
            match entry(line) {
                Ok(Some(_)) => entries += 1,
                Ok(None) => {}
                Err(error) => panic!("{file}:{}: {error}", number + 1),
            }
        }
        assert!(entries > 0, "{file} is empty");
    }
}

#[test]
fn dictionary_lines_parse_as_libfuzzer_reads_them() {
    assert_eq!(entry("  # a comment"), Ok(None));
    assert_eq!(entry(""), Ok(None));
    assert_eq!(
        entry("kw1=\"PK\\x03\\x04\""),
        Ok(Some(b"PK\x03\x04".to_vec()))
    );
    assert_eq!(entry("\"a\\\\b\\\"c\""), Ok(Some(b"a\\b\"c".to_vec())));
    assert!(entry("kw=\"open").is_err());
    assert!(entry("kw=\"\"").is_err());
    assert!(entry("kw=\"\\q\"").is_err());
    assert!(entry("kw=\"\\x4\"").is_err());
    assert!(entry("k w=\"x\"").is_err());
    assert!(entry("kw=\"a\"b\"").is_err());
    assert!(entry("no quotes").is_err());
}

/// Whether pre-commit's `identify` calls the file text: no byte of its first
/// KiB outside the set it counts as text. Only text files reach the hooks.
fn identified_as_text(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .take(1024)
        .all(|&byte| matches!(byte, 7..=13 | 27 | 0x20..=0x7E | 0x80..=0xFF))
}

/// Python's `str.isspace`, which `rstrip` strips: Unicode white space and
/// the four information separators.
fn python_space(character: char) -> bool {
    character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character)
}

/// How forge's text hooks would change or refuse `bytes`.
fn hygiene(bytes: &[u8]) -> Vec<&'static str> {
    let mut problems = Vec::new();
    if !bytes.is_empty() && (!bytes.ends_with(b"\n") || bytes.ends_with(b"\n\n")) {
        problems.push("end-of-file-fixer wants exactly one final newline");
    }
    // trailing-whitespace decodes with errors="ignore" and universal newlines.
    let text = String::from_utf8_lossy(bytes)
        .replace('\u{fffd}', "")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if text.split('\n').any(|line| line.ends_with(python_space)) {
        problems.push("trailing-whitespace would strip a line end");
    }
    let marker = |line: &&[u8]| {
        [b"<<<<<<<", b"=======", b">>>>>>>"]
            .iter()
            .any(|marker| line.starts_with(*marker) && matches!(line.get(7), None | Some(b' ')))
    };
    if bytes.split(|&byte| byte == b'\n').any(|line| marker(&line)) {
        problems.push("check-merge-conflict sees a conflict marker");
    }
    let found = |needle: &[u8]| bytes.windows(needle.len()).any(|window| window == needle);
    if found(b"PRIVATE KEY-----") {
        problems.push("detect-private-key sees a key");
    }
    if [&b"TODO"[..], b"FIXME", b"XXX", b"HACK"]
        .iter()
        .any(|word| found(word))
    {
        problems.push("no-todo may see a work marker");
    }
    problems
}

#[test]
fn seeds_survive_the_hygiene_hooks() {
    let fuzz = fuzz();
    let mut files: Vec<PathBuf> = names(&fuzz.join("dict"))
        .iter()
        .map(|name| fuzz.join("dict").join(name))
        .collect();
    for target in targets() {
        let directory = fuzz.join("corpus").join(target);
        files.extend(names(&directory).iter().map(|name| directory.join(name)));
    }
    let mut problems = Vec::new();
    for file in &files {
        let bytes = std::fs::read(file).expect("a readable file");
        let name = file
            .file_name()
            .and_then(|name| name.to_str())
            .expect("UTF-8 names");
        // check-json, check-toml and check-yaml pick files by extension.
        if file.parent().is_some_and(|parent| parent.ends_with("dict")) {
            assert!(name.ends_with(".dict"), "{name}");
        } else if name.contains('.') {
            problems.push(format!("{}: a seed name with an extension", file.display()));
        }
        if bytes.len() > 2 << 20 {
            problems.push(format!(
                "{}: over check-added-large-files' 2 MiB",
                file.display()
            ));
        }
        if identified_as_text(&bytes) {
            problems.extend(
                hygiene(&bytes)
                    .iter()
                    .map(|problem| format!("{}: {problem}", file.display())),
            );
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_hygiene_model_matches_the_hooks() {
    assert!(identified_as_text(b"schema_version = 1\n"));
    assert!(!identified_as_text(b"PK\x03\x04"));
    assert!(
        identified_as_text(b"caf\xe9\n"),
        "bytes above 0x7F count as text"
    );
    assert!(hygiene(b"clean\nlines\n").is_empty());
    assert!(hygiene(b"").is_empty());
    assert_eq!(hygiene(b"no newline").len(), 1);
    assert_eq!(hygiene(b"two\n\n").len(), 1);
    assert_eq!(hygiene(b"space \n").len(), 1);
    assert_eq!(
        hygiene(b"crlf\r\n").len(),
        0,
        "universal newlines hide a CRLF"
    );
    assert_eq!(hygiene(b"cr \rlf\n").len(), 1);
    assert_eq!(
        hygiene(b"tab\t\xff\n").len(),
        1,
        "an invalid byte is dropped first"
    );
    assert_eq!(hygiene(b"sep\x1f\n").len(), 1);
    assert_eq!(hygiene(b"=======\n").len(), 1);
    assert_eq!(hygiene(b"======= x\n").len(), 1);
    assert!(hygiene(b"=======x\n").is_empty());
    // Split so that the hook does not find a key in this file.
    let key = [&b"-----BEGIN RSA PRIVATE"[..], b" KEY-----\n"].concat();
    assert_eq!(hygiene(&key).len(), 1);
    assert_eq!(hygiene(b"# FIXME\n").len(), 1);
}

//! A declaration scanner for the NeeView C# reference tree.
//!
//! It reads only what the ledger needs: type and member declarations, attributes
//! and initialiser text. Method bodies stay token ranges for the extractors.

pub mod decl;
pub mod lexer;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use decl::{Member, TypeDecl};
use lexer::Source;

/// Failure to read or scan the reference tree.
#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    /// A file could not be read.
    #[error("{path}: {source}")]
    Io {
        /// File or directory that failed.
        path: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// A file does not have the expected C# shape.
    #[error("{path}:{line}: {message}")]
    Syntax {
        /// File relative to the reference checkout.
        path: String,
        /// One-based line.
        line: usize,
        /// What was expected.
        message: String,
    },
    /// A construct the ledger depends on is absent.
    #[error("{construct} not found in {scope}")]
    Missing {
        /// The construct that was looked up.
        construct: String,
        /// Where it was expected.
        scope: String,
    },
}

/// A declared type together with the file that declares it.
#[derive(Clone, Copy, Debug)]
pub struct TypeRef<'a> {
    /// Declaring file.
    pub source: &'a Source,
    /// The declaration.
    pub decl: &'a TypeDecl,
}

impl TypeRef<'_> {
    /// Members declared directly in this part of the type.
    pub fn members(&self) -> Result<Vec<Member>, ScanError> {
        decl::members(self.source, self.decl.body.clone())
    }
}

/// The scanned `.cs` files of a reference checkout.
#[derive(Debug, Default)]
pub struct SourceTree {
    files: BTreeMap<String, (Source, Vec<TypeDecl>)>,
    failed: BTreeMap<String, String>,
}

impl SourceTree {
    /// Scans every `.cs` file below `root/<dir>` for each of `dirs`.
    pub fn load(root: &Path, dirs: &[&str]) -> Result<Self, ScanError> {
        let mut tree = Self::default();
        for dir in dirs {
            let mut pending = vec![root.join(dir)];
            while let Some(current) = pending.pop() {
                let io = |source| ScanError::Io {
                    path: current.display().to_string(),
                    source,
                };
                for entry in fs::read_dir(&current).map_err(io)? {
                    let path = entry.map_err(io)?.path();
                    if path.is_dir() {
                        pending.push(path);
                    } else if path.extension().is_some_and(|extension| extension == "cs") {
                        let bytes = fs::read(&path).map_err(io)?;
                        let relative = path.strip_prefix(root).unwrap_or(&path);
                        let name = relative
                            .components()
                            .map(|c| c.as_os_str().to_string_lossy())
                            .collect::<Vec<_>>();
                        tree.add(&name.join("/"), &String::from_utf8_lossy(&bytes));
                    }
                }
            }
        }
        Ok(tree)
    }

    /// Builds a tree from in-memory `(path, text)` pairs.
    pub fn from_texts<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut tree = Self::default();
        for (path, text) in files {
            tree.add(path, text);
        }
        tree
    }

    /// Scans one file. A file that does not scan is remembered and only reported
    /// when something it should have declared is looked up.
    fn add(&mut self, path: &str, text: &str) {
        match Source::parse(path, text)
            .and_then(|source| decl::types(&source).map(|types| (source, types)))
        {
            Ok(scanned) => {
                self.files.insert(path.to_owned(), scanned);
            }
            Err(error) => {
                self.failed.insert(path.to_owned(), error.to_string());
            }
        }
    }

    /// The file at `path`, relative to the checkout root.
    pub fn file(&self, path: &str) -> Result<&Source, ScanError> {
        match (self.files.get(path), self.failed.get(path)) {
            (Some((source, _)), _) => Ok(source),
            (None, Some(error)) => Err(ScanError::Missing {
                construct: format!("scannable file ({error})"),
                scope: path.to_owned(),
            }),
            (None, None) => Err(ScanError::Missing {
                construct: "file".to_owned(),
                scope: path.to_owned(),
            }),
        }
    }

    /// Every declaration of `name`, in path order. Partial types have several.
    pub fn find(&self, name: &str) -> Vec<TypeRef<'_>> {
        let parts = self.files.values().flat_map(|(source, types)| {
            types
                .iter()
                .filter(move |decl| decl.name == name)
                .map(move |decl| TypeRef { source, decl })
        });
        parts.collect()
    }

    /// The declarations of `name`, or an error that lists the files that failed to scan.
    pub fn require(&self, name: &str) -> Result<Vec<TypeRef<'_>>, ScanError> {
        let found = self.find(name);
        if !found.is_empty() {
            return Ok(found);
        }
        let failed: Vec<&str> = self.failed.values().map(String::as_str).collect();
        let scope = if failed.is_empty() {
            "the reference tree".to_owned()
        } else {
            format!("the reference tree (unscannable: {})", failed.join("; "))
        };
        Err(ScanError::Missing {
            construct: format!("type `{name}`"),
            scope,
        })
    }

    /// The single declaration of `name` inside the file at `path`.
    pub fn require_in(&self, path: &str, name: &str) -> Result<TypeRef<'_>, ScanError> {
        let source = self.file(path)?;
        let types = &self.files[path].1;
        let decl = types.iter().find(|decl| decl.name == name);
        let decl = decl.ok_or_else(|| ScanError::Missing {
            construct: format!("type `{name}`"),
            scope: path.to_owned(),
        })?;
        Ok(TypeRef { source, decl })
    }

    /// Paths of scanned files that start with `prefix`, in path order.
    pub fn paths<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = &'a str> {
        self.files
            .keys()
            .map(String::as_str)
            .filter(move |path| path.starts_with(prefix))
    }

    /// Types declared in the file at `path`.
    pub fn types_in(&self, path: &str) -> Result<Vec<TypeRef<'_>>, ScanError> {
        let source = self.file(path)?;
        Ok(self.files[path]
            .1
            .iter()
            .map(|decl| TypeRef { source, decl })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_types_are_found_across_files_and_misses_name_broken_files() {
        let tree = SourceTree::from_texts([
            ("a/One.cs", "partial class P { int a; }"),
            ("a/Two.cs", "partial class P { int b; } enum E { X }"),
            ("a/Bad.cs", "class Q { \"unterminated"),
        ]);
        assert_eq!(tree.find("P").len(), 2);
        assert_eq!(tree.require("E").unwrap()[0].source.path, "a/Two.cs");
        assert_eq!(
            tree.require_in("a/One.cs", "P").unwrap().members().unwrap()[0].name,
            "a"
        );
        assert_eq!(tree.types_in("a/Two.cs").unwrap().len(), 2);
        assert_eq!(tree.paths("a/T").collect::<Vec<_>>(), ["a/Two.cs"]);
        let missing = tree.require("Q").unwrap_err().to_string();
        assert!(
            missing.contains("type `Q`") && missing.contains("a/Bad.cs:1"),
            "{missing}"
        );
        assert!(
            tree.file("a/Bad.cs")
                .unwrap_err()
                .to_string()
                .contains("unterminated")
        );
        assert!(
            tree.file("a/None.cs")
                .unwrap_err()
                .to_string()
                .contains("file not found in a/None.cs")
        );
        assert!(
            tree.require_in("a/One.cs", "E")
                .unwrap_err()
                .to_string()
                .contains("type `E` not found in a/One.cs")
        );
        let clean = SourceTree::from_texts([("x.cs", "class A { }")]);
        assert_eq!(
            clean.require("B").unwrap_err().to_string(),
            "type `B` not found in the reference tree"
        );
    }

    #[test]
    fn load_reads_nested_directories_and_reports_missing_roots() {
        let root = std::env::temp_dir().join(format!("xtask-tree-{}", std::process::id()));
        fs::create_dir_all(root.join("src/deep")).unwrap();
        fs::write(root.join("src/deep/A.cs"), "class A { }").unwrap();
        fs::write(root.join("src/notes.txt"), "class Ignored { }").unwrap();
        let tree = SourceTree::load(&root, &["src"]).unwrap();
        assert_eq!(tree.require("A").unwrap()[0].source.path, "src/deep/A.cs");
        assert!(tree.find("Ignored").is_empty());
        assert!(matches!(
            SourceTree::load(&root, &["absent"]),
            Err(ScanError::Io { .. })
        ));
        fs::remove_dir_all(&root).unwrap();
    }
}

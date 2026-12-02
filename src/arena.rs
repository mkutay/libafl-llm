//! The vendored Lean Kernel Arena corpus.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::{Result, sha256};

/// An Arena test's exported input.
pub struct Export {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// The catalog written by `arena/download.py`.
#[derive(Deserialize)]
pub struct Arena {
    #[serde(skip)]
    root: PathBuf,
    #[serde(rename = "arena_revision")]
    pub revision: String,
    tests: Vec<Test>,
}

#[derive(Deserialize)]
struct Test {
    name: String,
    input: Option<String>,
    seed_candidate: bool,
    upstream: Upstream,
}

#[derive(Deserialize)]
struct Upstream {
    sha256: String,
}

impl Arena {
    /// Reads the catalog of an unpacked corpus.
    pub fn open(root: &Path) -> Result<Self> {
        let mut arena: Self = serde_json::from_slice(&fs::read(root.join("corpus.json"))?)?;
        arena.root = root.to_owned();
        Ok(arena)
    }

    /// Seed candidates whose names start with `group`: tests that Arena
    /// expects to be accepted, with axiom-free exports in format 3.1.0.
    pub fn seeds(&self, group: &str) -> Result<Vec<Export>> {
        self.tests
            .iter()
            .filter(|test| test.seed_candidate && test.name.starts_with(group))
            .map(|test| self.read(test))
            .collect()
    }

    /// The export of the test called `name`.
    pub fn export(&self, name: &str) -> Result<Export> {
        let test = self.tests.iter().find(|test| test.name == name);
        self.read(test.ok_or_else(|| format!("no Arena test {name}"))?)
    }

    fn read(&self, test: &Test) -> Result<Export> {
        let input = test
            .input
            .as_ref()
            .ok_or_else(|| format!("{} has no export", test.name))?;
        let bytes = fs::read(self.root.join(input))?;
        if sha256(&bytes) != test.upstream.sha256 {
            return Err(format!("{input} differs from its Arena hash").into());
        }
        Ok(Export {
            name: test.name.clone(),
            bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendored_corpus_has_the_documented_seeds() {
        let arena =
            Arena::open(&Path::new(env!("CARGO_MANIFEST_DIR")).join("arena/corpus")).unwrap();
        assert_eq!(arena.revision, "e38a7d3fe9c8bfb9ce98d202a4d4448b1c624b4b");
        assert_eq!(arena.seeds("tutorial/").unwrap().len(), 90);
        assert_eq!(arena.seeds("").unwrap().len(), 122);
        assert!(arena.export("tutorial/002_badDef").is_ok());
        assert!(arena.export("tutorial/missing").is_err());
    }

    #[test]
    fn changed_exports_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let catalog = r#"{"arena_revision":"fixture","tests":[{"name":"a","input":"a.ndjson","seed_candidate":true,"upstream":{"sha256":"0"}}]}"#;
        fs::write(root.path().join("corpus.json"), catalog).unwrap();
        fs::write(root.path().join("a.ndjson"), "changed").unwrap();
        let arena = Arena::open(root.path()).unwrap();
        assert!(arena.seeds("").is_err());
        assert!(arena.export("a").is_err());
    }
}

//! Deterministic selection of Lean exports from a directory or a pinned list.

use std::{collections::BTreeMap, fs, path::Path};

use serde::Deserialize;

use crate::{Result, canonical, sha256};

pub struct Seed {
    pub name: String,
    pub bytes: Vec<u8>,
    pub sha256: String,
}

pub struct Seeds {
    pub revision: Option<String>,
    pub entries: Vec<Seed>,
}

/// Read matching exports in name order. A directory supplies its immediate
/// `.ndjson` files. A manifest pins relative paths to SHA-256 hashes.
pub fn load(source: &Path, prefix: &str) -> Result<Seeds> {
    #[derive(Deserialize)]
    struct Manifest {
        revision: String,
        files: BTreeMap<String, String>,
    }

    let source = canonical(source)?;
    let mut entries = Vec::new();
    let mut add = |root: &Path, file: &str, expected: Option<&str>| -> Result<()> {
        let name = file
            .strip_suffix(".ndjson")
            .ok_or_else(|| format!("expected an .ndjson file, got {file}"))?;
        if !name.starts_with(prefix) {
            return Ok(());
        }
        let path = root.join(file);
        let bytes = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let hash = sha256(&bytes);
        if expected.is_some_and(|pin| pin != hash) {
            return Err(format!("{} differs from its pinned SHA-256", path.display()).into());
        }
        entries.push(Seed {
            name: name.into(),
            bytes,
            sha256: hash,
        });
        Ok(())
    };
    let revision = if source.is_dir() {
        for entry in fs::read_dir(&source)? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && entry.path().extension().is_some_and(|ext| ext == "ndjson")
            {
                add(
                    &source,
                    entry.file_name().to_str().ok_or("non-UTF-8 export name")?,
                    None,
                )?;
            }
        }
        None
    } else {
        let manifest: Manifest = serde_json::from_slice(&fs::read(&source)?)
            .map_err(|e| format!("{}: {e}", source.display()))?;
        let root = source.parent().ok_or("missing manifest directory")?;
        for (file, hash) in manifest.files {
            if file.split('/').any(|part| matches!(part, "" | "." | "..")) {
                return Err(format!("invalid relative export path {file:?}").into());
            }
            add(root, &file, Some(&hash))?;
        }
        Some(manifest.revision)
    };
    if entries.is_empty() {
        return Err(format!("no exports matching {prefix:?} in {}", source.display()).into());
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Seeds { revision, entries })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn bundled(prefix: &str) -> Vec<Seed> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("arena/corpus/inputs/seeds.json");
        load(&path, prefix).unwrap().entries
    }

    #[test]
    fn bundled_manifests_match_provenance() {
        #[derive(Deserialize)]
        struct Provenance {
            revision: String,
            original_outcomes: BTreeMap<String, String>,
        }

        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("arena/corpus");
        let provenance: Provenance =
            serde_json::from_slice(&fs::read(corpus.join("provenance.json")).unwrap()).unwrap();
        let root = corpus.join("inputs");
        let seeds = load(&root.join("seeds.json"), "").unwrap();
        let controls = load(&root.join("controls.json"), "").unwrap();
        assert_eq!(
            seeds.revision.as_deref(),
            Some(provenance.revision.as_str())
        );
        assert_eq!(controls.revision, seeds.revision);
        for (entries, outcome) in [(&seeds.entries, "accept"), (&controls.entries, "reject")] {
            for seed in entries {
                let file = format!("{}.ndjson", seed.name);
                assert_eq!(
                    provenance.original_outcomes.get(&file).map(String::as_str),
                    Some(outcome),
                    "{file}"
                );
            }
        }
        assert!(
            controls
                .entries
                .iter()
                .all(|c| seeds.entries.iter().all(|s| s.sha256 != c.sha256))
        );
    }

    #[test]
    fn directory_uses_only_exports_in_name_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for file in ["b.ndjson", "a-1.ndjson", "a.ndjson", "a.lean"] {
            fs::write(root.join(file), file).unwrap();
        }
        fs::create_dir(root.join("nested.ndjson")).unwrap();
        let seeds = load(root, "a").unwrap();
        assert!(seeds.revision.is_none());
        assert_eq!(
            seeds
                .entries
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["a", "a-1"]
        );
        assert!(load(root, "missing").is_err());
    }

    #[test]
    fn manifest_rejects_changed_exports() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seeds.json");
        fs::write(dir.path().join("a.ndjson"), "changed").unwrap();
        fs::write(&path, r#"{"revision":"fixture","files":{"a.ndjson":"0"}}"#).unwrap();
        assert!(load(&path, "").is_err());
    }
}

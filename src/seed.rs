//! Deterministic selection of standalone Lean sources.

use std::{collections::BTreeMap, fs, path::Path};

use serde::{Deserialize, Serialize};

use crate::{Result, canonical, sha256};

#[derive(Clone, Serialize)]
pub struct Source {
    pub name: String,
    pub text: String,
    #[serde(skip)]
    pub sha256: String,
}

pub struct Seeds {
    pub revision: Option<String>,
    pub entries: Vec<Source>,
}

/// Read matching sources in name order. A directory supplies its immediate
/// `.lean` files. A manifest pins relative paths to SHA-256 hashes.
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
            .strip_suffix(".lean")
            .ok_or_else(|| format!("expected a .lean file, got {file}"))?;
        if name.is_empty() {
            return Err("empty Lean source name".into());
        }
        if !name.starts_with(prefix) {
            return Ok(());
        }
        let path = root.join(file);
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let hash = sha256(text.as_bytes());
        if expected.is_some_and(|pin| pin != hash) {
            return Err(format!("{} differs from its pinned SHA-256", path.display()).into());
        }
        entries.push(Source {
            name: name.into(),
            text,
            sha256: hash,
        });
        Ok(())
    };
    let revision = if source.is_dir() {
        for entry in fs::read_dir(&source)? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && entry.path().extension().is_some_and(|ext| ext == "lean")
            {
                add(
                    &source,
                    entry.file_name().to_str().ok_or("non-UTF-8 source name")?,
                    None,
                )?;
            }
        }
        None
    } else if source.extension().is_some_and(|ext| ext == "lean") {
        add(
            source.parent().ok_or("missing source directory")?,
            source
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or("non-UTF-8 source name")?,
            None,
        )?;
        None
    } else {
        let manifest: Manifest = serde_json::from_slice(&fs::read(&source)?)
            .map_err(|e| format!("{}: {e}", source.display()))?;
        let root = source.parent().ok_or("missing manifest directory")?;
        for (file, hash) in manifest.files {
            if file.split('/').any(|part| matches!(part, "" | "." | "..")) {
                return Err(format!("invalid relative source path {file:?}").into());
            }
            add(root, &file, Some(&hash))?;
        }
        Some(manifest.revision)
    };
    if entries.is_empty() {
        return Err(format!(
            "no Lean sources matching {prefix:?} in {}",
            source.display()
        )
        .into());
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Seeds { revision, entries })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn bundled_manifests_pin_every_source_once() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("seeds");
        let seeds = load(&root.join("seeds.json"), "").unwrap();
        let controls = load(&root.join("controls.json"), "").unwrap();
        assert_eq!(seeds.revision, controls.revision);
        assert_eq!(seeds.entries.len(), 251);
        assert_eq!(controls.entries.len(), 6);
        assert!(
            seeds
                .entries
                .iter()
                .all(|s| !s.name.starts_with("controls/"))
        );
        assert!(
            controls
                .entries
                .iter()
                .all(|s| s.name.starts_with("controls/"))
        );
        let mut files = BTreeSet::new();
        for s in seeds.entries.iter().chain(&controls.entries) {
            assert!(files.insert(root.join(format!("{}.lean", s.name))));
        }
        for group in fs::read_dir(root).unwrap() {
            let group = group.unwrap().path();
            if group.is_dir() {
                for file in fs::read_dir(group).unwrap() {
                    let path = file.unwrap().path();
                    if path.extension().is_some_and(|ext| ext == "lean") {
                        assert!(files.remove(&path), "unregistered {}", path.display());
                    }
                }
            }
        }
        assert!(files.is_empty());
    }

    #[test]
    fn directory_selects_only_direct_sources_in_name_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for file in ["b.lean", "a-1.lean", "a.lean", "a.ndjson"] {
            fs::write(root.join(file), file).unwrap();
        }
        fs::create_dir(root.join("nested.lean")).unwrap();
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
        let single = load(&root.join("a-1.lean"), "").unwrap();
        assert_eq!(single.entries[0].text, "a-1.lean");
        assert_eq!(single.entries[0].sha256, sha256(b"a-1.lean"));
    }

    #[test]
    fn manifest_requires_pinned_relative_source_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seeds.json");
        fs::write(dir.path().join("a.lean"), "changed").unwrap();
        for (name, message) in [
            ("a.lean", "pinned SHA-256"),
            ("../a.lean", "relative source"),
            ("a.ndjson", "expected a .lean"),
        ] {
            let manifest = serde_json::json!({"revision":"fixture","files":{(name):"0"}});
            fs::write(&path, manifest.to_string()).unwrap();
            assert!(load(&path, "").err().unwrap().to_string().contains(message));
        }
    }
}

//! Deterministic selection of standalone Lean sources.

use std::{collections::BTreeMap, fs, path::Path};

use serde::{Deserialize, Serialize};

use crate::{Result, canonical, sha256};

/// A standalone Lean file verified against its manifest.
#[derive(Clone, Serialize)]
pub struct LeanSource {
    pub name: String,
    pub text: String,
    #[serde(skip)]
    pub sha256: String,
}

impl LeanSource {
    fn read(path: &Path, name: &str, expected: String) -> Result<Self> {
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if sha256(text.as_bytes()) != expected {
            return Err(format!("{} differs from its pinned SHA-256", path.display()).into());
        }
        Ok(Self {
            name: name.into(),
            text,
            sha256: expected,
        })
    }
}

pub struct SourceSet {
    /// Upstream revision, if the sources came from a versioned collection.
    pub revision: Option<String>,
    pub entries: Vec<LeanSource>,
}

#[derive(Deserialize)]
struct Manifest {
    revision: Option<String>,
    files: BTreeMap<String, String>,
}

fn source_name(file: &str) -> Result<&str> {
    if file.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return Err(format!("invalid relative source path {file:?}").into());
    }
    file.strip_suffix(".lean")
        .filter(|name| !name.is_empty() && !name.ends_with('/'))
        .ok_or_else(|| format!("expected a .lean file, got {file}").into())
}

/// Read the matching entries of a pinned JSON manifest in source name order.
pub fn load(path: &Path, prefix: &str) -> Result<SourceSet> {
    let path = canonical(path)?;
    let bytes =
        fs::read(&path).map_err(|e| format!("cannot read manifest {}: {e}", path.display()))?;
    let manifest: Manifest = serde_json::from_slice(&bytes)
        .map_err(|e| format!("invalid manifest {}: {e}", path.display()))?;
    let root = path.parent().ok_or("missing manifest directory")?;
    let mut entries = Vec::new();
    for (file, hash) in manifest.files {
        let name = source_name(&file)?;
        if name.starts_with(prefix) {
            entries.push(LeanSource::read(&root.join(&file), name, hash)?);
        }
    }
    if entries.is_empty() {
        return Err(format!("no Lean sources matching {prefix:?} in {}", path.display()).into());
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(SourceSet {
        revision: manifest.revision,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_sources_load_at_the_same_revision() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("seeds");
        let seeds = load(&root.join("seeds.json"), "").unwrap();
        let controls = load(&root.join("controls.json"), "").unwrap();
        assert!(seeds.revision.is_some());
        assert_eq!(seeds.revision, controls.revision);
        assert_eq!(seeds.entries.len(), 253);
        assert_eq!(controls.entries.len(), 6);
    }

    #[test]
    fn loads_only_the_selected_sources_in_name_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("seeds.json");
        fs::write(root.join("a.lean"), "A").unwrap();
        fs::write(root.join("a-1.lean"), "B").unwrap();
        let manifest = serde_json::json!({"files": {
            "a-1.lean": sha256(b"B"), "a.lean": sha256(b"A"), "other.lean": sha256(b"C")
        }});
        fs::write(&path, manifest.to_string()).unwrap();
        let seeds = load(&path, "a").unwrap();
        assert!(seeds.revision.is_none());
        let names = seeds.entries.iter().map(|s| s.name.as_str());
        assert!(names.eq(["a", "a-1"]));
        assert_eq!(seeds.entries[1].text, "B");
        assert_eq!(seeds.entries[1].sha256, sha256(b"B"));
        assert!(load(&path, "missing").is_err());
        assert!(load(root, "").is_err());
        assert!(load(&root.join("a.lean"), "").is_err());
    }

    #[test]
    fn manifest_requires_pinned_relative_source_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seeds.json");
        fs::write(dir.path().join("a.lean"), "changed").unwrap();
        for (name, message) in [
            ("a.lean", "pinned SHA-256"),
            ("../a.lean", "relative source"),
            ("/a.lean", "relative source"),
            ("dir//a.lean", "relative source"),
            ("dir/.lean", "expected a .lean"),
            ("a.ndjson", "expected a .lean"),
        ] {
            let manifest = serde_json::json!({"revision":"fixture","files":{(name):"0"}});
            fs::write(&path, manifest.to_string()).unwrap();
            assert!(load(&path, "").err().unwrap().to_string().contains(message));
        }
    }
}

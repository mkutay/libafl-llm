//! The Lean toolchains and the instrumented kernel that a run uses.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{Result, canonical, process, sha256};

/// Embed the toolchain pin so the binary can check Lean outside the source tree.
const PINNED_LEAN: &str = include_str!("../lean-toolchain");
const DEADLINE: Duration = Duration::from_secs(60);

/// A binary and its SHA-256, as a run records it.
#[derive(Clone, Debug, Serialize)]
pub struct Binary {
    pub path: PathBuf,
    pub sha256: String,
}

impl Binary {
    pub fn of(path: &Path) -> Result<Self> {
        let path = canonical(path)?;
        Ok(Self {
            sha256: sha256(&fs::read(&path)?),
            path,
        })
    }
}

/// A Lean toolchain, a release or a nightly, by the version and commit that its
/// `lean` reports.
#[derive(Clone, Debug, Serialize)]
pub struct Release {
    #[serde(skip)]
    pub directory: PathBuf,
    pub version: String,
    pub commit: String,
}

impl Release {
    fn open(directory: &Path) -> Result<Self> {
        let directory = canonical(directory)?;
        let lean = directory.join("bin/lean");
        let ask = |flag| -> Result<String> {
            let run = process::run(&lean, &[flag], &[], &directory, DEADLINE)?;
            if run.exit_code != Some(0) {
                return Err(format!("{} {flag}: {}", lean.display(), run.stderr.trim()).into());
            }
            Ok(run.stdout.trim().to_owned())
        };
        Ok(Self {
            version: ask("--short-version")?,
            commit: ask("--githash")?,
            directory,
        })
    }

    /// The name that `lean-toolchain` gives this release: the tag of a Lean
    /// release or of a nightly.
    fn toolchain(&self) -> String {
        match self.version.split_once("-nightly-") {
            Some((_, date)) => format!("leanprover/lean4:nightly-{date}"),
            None => format!("leanprover/lean4:v{}", self.version),
        }
    }

    fn check_version(&self) -> Result<()> {
        let pinned = PINNED_LEAN.trim();
        if self.toolchain() != pinned {
            return Err(format!(
                "{} is Lean {}, but lean-toolchain names {pinned}",
                self.directory.display(),
                self.version
            )
            .into());
        }
        Ok(())
    }

    pub fn program(&self, name: &str) -> PathBuf {
        self.directory.join("bin").join(name)
    }
}

/// A checker that Cargo built from a pinned revision of its repository.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Crate {
    pub repository: String,
    pub revision: String,
    /// The compiler that built it.
    pub rustc: String,
}

/// The checkers that `scripts/build_kernel.py` builds: the pinned Lean's kernel
/// with coverage, with its assertions on and with sanitizers, and sokonanoda.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Kernel {
    #[serde(skip)]
    directory: PathBuf,
    commit: String,
    clang: String,
    /// How the kernel with coverage was compiled.
    flags: Vec<String>,
    /// How the kernel with its assertions on was compiled.
    assertion_flags: Vec<String>,
    /// How the kernel with sanitizers was compiled.
    sanitizer_flags: Vec<String>,
    /// Recorded with the checker that runs it.
    #[serde(skip_serializing)]
    pub sokonanoda: Crate,
}

impl Kernel {
    pub(crate) fn open(directory: &Path) -> Result<Self> {
        let record = directory.join("kernel.json");
        let unbuilt = |error: &dyn std::fmt::Display| {
            format!(
                "{}: {error}. Build the kernel with scripts/build_kernel.py",
                record.display()
            )
        };
        let bytes = fs::read(&record).map_err(|error| unbuilt(&error))?;
        let kernel: Self = serde_json::from_slice(&bytes).map_err(|error| unbuilt(&error))?;
        Ok(Self {
            directory: canonical(directory)?,
            ..kernel
        })
    }

    fn check_commit(&self, lean: &Release) -> Result<()> {
        if self.commit != lean.commit {
            return Err(format!(
                "{} was built from commit {}, but Lean {} is {}. Build it again with scripts/build_kernel.py",
                self.directory.display(), self.commit, lean.version, lean.commit
            )
            .into());
        }
        Ok(())
    }

    pub fn program(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }
}

/// The pinned Lean, the latest Lean release to compare with, and the
/// instrumented kernel, which must match the pinned Lean's commit.
pub struct Toolchains {
    pub lean: Release,
    pub release: Option<Release>,
    pub kernel: Kernel,
}

impl Toolchains {
    pub fn open(lean: &Path, release: Option<&Path>, kernel: &Path) -> Result<Self> {
        let lean = Release::open(lean)?;
        lean.check_version()?;
        let kernel = Kernel::open(kernel)?;
        kernel.check_commit(&lean)?;
        Ok(Self {
            lean,
            kernel,
            release: release.map(Release::open).transpose()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn release(root: &Path, name: &str, version: &str, commit: &str) -> PathBuf {
        let directory = root.join(name);
        let lean = directory.join("bin/lean");
        fs::create_dir_all(directory.join("bin")).unwrap();
        let body = format!(
            "#!/bin/sh\n[ \"$1\" = --short-version ] && echo {version}\n[ \"$1\" = --githash ] && echo {commit}\nexit 0\n"
        );
        fs::write(&lean, body).unwrap();
        fs::set_permissions(&lean, fs::Permissions::from_mode(0o700)).unwrap();
        directory
    }

    #[test]
    fn a_release_is_named_by_its_tag() {
        let named = |version: &str| {
            let directory = PathBuf::new();
            let commit = String::new();
            let version = version.to_owned();
            Release {
                directory,
                version,
                commit,
            }
            .toolchain()
        };
        assert_eq!(named("4.38.0-rc2"), "leanprover/lean4:v4.38.0-rc2");
        assert_eq!(named("4.38.0"), "leanprover/lean4:v4.38.0");
        let nightly = named("4.39.0-nightly-2026-12-25");
        assert_eq!(nightly, "leanprover/lean4:nightly-2026-12-25");
    }

    #[test]
    fn a_run_needs_the_pinned_lean_and_a_kernel_built_from_it() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        // A version that a build of the pinned toolchain reports.
        let tag = PINNED_LEAN.trim().rsplit_once(':').unwrap().1;
        let pinned = tag
            .strip_prefix('v')
            .map_or(format!("4.39.0-{tag}"), String::from);
        let lean = release(root, "lean", &pinned, "c0ffee");
        let other = release(root, "other", "4.38.0", "beef");
        let kernel = root.join("kernel");
        let error = |lean: &Path| {
            // A missing release must not mask a problem with the pinned build.
            let result = Toolchains::open(lean, Some(&root.join("missing")), &kernel);
            result.err().unwrap().to_string()
        };
        assert!(error(&other).contains("lean-toolchain names"));
        assert!(error(&lean).contains("scripts/build_kernel.py"));

        fs::create_dir(&kernel).unwrap();
        // A kernel built before the sanitizers and sokonanoda were.
        let mut record = serde_json::json!({
            "commit": "c0ffee", "clang": "18", "flags": ["-O3"], "assertion_flags": ["-O3"]
        });
        fs::write(kernel.join("kernel.json"), record.to_string()).unwrap();
        assert!(error(&lean).contains("Build the kernel with scripts/build_kernel.py"));
        record["sanitizer_flags"] = serde_json::json!(["-O3"]);
        record["sokonanoda"] = serde_json::json!({
            "repository": "repo", "revision": "abc", "rustc": "rustc 1.98.1"
        });
        let mut built = |commit: &str| {
            record["commit"] = serde_json::json!(commit);
            fs::write(kernel.join("kernel.json"), record.to_string()).unwrap();
        };
        built("beef");
        assert!(error(&lean).contains("was built from commit beef"));

        built("c0ffee");
        assert!(error(&lean).contains("missing"));
        let toolchains = Toolchains::open(&lean, Some(&other), &kernel).unwrap();
        assert_eq!(toolchains.lean.version, pinned);
        assert_eq!(toolchains.release.unwrap().commit, "beef");
    }
}

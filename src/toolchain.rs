//! The Lean releases and the instrumented kernel that a run uses.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{Result, canonical, process, sha256};

/// Embed the release pin so the binary can check Lean outside the source tree.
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

/// A Lean release, by the version and commit that its `lean` reports.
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

    fn check_version(&self) -> Result<()> {
        let pinned = PINNED_LEAN.trim();
        if pinned.strip_prefix("leanprover/lean4:v") != Some(self.version.as_str()) {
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

/// An instrumented build of a release's kernel.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Kernel {
    #[serde(skip)]
    directory: PathBuf,
    commit: String,
    clang: String,
    flags: Vec<String>,
}

impl Kernel {
    pub(crate) fn open(directory: &Path) -> Result<Self> {
        let record = directory.join("kernel.json");
        let bytes = fs::read(&record).map_err(|error| {
            format!(
                "{}: {error}. Build the kernel with scripts/build_kernel.py",
                record.display()
            )
        })?;
        Ok(Self {
            directory: canonical(directory)?,
            ..serde_json::from_slice(&bytes)?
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

/// The instrumented kernel must match the pinned Lean release's commit.
pub struct Toolchains {
    pub lean: Release,
    pub nightly: Option<Release>,
    pub kernel: Kernel,
}

impl Toolchains {
    pub fn open(lean: &Path, nightly: Option<&Path>, kernel: &Path) -> Result<Self> {
        let lean = Release::open(lean)?;
        lean.check_version()?;
        let kernel = Kernel::open(kernel)?;
        kernel.check_commit(&lean)?;
        Ok(Self {
            lean,
            kernel,
            nightly: nightly.map(Release::open).transpose()?,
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
    fn a_run_needs_the_pinned_release_and_a_kernel_built_from_it() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let pinned = PINNED_LEAN.trim().rsplit_once(":v").unwrap().1;
        let lean = release(root, "lean", pinned, "c0ffee");
        let newer = release(root, "newer", "99.0.0", "beef");
        let kernel = root.join("kernel");
        let error = |lean: &Path| {
            // A missing nightly must not mask a problem with the pinned build.
            let result = Toolchains::open(lean, Some(&root.join("missing")), &kernel);
            result.err().unwrap().to_string()
        };
        assert!(error(&newer).contains("lean-toolchain names"));
        assert!(error(&lean).contains("scripts/build_kernel.py"));

        fs::create_dir(&kernel).unwrap();
        let built = |commit: &str| {
            let record = serde_json::json!({"commit": commit, "clang": "18", "flags": ["-O3"]});
            fs::write(kernel.join("kernel.json"), record.to_string()).unwrap();
        };
        built("beef");
        assert!(error(&lean).contains("was built from commit beef"));

        built("c0ffee");
        assert!(error(&lean).contains("missing"));
        let toolchains = Toolchains::open(&lean, Some(&newer), &kernel).unwrap();
        assert_eq!(toolchains.lean.version, pinned);
        assert_eq!(toolchains.nightly.unwrap().commit, "beef");
    }
}

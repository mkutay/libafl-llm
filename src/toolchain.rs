//! The Lean releases and the instrumented kernel that a run uses.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{Result, canonical, process, sha256};

/// The release that the worker and the seeds are written for.
const PINNED: &str = include_str!("../lean-toolchain");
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

    pub fn program(&self, name: &str) -> PathBuf {
        self.directory.join("bin").join(name)
    }
}

/// An instrumented build of a release's kernel, described by the `kernel.json`
/// that `scripts/build_kernel.py` writes beside it.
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

    pub fn program(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }
}

/// The pinned release with its instrumented kernel, and a newer release if the
/// run compares their kernels.
pub struct Toolchain {
    pub lean: Release,
    pub nightly: Option<Release>,
    pub kernel: Kernel,
}

impl Toolchain {
    pub fn open(lean: &Path, nightly: Option<&Path>, kernel: &Path) -> Result<Self> {
        let this = Self {
            lean: Release::open(lean)?,
            nightly: nightly.map(Release::open).transpose()?,
            kernel: Kernel::open(kernel)?,
        };
        let Release {
            directory,
            version,
            commit,
        } = &this.lean;
        if PINNED.trim().strip_prefix("leanprover/lean4:v") != Some(version.as_str()) {
            return Err(format!(
                "{} is Lean {version}, but lean-toolchain names {}",
                directory.display(),
                PINNED.trim()
            )
            .into());
        }
        if this.kernel.commit != *commit {
            return Err(format!(
                "{} was built from commit {}, but Lean {version} is {commit}. \
                 Build it again with scripts/build_kernel.py",
                this.kernel.directory.display(),
                this.kernel.commit
            )
            .into());
        }
        Ok(this)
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
        let pinned = PINNED.trim().rsplit_once(":v").unwrap().1;
        let lean = release(root, "lean", pinned, "c0ffee");
        let newer = release(root, "newer", "99.0.0", "beef");
        let kernel = root.join("kernel");
        let error = |lean: &Path| {
            let result = Toolchain::open(lean, None, &kernel);
            result.err().unwrap().to_string()
        };
        assert!(error(&lean).contains("scripts/build_kernel.py"));

        fs::create_dir(&kernel).unwrap();
        let built = |commit: &str| {
            let record = serde_json::json!({"commit": commit, "clang": "18", "flags": ["-O3"]});
            fs::write(kernel.join("kernel.json"), record.to_string()).unwrap();
        };
        built("beef");
        assert!(error(&newer).contains("lean-toolchain names"));
        assert!(error(&lean).contains("was built from commit beef"));

        built("c0ffee");
        let toolchain = Toolchain::open(&lean, Some(&newer), &kernel).unwrap();
        assert_eq!(toolchain.lean.version, pinned);
        assert_eq!(toolchain.nightly.unwrap().commit, "beef");
    }
}

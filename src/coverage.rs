//! Region coverage of the official kernel.
//!
//! The official checker comes from a Lean build with `-DKERNEL_COVERAGE=ON`,
//! which compiles the C++ kernel with Clang source-based coverage. The
//! checker writes its profile when it exits, or as soon as the kernel rejects
//! a declaration, so printing the error is not counted. A stopped process
//! leaves no profile, or one from a rejection before it was stopped, which is
//! not counted as complete. A region is one code region of one function,
//! keyed by its file under `src/kernel/`, the function and its span. The sum
//! of the code regions' execution counts measures how much kernel work a run
//! did: it is deterministic, and it rises with extra checking that the
//! checker's time cannot resolve.

use std::{
    cell::OnceCell,
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{Result, canonical, checkers::Binary, process};

/// The checker's `LLVM_PROFILE_FILE`.
pub const PROFILE: &str = "official.profraw";
const INDEXED: &str = "official.profdata";
/// How long converting one profile may take.
const TOOL_TIMEOUT: Duration = Duration::from_secs(60);

/// A code region: kernel file, function, and start and end line and column.
pub type Region = (String, String, [u64; 4]);

/// The kernel regions that one checker run reached.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    /// Ascending indices into the region catalog, `regions.json`.
    pub regions: Vec<u32>,
    /// The sum of every kernel code region's execution count.
    pub executions: u64,
    /// Whether the checker exited by itself. Otherwise the counts are partial.
    pub complete: bool,
}

/// Whether a region only reports a rejection rather than checking anything:
/// it builds or catches a kernel exception, or it is in `lean_add_decl`,
/// which passes a declaration to the kernel and writes the profile when the
/// kernel rejects it.
pub fn reports(region: &Region) -> bool {
    region.0 == "kernel_exception.h"
        || region.1.contains("exception")
        || region.1 == "lean_add_decl"
}

/// The coverage tools and the instrumented kernel library.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tools {
    pub llvm_profdata: PathBuf,
    pub llvm_cov: PathBuf,
    pub llvm_profdata_sha256: String,
    pub llvm_cov_sha256: String,
    pub library: Binary,
}

/// Converts the official checker's profiles with `llvm-profdata` and `llvm-cov`.
pub struct Profiler {
    profdata: PathBuf,
    cov: PathBuf,
    library: PathBuf,
    catalog: OnceCell<Vec<Region>>,
}

impl Profiler {
    /// Uses the LLVM tools in `llvm` on the instrumented kernel `library`.
    pub fn new(llvm: &Path, library: &Path) -> Result<Self> {
        Ok(Self {
            profdata: canonical(&llvm.join("llvm-profdata"))?,
            cov: canonical(&llvm.join("llvm-cov"))?,
            library: canonical(library)?,
            catalog: OnceCell::new(),
        })
    }

    /// The tools and the kernel library, as a run records them.
    pub fn describe(&self) -> Result<Tools> {
        let profdata = Binary::of(&self.profdata)?;
        let cov = Binary::of(&self.cov)?;
        Ok(Tools {
            llvm_profdata: profdata.path,
            llvm_cov: cov.path,
            llvm_profdata_sha256: profdata.sha256,
            llvm_cov_sha256: cov.sha256,
            library: Binary::of(&self.library)?,
        })
    }

    /// The region catalog, which the first profile read determines.
    pub fn regions(&self) -> &[Region] {
        self.catalog.get().map_or(&[], Vec::as_slice)
    }

    /// Removes any profile left in `dir`, before a checker run.
    pub fn clear(&self, dir: &Path) -> Result<()> {
        match fs::remove_file(dir.join(PROFILE)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Reads and removes the profile that the checker left in `dir`. A run
    /// that exited by itself must have left one.
    pub fn read(&self, dir: &Path, complete: bool) -> Result<Option<Coverage>> {
        if !dir.join(PROFILE).exists() {
            if complete {
                return Err("the official checker wrote no coverage profile; \
                            it must come from a KERNEL_COVERAGE build"
                    .into());
            }
            return Ok(None);
        }
        tool(
            &self.profdata,
            &["merge", "-sparse", PROFILE, "-o", INDEXED],
            dir,
        )?;
        let library = self.library.to_str().ok_or("non-UTF-8 library path")?;
        let profile = format!("-instr-profile={INDEXED}");
        let export = tool(&self.cov, &["export", library, &profile], dir)?;
        fs::remove_file(dir.join(PROFILE))?;
        fs::remove_file(dir.join(INDEXED))?;

        let counts = decode(&export)?;
        // A region's position in the full sorted map is its ID, even at count zero.
        if let Some(catalog) = self.catalog.get()
            && counts.keys().ne(catalog)
        {
            return Err("the kernel's coverage map changed during the run".into());
        }
        let mut regions = Vec::new();
        let mut executions = 0u64;
        for (id, &count) in counts.values().enumerate() {
            if count > 0 {
                regions.push(u32::try_from(id)?);
                executions = executions.saturating_add(count);
            }
        }
        self.catalog.get_or_init(|| counts.into_keys().collect());
        Ok(Some(Coverage {
            regions,
            executions,
            complete,
        }))
    }
}

/// Runs an LLVM tool and returns its output. Any diagnostic, such as a
/// profile that does not match the library, is an error.
fn tool(program: &Path, args: &[&str], dir: &Path) -> Result<String> {
    let run = process::run(program, args, &[], dir, TOOL_TIMEOUT)?;
    if run.exit_code != Some(0) || !run.stderr.trim().is_empty() {
        let error = format!("{} {}: {}", program.display(), args[0], run.stderr.trim());
        return Err(error.into());
    }
    Ok(run.stdout)
}

#[derive(Deserialize)]
struct Export {
    data: Vec<Functions>,
}

#[derive(Deserialize)]
struct Functions {
    functions: Vec<Function>,
}

#[derive(Deserialize)]
struct Function {
    name: String,
    filenames: Vec<String>,
    regions: Vec<Vec<u64>>,
}

/// Execution counts for all kernel code regions, in catalog order.
fn decode(export: &str) -> Result<BTreeMap<Region, u64>> {
    let export: Export = serde_json::from_str(export)?;
    let mut counts = BTreeMap::new();
    for function in export.data.iter().flat_map(|data| &data.functions) {
        for region in &function.regions {
            let &[line, column, end_line, end_column, count, file, _, kind] = region.as_slice()
            else {
                return Err("unexpected llvm-cov region layout".into());
            };
            // Kind 0 is a code region; expansion, skipped and gap regions are not counted.
            if kind != 0 {
                continue;
            }
            let path = usize::try_from(file)
                .ok()
                .and_then(|file| function.filenames.get(file))
                .ok_or("llvm-cov region names no file")?;
            let (_, path) = path.rsplit_once("/kernel/").ok_or_else(|| {
                format!("{path} is outside the kernel; build Lean with KERNEL_COVERAGE")
            })?;
            let span = [line, column, end_line, end_column];
            let region = (path.to_owned(), function.name.clone(), span);
            let total = counts.entry(region).or_insert(0u64);
            *total = total.saturating_add(count);
        }
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use serde_json::json;

    use super::*;

    fn export(counts: [u64; 3]) -> String {
        json!({"data": [{"functions": [
            {"name": "f", "filenames": ["/src/kernel/expr.h", "/src/kernel/type_checker.cpp"],
             "regions": [[1, 1, 1, 9, counts[0], 1, 0, 0], [2, 1, 2, 9, counts[1], 0, 0, 0],
                         [3, 1, 3, 9, 7, 1, 0, 3]]},
            {"name": "g", "filenames": ["/src/kernel/type_checker.cpp"],
             "regions": [[1, 1, 1, 9, counts[2], 0, 0, 0]]},
        ]}]})
        .to_string()
    }

    #[test]
    fn exception_code_only_reports() {
        let region =
            |file: &str, function: &str| (file.to_owned(), function.to_owned(), [1, 1, 1, 9]);
        assert!(reports(&region(
            "kernel_exception.h",
            "_ZN4lean16kernel_exceptionC2ERKNS_11environmentE"
        )));
        assert!(reports(&region(
            "type_checker.cpp",
            "_ZN4lean23catch_kernel_exceptionsINS_11environmentEEEP11lean_objectRKNSt3__18functionIFT_vEEE"
        )));
        assert!(reports(&region("environment.cpp", "lean_add_decl")));
        assert!(!reports(&region(
            "type_checker.cpp",
            "_ZN4lean12type_checker9whnf_coreERKNS_4exprEbb"
        )));
    }

    #[test]
    fn only_kernel_code_regions_are_counted() {
        let counts = decode(&export([1, 0, 4])).unwrap();
        let region = |file: &str, function: &str, line| {
            (file.to_owned(), function.to_owned(), [line, 1, line, 9])
        };
        assert_eq!(
            counts,
            BTreeMap::from([
                (region("expr.h", "f", 2), 0),
                (region("type_checker.cpp", "f", 1), 1),
                (region("type_checker.cpp", "g", 1), 4),
            ])
        );
        let outside = export([1, 0, 4]).replace("/src/kernel/expr.h", "/src/runtime/object.h");
        assert!(decode(&outside).is_err(), "only kernel files are counted");
    }

    #[test]
    fn repeated_regions_share_one_id_and_contribute_all_executions() {
        let repeated = export([2, 0, 4]).replace(r#""g""#, r#""f""#);
        let counts = decode(&repeated).unwrap();
        assert_eq!(counts.into_values().collect::<Vec<_>>(), [0, 6]);
    }

    /// Stub tools: `llvm-profdata` copies the raw profile and `llvm-cov`
    /// prints it, so a raw profile is an export.
    fn profiler(root: &Path) -> Profiler {
        let llvm = root.join("llvm");
        fs::create_dir(&llvm).unwrap();
        for (tool, body) in [
            ("llvm-profdata", r#"cp "$3" "$5""#),
            ("llvm-cov", r#"cat "${3#-instr-profile=}""#),
        ] {
            let path = llvm.join(tool);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(root.join("library"), "").unwrap();
        Profiler::new(&llvm, &root.join("library")).unwrap()
    }

    #[test]
    fn tool_metadata_requires_both_llvm_hashes() {
        let root = tempfile::tempdir().unwrap();
        let tools = profiler(root.path()).describe().unwrap();
        let record = serde_json::to_value(tools).unwrap();
        serde_json::from_value::<Tools>(record.clone()).unwrap();
        for hash in ["llvm_profdata_sha256", "llvm_cov_sha256"] {
            let mut incomplete = record.clone();
            incomplete.as_object_mut().unwrap().remove(hash);
            assert!(serde_json::from_value::<Tools>(incomplete).is_err());
        }
    }

    #[test]
    fn changes_to_unreached_regions_invalidate_the_catalog() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let profiler = profiler(dir);
        let original = export([1, 0, 4]);
        fs::write(dir.join(PROFILE), &original).unwrap();
        profiler.read(dir, true).unwrap();

        let changed = original.replace("expr.h", "level.h");
        fs::write(dir.join(PROFILE), changed).unwrap();
        let error = profiler.read(dir, true).unwrap_err();
        assert!(error.to_string().contains("coverage map changed"));
    }

    #[test]
    fn profiles_become_indices_into_one_catalog() {
        let root = tempfile::tempdir().unwrap();
        let profiler = profiler(root.path());
        let dir = root.path();
        assert!(profiler.read(dir, false).unwrap().is_none());
        assert!(profiler.read(dir, true).is_err());

        fs::write(dir.join(PROFILE), export([1, 0, 4])).unwrap();
        let coverage = profiler.read(dir, true).unwrap().unwrap();
        assert_eq!(coverage.regions, [1, 2]);
        assert_eq!(coverage.executions, 5);
        assert!(!dir.join(PROFILE).exists() && !dir.join(INDEXED).exists());
        assert_eq!(profiler.regions().len(), 3);

        fs::write(dir.join(PROFILE), export([0, 3, 0])).unwrap();
        let partial = profiler.read(dir, false).unwrap().unwrap();
        assert_eq!((partial.regions, partial.complete), (vec![0], false));

        let other = json!({"data": [{"functions": []}]}).to_string();
        fs::write(dir.join(PROFILE), other).unwrap();
        assert!(profiler.read(dir, true).is_err());
    }
}

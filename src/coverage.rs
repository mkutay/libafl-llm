//! LLVM code regions in the official Lean kernel. The instrumented checker
//! writes its profile at exit or on rejection, before printing the error.
//! Even a stopped process may leave a profile, so completion is tracked separately.

use std::{
    cell::OnceCell,
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    Result, process,
    toolchain::{Binary, Kernel},
};

/// The checker's `LLVM_PROFILE_FILE`.
pub const PROFILE: &str = "official.profraw";
const INDEXED: &str = "official.profdata";
const TOOL_TIMEOUT: Duration = Duration::from_secs(60);

/// A code region: kernel file, function, and start and end line and column.
pub type Region = (String, String, [u64; 4]);

/// The kernel regions that one checker run reached.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    /// Ascending indices into the region catalog, `regions.json`.
    #[serde(with = "bitmap")]
    pub regions: Vec<u32>,
    /// The sum of every kernel code region's execution count.
    pub executions: u64,
    /// Whether the checker exited by itself. Otherwise the counts are partial.
    pub complete: bool,
}

/// Records a set of indices as a bitmap in hexadecimal, a tenth of the size of
/// their list. Index `i` is bit `i % 8` of byte `i / 8`.
mod bitmap {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(indices: &[u32], serializer: S) -> Result<S::Ok, S::Error> {
        let size = indices.last().map_or(0, |last| last / 8 + 1);
        let mut bytes = vec![0u8; size as usize];
        for index in indices {
            bytes[(index / 8) as usize] |= 1 << (index % 8);
        }
        let digits: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        serializer.serialize_str(&digits)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u32>, D::Error> {
        let digits = String::deserialize(deserializer)?;
        let mut indices = Vec::new();
        for (byte, pair) in (0u32..).zip(digits.as_bytes().chunks(2)) {
            let bits = std::str::from_utf8(pair)
                .ok()
                .filter(|pair| pair.len() == 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(|| D::Error::custom("a bitmap is not hexadecimal"))?;
            indices.extend(
                (0..8)
                    .filter(|bit| bits >> bit & 1 == 1)
                    .map(|bit| byte * 8 + bit),
            );
        }
        Ok(indices)
    }
}

/// Whether a region only builds or catches a kernel exception, which is not
/// checking.
pub fn reports(region: &Region) -> bool {
    region.0 == "kernel_exception.h" || region.1.contains("exception")
}

/// Converts the official checker's profiles, as a run records it.
#[derive(Serialize)]
pub struct Profiler {
    llvm_profdata: Binary,
    llvm_cov: Binary,
    kernel: Kernel,
    /// The instrumented checker, whose code maps counters to regions.
    #[serde(skip)]
    checker: PathBuf,
    #[serde(skip)]
    catalog: OnceCell<Vec<Region>>,
}

impl Profiler {
    /// Uses the checker and the LLVM tools of the instrumented `kernel`.
    pub fn new(kernel: &Kernel) -> Result<Self> {
        Ok(Self {
            llvm_profdata: Binary::of(&kernel.program("llvm-profdata"))?,
            llvm_cov: Binary::of(&kernel.program("llvm-cov"))?,
            checker: kernel.program("leanchecker"),
            kernel: kernel.clone(),
            catalog: OnceCell::new(),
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
                return Err("the official checker wrote no coverage profile".into());
            }
            return Ok(None);
        }
        let merge = ["merge", "-sparse", PROFILE, "-o", INDEXED];
        tool(&self.llvm_profdata.path, &merge, dir)?;
        let checker = self.checker.to_str().ok_or("non-UTF-8 checker path")?;
        let profile = format!("-instr-profile={INDEXED}");
        let export = tool(&self.llvm_cov.path, &["export", checker, &profile], dir)?;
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
/// profile that does not match the checker, is an error.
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
            let (_, path) = path
                .rsplit_once("/kernel/")
                .ok_or_else(|| format!("{path} is outside the kernel"))?;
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
    fn regions_are_recorded_as_a_bitmap() {
        for (regions, digits) in [(vec![], ""), (vec![0, 3, 7, 17], "890002")] {
            let coverage = Coverage {
                regions,
                executions: 9,
                complete: true,
            };
            let record = json!({"regions": digits, "executions": 9, "complete": true});
            assert_eq!(json!(coverage), record);
            assert_eq!(
                serde_json::from_value::<Coverage>(record).unwrap(),
                coverage
            );
        }
        for broken in ["8", "xx"] {
            let record = json!({"regions": broken, "executions": 9, "complete": true});
            assert!(
                serde_json::from_value::<Coverage>(record).is_err(),
                "{broken}"
            );
        }
    }

    #[test]
    fn exception_code_only_reports() {
        let region =
            |file: &str, function: &str| (file.to_owned(), function.to_owned(), [1, 1, 1, 9]);
        assert!(reports(&region("kernel_exception.h", "what")));
        assert!(reports(&region(
            "type_checker.cpp",
            "catch_kernel_exceptions"
        )));
        assert!(!reports(&region("type_checker.cpp", "whnf_core")));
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
        let kernel = root.join("kernel");
        fs::create_dir(&kernel).unwrap();
        for (tool, body) in [
            ("llvm-profdata", r#"cp "$3" "$5""#),
            ("llvm-cov", r#"cat "${3#-instr-profile=}""#),
        ] {
            let path = kernel.join(tool);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let record = json!({"commit": "c0ffee", "clang": "18", "flags": []});
        fs::write(kernel.join("kernel.json"), record.to_string()).unwrap();
        Profiler::new(&Kernel::open(&kernel).unwrap()).unwrap()
    }

    #[test]
    fn the_entire_catalog_must_match_even_for_unreached_regions() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let profiler = profiler(dir);
        let original = export([1, 0, 4]);
        fs::write(dir.join(PROFILE), &original).unwrap();
        profiler.read(dir, true).unwrap();

        let empty = json!({"data": [{"functions": []}]}).to_string();
        for changed in [original.replace("expr.h", "level.h"), empty] {
            fs::write(dir.join(PROFILE), changed).unwrap();
            let error = profiler.read(dir, true).unwrap_err();
            assert!(error.to_string().contains("coverage map changed"));
        }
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
    }
}

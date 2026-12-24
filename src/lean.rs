//! The persistent Lean frontend owns the expressions and their scopes.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::{Result, canonical, process, seed::Source, sha256, toolchain::Binary};

const SOURCE: &str = include_str!("Bridge.lean");
const MAIN: &str = "import Bridge\ndef main : IO Unit := Bridge.run\n";
/// The worker's stack in KB. The deepest seed terms overflow 192 MB.
const STACK: &str = "524288";

/// A path from a declaration's type or value to one occurrence.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Site {
    pub declaration: String,
    pub root: Root,
    pub path: Vec<String>,
    pub depth: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Root {
    Type,
    Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Prepared {
    pub site: Site,
    pub original: String,
    pub universes: Vec<String>,
    pub locals: Vec<String>,
    pub context: String,
}

#[derive(Clone, Serialize)]
struct Edit {
    parent: String,
    site: Site,
    reply: String,
}

/// Enough information to restore a retained parent after the worker dies.
#[derive(Clone, Serialize)]
#[serde(rename_all = "lowercase")]
enum Recipe {
    Source(Source),
    Edit(Edit),
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Query<'a> {
    Inspect(()),
    Remember(&'a str),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    Exported(()),
    Remembered(()),
    Sites(Sites),
    Invalid(String),
    OutOfScope(String),
    Unchanged(()),
    Error(String),
}

#[derive(Deserialize)]
pub(crate) struct Sites {
    pub(crate) targets: usize,
    pub(crate) sites: usize,
    pub(crate) eligible: Vec<Vec<Prepared>>,
}

pub struct Export {
    pub bytes: Vec<u8>,
    pub sha256: String,
}

pub(crate) enum Edited {
    Export(Vec<u8>),
    Invalid(String),
    OutOfScope(String),
    Unchanged,
}

struct Worker {
    child: Child,
    requests: Sender<Vec<u8>>,
    replies: Receiver<io::Result<String>>,
}

impl Worker {
    fn start(lean: &Path, env: &[(&str, &str)], dir: &Path) -> Result<Self> {
        let mut child = Command::new(lean)
            .args(["-s", STACK, "--run", "Main.lean"])
            .env_clear()
            .envs(env.iter().copied())
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut input = child.stdin.take().expect("piped stdin");
        let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
        let (requests, inbox) = mpsc::channel::<Vec<u8>>();
        let (outbox, replies) = mpsc::channel();
        // Both writing a large request and reading the answer must be covered
        // by the deadline. Only one request is outstanding at a time.
        thread::spawn(move || {
            for bytes in inbox {
                let result = (|| {
                    input.write_all(&bytes)?;
                    let mut line = String::new();
                    if output.read_line(&mut line)? == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Lean worker exited",
                        ));
                    }
                    Ok(line)
                })();
                let failed = result.is_err();
                if outbox.send(result).is_err() || failed {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            requests,
            replies,
        })
    }

    fn exchange(&self, query: impl Serialize, timeout: Duration) -> Result<Answer> {
        let mut bytes = serde_json::to_vec(&query)?;
        bytes.push(b'\n');
        self.requests
            .send(bytes)
            .map_err(|_| "Lean worker disconnected")?;
        let line = self
            .replies
            .recv_timeout(timeout)
            .map_err(|e| format!("Lean worker: {e}"))??;
        Ok(serde_json::from_str(&line)?)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Frontend {
    worker: Option<Worker>,
    recipes: HashMap<String, Recipe>,
    loaded: HashSet<String>,
    pending: Option<Recipe>,
    release: PathBuf,
    dir: TempDir,
    timeout: Duration,
}

impl Frontend {
    /// Compiles the worker with the Lean release in `release`.
    pub fn new(release: &Path, timeout: Duration) -> Result<Self> {
        let this = Self {
            worker: None,
            recipes: HashMap::new(),
            loaded: HashSet::new(),
            pending: None,
            release: canonical(release)?,
            dir: tempfile::tempdir()?,
            timeout,
        };
        fs::write(this.dir.path().join("Bridge.lean"), SOURCE)?;
        fs::write(this.dir.path().join("Main.lean"), MAIN)?;
        let run = process::run(
            &this.lean(),
            &["-o", "Bridge.olean", "Bridge.lean"],
            &this.env()?,
            this.dir.path(),
            timeout,
        )?;
        if run.exit_code != Some(0) {
            return Err(format!(
                "Lean frontend {:?} ({:?}): {}{}",
                run.outcome, run.exit_code, run.stdout, run.stderr
            )
            .into());
        }
        Ok(this)
    }

    pub(crate) fn describe(&self) -> Result<serde_json::Value> {
        Ok(serde_json::json!({
            "binary": Binary::of(&self.lean())?,
            "env": BTreeMap::from(self.env()?),
            "source_sha256": sha256(SOURCE.as_bytes()),
            "timeout_ms": self.timeout.as_millis(),
        }))
    }

    fn lean(&self) -> PathBuf {
        self.release.join("bin/lean")
    }

    /// Where Lean finds its own modules and the compiled worker.
    fn env(&self) -> Result<[(&str, &str); 2]> {
        let release = self.release.to_str().ok_or("non-UTF-8 path to Lean")?;
        Ok([("LEAN_SYSROOT", release), ("LEAN_PATH", ".")])
    }

    fn query(&mut self, query: impl Serialize) -> Result<Answer> {
        if self.worker.is_none() {
            self.worker = Some(Worker::start(&self.lean(), &self.env()?, self.dir.path())?);
        }
        match self.worker.as_ref().unwrap().exchange(query, self.timeout) {
            Ok(Answer::Error(error)) => Err(error.into()),
            Ok(answer) => Ok(answer),
            Err(e) => {
                self.worker = None;
                self.loaded.clear();
                self.pending = None;
                Err(e)
            }
        }
    }

    fn produce(&mut self, recipe: Recipe) -> Result<Edited> {
        self.pending = None;
        let path = self.dir.path().join("input.ndjson");
        fs::write(&path, [])?;
        match self.query(&recipe)? {
            Answer::Exported(()) => {
                let bytes = fs::read(path)?;
                if bytes.is_empty() {
                    return Err("Lean returned an empty export".into());
                }
                self.pending = Some(recipe);
                Ok(Edited::Export(bytes))
            }
            Answer::Invalid(error) => Ok(Edited::Invalid(error)),
            Answer::OutOfScope(error) => Ok(Edited::OutOfScope(error)),
            Answer::Unchanged(()) => Ok(Edited::Unchanged),
            _ => Err("expected Lean export".into()),
        }
    }

    pub fn export(&mut self, source: &Source) -> Result<Export> {
        match self.produce(Recipe::Source(source.clone())) {
            Ok(Edited::Export(bytes)) => Ok(Export {
                sha256: sha256(&bytes),
                bytes,
            }),
            Err(error) => Err(format!("{}.lean: {error}", source.name).into()),
            Ok(_) => Err(format!("{}.lean: expected a source export", source.name).into()),
        }
    }

    pub(crate) fn inspect(&mut self) -> Result<Sites> {
        let Answer::Sites(sites) = self.query(Query::Inspect(()))? else {
            return Err("expected Lean sites".into());
        };
        Ok(sites)
    }

    pub(crate) fn remember(&mut self, hash: &str) -> Result<()> {
        let recipe = self.pending.take().ok_or("no pending Lean export")?;
        let Answer::Remembered(()) = self.query(Query::Remember(hash))? else {
            return Err("expected Lean to retain the export".into());
        };
        self.recipes.insert(hash.to_owned(), recipe);
        self.loaded.insert(hash.to_owned());
        Ok(())
    }

    fn restore(&mut self, hash: &str) -> Result<()> {
        let mut missing = Vec::new();
        let mut parent = hash;
        while !self.loaded.contains(parent) {
            missing.push(parent.to_owned());
            match self.recipes.get(parent).ok_or("unknown Lean parent")? {
                Recipe::Source(_) => break,
                Recipe::Edit(edit) => parent = &edit.parent,
            }
        }
        for id in missing.into_iter().rev() {
            let Edited::Export(bytes) = self.produce(self.recipes[&id].clone())? else {
                return Err(format!("could not restore Lean parent {id}").into());
            };
            if sha256(&bytes) != id {
                return Err(format!("restored Lean parent {id} differs from the original").into());
            }
            self.remember(&id)?;
        }
        Ok(())
    }

    pub(crate) fn edit(&mut self, parent: &str, site: &Site, reply: &str) -> Result<Edited> {
        self.restore(parent)?;
        self.produce(Recipe::Edit(Edit {
            parent: parent.to_owned(),
            site: site.clone(),
            reply: reply.to_owned(),
        }))
    }
}

/// The targets and sites in groups of sites, one group per target.
#[derive(Clone, Copy, Default)]
pub(crate) struct Counts {
    pub(crate) targets: usize,
    pub(crate) sites: usize,
}

impl Counts {
    pub(crate) fn of<T>(groups: &[Vec<T>]) -> Self {
        Self {
            targets: groups.len(),
            sites: groups.iter().map(Vec::len).sum(),
        }
    }
}

/// Prepare each parent once, before admitting it to the scheduler.
pub(crate) struct Parents {
    pub(crate) frontend: Frontend,
    pub(crate) entries: HashMap<String, Vec<Vec<Prepared>>>,
}

impl Parents {
    pub(crate) fn admit(&mut self, hash: &str, eligible: Vec<Vec<Prepared>>) -> Result<Counts> {
        let counts = Counts::of(&eligible);
        if counts.sites > 0 {
            self.frontend.remember(hash)?;
            self.entries.insert(hash.to_owned(), eligible);
        }
        Ok(counts)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// A release whose `bin/lean` is the script `body`.
    fn release(body: &str) -> TempDir {
        let release = tempfile::tempdir().unwrap();
        let lean = release.path().join("bin/lean");
        fs::create_dir(release.path().join("bin")).unwrap();
        fs::write(&lean, body).unwrap();
        fs::set_permissions(&lean, fs::Permissions::from_mode(0o700)).unwrap();
        release
    }

    #[test]
    fn timed_out_worker_is_reaped_before_another_query() {
        let release = release(
            r#"#!/bin/sh
if [ "$1" = -o ]; then exit 0; fi
read -r request
if [ ! -f started ]; then
    touch started
    exec sleep 10
fi
echo '{"sites":{"targets":0,"sites":0,"eligible":[]}}'
"#,
        );
        let mut frontend = Frontend::new(release.path(), Duration::from_secs(3)).unwrap();
        frontend.timeout = Duration::from_millis(500);
        let err = frontend.query(Query::Inspect(())).err().unwrap();
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(frontend.worker.is_none());
        frontend.timeout = Duration::from_secs(3);
        assert!(
            matches!(frontend.query(Query::Inspect(())).unwrap(), Answer::Sites(s) if s.eligible.is_empty())
        );
    }

    /// Exports are the source text followed by each reply. The reply `crash`
    /// ends the worker, and a `salt` file changes later source exports.
    const REPLAYING: &str = r#"#!/usr/bin/env python3
import json, sys
from pathlib import Path
if sys.argv[1] == "-o":
    sys.exit(0)
log = Path("requests").open("a")
print("start", file=log, flush=True)
current, retained = None, {}
for line in sys.stdin:
    (operation, argument), = json.loads(line).items()
    print(operation, argument.get("reply", "") if operation == "edit" else "", file=log, flush=True)
    if operation == "source":
        salt = Path("salt")
        current = argument["text"] + (salt.read_text() if salt.exists() else "")
    elif operation == "edit":
        if argument["reply"] == "crash":
            sys.exit(1)
        current = retained[argument["parent"]] + " " + argument["reply"]
    if operation == "remember":
        retained[argument] = current
        print(json.dumps({"remembered": None}), flush=True)
    else:
        Path("input.ndjson").write_text(current)
        print(json.dumps({"exported": None}), flush=True)
"#;

    fn exported(edited: Edited) -> Vec<u8> {
        let Edited::Export(bytes) = edited else {
            panic!("expected an export");
        };
        bytes
    }

    #[test]
    fn a_restarted_worker_replays_and_verifies_the_parents_of_an_edit() {
        let release = release(REPLAYING);
        let mut frontend = Frontend::new(release.path(), Duration::from_secs(5)).unwrap();
        let source = Source {
            name: "a".into(),
            text: "def a := 1".into(),
            sha256: String::new(),
        };
        let seed = frontend.export(&source).unwrap().sha256;
        frontend.remember(&seed).unwrap();
        let site = Site {
            declaration: "a".into(),
            root: Root::Value,
            path: vec![],
            depth: 0,
        };
        let child = sha256(&exported(frontend.edit(&seed, &site, "b").unwrap()));
        frontend.remember(&child).unwrap();
        assert!(frontend.edit(&child, &site, "crash").is_err());
        let grandchild = exported(frontend.edit(&child, &site, "c").unwrap());
        assert_eq!(grandchild, b"def a := 1 b c");
        let requests = fs::read_to_string(frontend.dir.path().join("requests")).unwrap();
        let replay = "start\nsource \nremember \nedit b\nremember \n";
        assert_eq!(requests, format!("{replay}edit crash\n{replay}edit c\n"));

        // A parent that no longer reproduces its bytes is an error.
        assert!(frontend.edit(&child, &site, "crash").is_err());
        fs::write(frontend.dir.path().join("salt"), "!").unwrap();
        let error = frontend.edit(&child, &site, "c").err().unwrap();
        assert!(
            error.to_string().contains("differs from the original"),
            "{error}"
        );
    }
}

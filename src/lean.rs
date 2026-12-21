//! One Lean process per campaign. Trusted source files and term requests
//! use a line-delimited JSON protocol. Large exports stay in a private directory.

use std::{
    collections::HashSet,
    fs,
    io::{self, BufRead, BufReader, Write},
    ops::Range,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::{
    Result, canonical,
    checkers::Binary,
    export::{Graph, OutOfScope},
    process,
    seed::Source,
    sha256,
    term::{Binder, BinderInfo, Let, Level, Name, Term},
    typing::Site,
};

const SOURCE: &str = include_str!("Bridge.lean");
const MAIN: &str = "import Bridge\ndef main : IO Unit := Bridge.run\n";

/// Both arms sample from the same list. Only typed receives `context`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Prepared {
    pub site: Site,
    pub original: String,
    /// The declaration's universe parameters, in scope at every site.
    pub universes: Vec<String>,
    pub context: String,
}

#[derive(Serialize)]
struct Request<'a> {
    target: u64,
    binders: Vec<u64>,
    original: u64,
    expected: u64,
    dependencies: Vec<u64>,
    reply: Option<&'a str>,
}

/// Each target contributes at most 128 sites. Pack whole targets into each call.
fn batches(sizes: impl IntoIterator<Item = usize>) -> Vec<Range<usize>> {
    const LIMIT: usize = 512;
    let mut batches = Vec::new();
    let mut batch = 0..0;
    for size in sizes {
        assert!(size <= LIMIT);
        if batch.len() + size > LIMIT {
            let end = batch.end;
            batches.push(batch);
            batch = end..end;
        }
        batch.end += size;
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

fn location(graph: &Graph, site: &Site) -> Result<(Vec<u64>, u64)> {
    let mut binders = Vec::new();
    let row = graph.follow(&site.path, |id, _| binders.push(id))?;
    if binders.len() != site.depth as usize {
        return Err("invalid site depth".into());
    }
    Ok((binders, row))
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Response {
    Error {
        error: String,
    },
    Parsed {
        term: Vec<Node>,
        original: Option<String>,
        context: Option<String>,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Query<'a> {
    Source(&'a Source),
    Sites(&'a [Request<'a>]),
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Answer {
    Roots(HashSet<Name>),
    Results(Vec<Response>),
    Error(String),
}

/// The export includes dependencies. Only roots belong to the source file.
pub struct Export {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub roots: HashSet<Name>,
}

struct Worker {
    child: Child,
    requests: Sender<Vec<u8>>,
    replies: Receiver<io::Result<String>>,
}

impl Worker {
    fn start(lean: &Path, env: &[(&str, &str)], dir: &Path) -> Result<Self> {
        let mut child = Command::new(lean)
            .args(["-s", "131072", "--run", "Main.lean"])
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

    fn exchange(&self, query: Query<'_>, timeout: Duration) -> Result<Answer> {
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
    lean: PathBuf,
    dir: TempDir,
    timeout: Duration,
}

impl Frontend {
    pub fn new(lean: &Path, timeout: Duration) -> Result<Self> {
        let this = Self {
            worker: None,
            lean: canonical(lean)?,
            dir: tempfile::tempdir()?,
            timeout,
        };
        fs::write(this.dir.path().join("Bridge.lean"), SOURCE)?;
        fs::write(this.dir.path().join("Main.lean"), MAIN)?;
        let run = process::run(
            &this.lean,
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
            "binary": Binary::of(&self.lean)?,
            "source_sha256": sha256(SOURCE.as_bytes()),
            "timeout_ms": self.timeout.as_millis(),
        }))
    }

    fn env(&self) -> Result<[(&str, &str); 3]> {
        let root = self
            .lean
            .parent()
            .and_then(Path::parent)
            .and_then(Path::to_str)
            .ok_or("expected a UTF-8 path to bin/lean")?;
        Ok([
            ("LEAN_SYSROOT", root),
            ("LEAN_PATH", "."),
            ("LLVM_PROFILE_FILE", "/dev/null"),
        ])
    }

    fn query(&mut self, query: Query<'_>) -> Result<Answer> {
        if self.worker.is_none() {
            self.worker = Some(Worker::start(&self.lean, &self.env()?, self.dir.path())?);
        }
        match self.worker.as_ref().unwrap().exchange(query, self.timeout) {
            Ok(Answer::Error(error)) => Err(error.into()),
            Ok(answer) => Ok(answer),
            Err(e) => {
                // Discard the stream on any transport error, including timeout.
                // Never interpret a late response as the next request's result.
                self.worker = None;
                Err(e)
            }
        }
    }

    pub fn export(&mut self, source: &Source) -> Result<Export> {
        let path = self.dir.path().join("seed.ndjson");
        fs::write(&path, [])?;
        let Answer::Roots(roots) = self
            .query(Query::Source(source))
            .map_err(|e| format!("{}.lean: {e}", source.name))?
        else {
            return Err("expected Lean source declarations".into());
        };
        let bytes = fs::read(path)?;
        if bytes.is_empty() || roots.is_empty() {
            return Err(format!("{}.lean: empty export", source.name).into());
        }
        Ok(Export {
            sha256: sha256(&bytes),
            bytes,
            roots,
        })
    }

    fn call(&mut self, parent: &[u8], requests: &[Request<'_>]) -> Result<Vec<Response>> {
        fs::write(self.dir.path().join("parent.ndjson"), parent)?;
        let Answer::Results(responses) = self.query(Query::Sites(requests))? else {
            return Err("expected Lean site results".into());
        };
        if requests.len() != responses.len() {
            return Err("Lean frontend returned the wrong number of results".into());
        }
        Ok(responses)
    }

    /// Print and read back the sites, keeping faithful sites grouped by declaration.
    pub(crate) fn prepare(
        &mut self,
        mut graph: Graph,
        targets: Vec<Vec<Site>>,
    ) -> Result<Vec<Vec<Prepared>>> {
        let targets: Vec<_> = targets.into_iter().filter(|s| !s.is_empty()).collect();
        let mut requests = Vec::new();
        for sites in &targets {
            graph.select(&sites[0].declaration)?;
            for site in sites {
                let (binders, original) = location(&graph, site)?;
                let expected = graph.insert(&site.ty, site.depth.into())?;
                let dependencies = graph
                    .used_constants(&[original, expected], 160)?
                    .into_iter()
                    .filter(|id| graph.constant_named(*id).is_some())
                    .take(12)
                    .collect();
                requests.push(Request {
                    target: graph.target_id(),
                    binders,
                    original,
                    expected,
                    dependencies,
                    reply: None,
                });
            }
        }
        let parent = graph.with_added_rows();
        let mut responses = Vec::with_capacity(requests.len());
        for batch in batches(targets.iter().map(Vec::len)) {
            responses.extend(self.call(&parent, &requests[batch])?);
        }
        let mut results = requests.into_iter().zip(responses);
        let mut prepared = Vec::new();
        for sites in targets {
            graph.select(&sites[0].declaration)?;
            let universes: Vec<String> =
                graph.universes().iter().map(ToString::to_string).collect();
            let mut faithful = Vec::new();
            for (site, (req, response)) in sites.into_iter().zip(&mut results) {
                let Response::Parsed {
                    term,
                    original,
                    context,
                } = response
                else {
                    continue;
                };
                let recovered = match graph.insert(&decode(term)?, site.depth.into()) {
                    Ok(id) => id,
                    Err(error) if error.is::<OutOfScope>() => continue,
                    Err(error) => return Err(error),
                };
                if graph.alpha_equal(req.original, recovered)? {
                    faithful.push(Prepared {
                        site,
                        original: original.ok_or("missing original term")?,
                        universes: universes.clone(),
                        context: context.ok_or("missing typed context")?,
                    });
                }
            }
            if !faithful.is_empty() {
                prepared.push(faithful);
            }
        }
        Ok(prepared)
    }

    /// Read one term in the original scope. No expected type or equality
    /// check here: acceptance is measured on the mutated export.
    pub fn read(&mut self, parent: &[u8], site: &Site, text: &str) -> Result<Term> {
        self.read_for_edit(parent, site, text).map(|(_, term)| term)
    }

    /// Keep the graph that supplied the binders for the subsequent edit.
    pub(crate) fn read_for_edit(
        &mut self,
        parent: &[u8],
        site: &Site,
        text: &str,
    ) -> Result<(Graph, Term)> {
        let mut graph = Graph::parse(parent)?;
        graph.select(&site.declaration)?;
        let (binders, original) = location(&graph, site)?;
        let request = Request {
            target: graph.target_id(),
            binders,
            original,
            expected: original,
            dependencies: vec![],
            reply: Some(text),
        };
        match self.call(parent, &[request])?.remove(0) {
            Response::Parsed { term, .. } => Ok((graph, decode(term)?)),
            Response::Error { error } if scope_error(&error, text) => Err(OutOfScope(error).into()),
            Response::Error { error } => Err(Invalid(error).into()),
        }
    }
}

/// An unknown name is out of scope, including one a literal needs. A missing
/// coercion class that the reply did not write, such as `CoeFun` for an
/// applied non-function, means that the reply is ill-typed instead.
fn scope_error(message: &str, reply: &str) -> bool {
    let text = message.to_ascii_lowercase();
    let unknown = [
        "unknown identifier",
        "unknown constant",
        "unknown universe",
        "out of scope",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix));
    let name = message
        .lines()
        .next()
        .and_then(|line| line.split('`').skip(1).find(|part| !part.is_empty()));
    unknown && !name.is_some_and(|name| name.starts_with("Coe") && !reply.contains(name))
}

/// A reply that did not elaborate to a supported expression.
#[derive(Debug)]
pub struct Invalid(pub String);

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Invalid {}

// Both stacks are local to one reply. There is no instruction for referring
// to an export row or for sharing subtrees across scope boundaries.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Node {
    Zero,
    Succ,
    Max,
    IMax,
    Param(Name),
    Bvar(u64),
    Sort,
    Const(Name, usize),
    App,
    Lam(BinderInfo),
    Pi(BinderInfo),
    Let(bool),
    Nat(String),
    Str(String),
    Proj(Name, u64),
}

fn pop<T>(stack: &mut Vec<T>) -> Result<T> {
    stack
        .pop()
        .ok_or_else(|| "incomplete Lean expression".into())
}

fn decode(nodes: Vec<Node>) -> Result<Term> {
    let mut terms = Vec::new();
    let mut levels = Vec::new();
    for node in nodes {
        let term = match node {
            Node::Zero => {
                levels.push(Level::Zero);
                continue;
            }
            Node::Param(n) => {
                levels.push(Level::Param(n));
                continue;
            }
            Node::Succ => {
                let u = pop(&mut levels)?;
                levels.push(u.succ());
                continue;
            }
            Node::Max | Node::IMax => {
                let b = Box::new(pop(&mut levels)?);
                let a = Box::new(pop(&mut levels)?);
                levels.push(if matches!(node, Node::Max) {
                    Level::Max(a, b)
                } else {
                    Level::IMax(a, b)
                });
                continue;
            }
            Node::Bvar(i) => Term::Bvar(i),
            Node::Sort => Term::Sort(pop(&mut levels)?),
            Node::Const(n, k) => {
                let at = levels
                    .len()
                    .checked_sub(k)
                    .ok_or("missing universe levels")?;
                Term::Const(n, levels.split_off(at))
            }
            Node::App => {
                let a = pop(&mut terms)?;
                Term::app(pop(&mut terms)?, a)
            }
            Node::Lam(info) | Node::Pi(info) => {
                let binder = Binder {
                    name: Name::default(),
                    info,
                    body: Box::new(pop(&mut terms)?),
                    ty: Box::new(pop(&mut terms)?),
                };
                if matches!(node, Node::Lam(_)) {
                    Term::Lam(binder)
                } else {
                    Term::Pi(binder)
                }
            }
            Node::Let(nondep) => Term::Let(Let {
                name: Name::default(),
                nondep,
                body: Box::new(pop(&mut terms)?),
                value: Box::new(pop(&mut terms)?),
                ty: Box::new(pop(&mut terms)?),
            }),
            Node::Nat(n) => Term::Nat(n),
            Node::Str(s) => Term::Str(s),
            Node::Proj(n, i) => Term::Proj(n, i, Box::new(pop(&mut terms)?)),
        };
        terms.push(term);
    }
    if !levels.is_empty() || terms.len() != 1 {
        return Err("invalid Lean expression".into());
    }
    pop(&mut terms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::{Step, tests::identity};

    #[test]
    fn timed_out_worker_is_reaped_before_another_query() {
        use std::os::unix::fs::PermissionsExt;
        let tools = tempfile::tempdir().unwrap();
        let lean = tools.path().join("lean");
        fs::write(
            &lean,
            r#"#!/bin/sh
if [ "$1" = -o ]; then exit 0; fi
read -r request
if [ ! -f started ]; then
    touch started
    exec sleep 10
fi
echo '{"results":[]}'
"#,
        )
        .unwrap();
        fs::set_permissions(&lean, fs::Permissions::from_mode(0o700)).unwrap();
        let mut frontend = Frontend::new(&lean, Duration::from_secs(3)).unwrap();
        frontend.timeout = Duration::from_millis(500);
        let err = frontend.query(Query::Sites(&[])).err().unwrap();
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(frontend.worker.is_none());
        frontend.timeout = Duration::from_secs(3);
        assert!(
            matches!(frontend.query(Query::Sites(&[])).unwrap(), Answer::Results(r) if r.is_empty())
        );
    }

    #[test]
    fn requests_fill_batches_without_splitting_a_target() {
        assert_eq!(batches([128; 9]), [0..512, 512..1024, 1024..1152]);
        assert_eq!(batches([128, 127, 128, 120, 10, 128]), [0..503, 503..641]);
        assert!(batches([]).is_empty());
    }

    #[test]
    fn unknown_names_are_out_of_scope_unless_lean_inserted_a_coercion() {
        for (message, reply) in [
            ("Unknown constant `Nat`", "@Quot.mk.{u} (nat_lit 0)"),
            ("unknown universe level ``u`", "@Bool.true.{u}"),
            (
                "Unknown identifier `«Prop».impredicative.elim`",
                "@Prop.impredicative.elim",
            ),
            ("Unknown constant `CoeFun.coe`", "@CoeFun.coe x1"),
            ("out of scope", "x1"),
        ] {
            assert!(scope_error(message, reply), "{message}");
        }
        for (message, reply) in [
            ("Unknown constant `CoeFun`", "x1 x2"),
            ("Unknown constant `CoeSort`", "fun (y : x1) => y"),
            ("Application type mismatch: The argument", "x1 x1"),
        ] {
            assert!(!scope_error(message, reply), "{message}");
        }
    }

    #[test]
    fn a_path_supplies_only_binders_around_the_selected_child() {
        let graph = identity();
        let site = Site {
            declaration: Name::default(),
            path: vec![Step::LamBody, Step::LamType],
            depth: 1,
            ty: Term::Row(0),
        };
        assert_eq!(location(&graph, &site).unwrap(), (vec![6], 1));
        assert!(location(&graph, &Site { depth: 2, ..site }).is_err());
    }

    #[test]
    fn decode_eta_expansion_orders_universes_and_binders() {
        let input = r#"[{"param":[{"Str":"u"}]},{"param":[{"Str":"v"}]},
        {"const":[[{"Str":"PSigma"}],2]},{"bvar":1},"app",
        {"bvar":1},{"bvar":1},{"bvar":0},"app",{"lam":"default"},"app"]"#;
        let levels = ["u", "v"].map(|n| Level::Param(Name::new(&[n])));
        let head = Term::Const(Name::new(&["PSigma"]), levels.into());
        let lambda = Term::Lam(Binder {
            name: Name::default(),
            info: BinderInfo::Default,
            ty: Box::new(Term::Bvar(1)),
            body: Box::new(Term::app(Term::Bvar(1), Term::Bvar(0))),
        });
        assert_eq!(
            decode(serde_json::from_str(input).unwrap()).unwrap(),
            Term::app(Term::app(head, Term::Bvar(1)), lambda)
        );
    }

    #[test]
    fn decode_keeps_let_order_flags_and_unreduced_levels() {
        use Node::*;
        let t = decode(vec![
            Zero,
            Succ,
            Zero,
            IMax,
            Sort,
            Nat("42".into()),
            Bvar(0),
            Let(true),
        ])
        .unwrap();
        let Term::Let(l) = t else {
            panic!("expected let")
        };
        assert!(l.nondep);
        assert_eq!(
            *l.ty,
            Term::Sort(Level::IMax(Box::new(Level::one()), Box::new(Level::Zero)))
        );
        assert_eq!(*l.value, Term::Nat("42".into()));
        assert_eq!(*l.body, Term::Bvar(0));
    }

    #[test]
    fn decode_rejects_missing_or_extra_children_and_row_references() {
        use Node::*;
        for nodes in [
            vec![],
            vec![Zero, Bvar(0)],
            vec![App],
            vec![Bvar(1), Bvar(2)],
            vec![Zero, Const(Name::new(&["PSigma"]), 2)],
        ] {
            assert!(decode(nodes).is_err());
        }
        assert!(serde_json::from_str::<Node>("1").is_err());
    }

    #[test]
    fn long_application_spines_do_not_nest_the_wire_format() {
        let mut nodes = vec![Node::Bvar(0)];
        for _ in 0..200 {
            nodes.extend([Node::Bvar(1), Node::App]);
        }
        let t = decode(nodes).unwrap();
        let mut f = &t;
        for _ in 0..200 {
            let Term::App(fun, arg) = f else {
                panic!("missing application")
            };
            assert_eq!(**arg, Term::Bvar(1));
            f = fun;
        }
        assert_eq!(*f, Term::Bvar(0));
    }
}

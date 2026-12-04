//! Finds typed positions in the last declaration's value. An annotation or a
//! visible function domain supplies an expected type. Otherwise a subterm
//! can supply its own type by syntax-directed inference on the checked parent.
//! This walk does not reduce definitions or decide definitional equality.

use serde_json::Value;

use super::{Graph, Site, id_of};
use crate::{
    Result,
    term::{Binder, BinderInfo, Let, Level, Name, Part, Substitution, Term, TypeBudget},
};

/// Limits on a pre-order walk. A shared row is visited separately at each
/// occurrence, with the binders in scope along that path.
const MAX_SITES: usize = 128;
const MAX_VISITS: usize = 2048;
const MAX_BINDERS: usize = 64;
const MAX_PATH: usize = 256;

impl Graph {
    /// The typed sites in the last declaration's value, the value itself first.
    pub fn sites(&self) -> Result<Vec<Site>> {
        let mut walk = Walk {
            graph: self,
            path: Vec::new(),
            binders: Vec::new(),
            sites: Vec::new(),
            visits: 0,
        };
        let ty = self.field("type")?;
        self.expr(ty)?;
        walk.visit(self.field("value")?, Some(Term::Row(ty)))?;
        Ok(walk.sites)
    }

    /// Expression `id` as a term, if it is small enough to copy.
    pub(crate) fn term(&self, id: u64) -> Option<Term> {
        self.decode(id, &mut TypeBudget::large())
    }

    /// The inductive type `name` at these universe levels, if its constructor
    /// rebuilds every value from the value's projections. It needs one
    /// constructor, no indices and projectable fields. The kernel projects
    /// only proofs out of a proposition, so a type that may be a proposition
    /// needs every field to be a proof.
    pub(crate) fn structure(&self, name: &Name, levels: &[Level]) -> Option<Structure> {
        let declaration = self.declarations.get(&self.find_name(name)?)?;
        let [constructor] = declaration["ctors"].as_array()?.as_slice() else {
            return None;
        };
        if declaration["numIndices"].as_u64()? != 0 {
            return None;
        }
        let params = declaration["levelParams"].as_array()?.iter();
        let params: Vec<_> = params
            .map(|p| Some(self.name(p.as_u64()?)))
            .collect::<Option<_>>()?;
        if params.len() != levels.len() {
            return None;
        }
        let instantiate = Substitution::Levels(&params, levels);
        let constructor = constructor.as_u64()?;
        let count = declaration["numParams"].as_u64()?;
        let fields = self.declarations.get(&constructor)?["numFields"].as_u64()?;
        let mut budget = TypeBudget::new();
        let mut ty = id_of(declaration, "type").ok()?;
        for _ in 0..count {
            ty = id_of(&self.expr(ty).ok()?["forallE"], "body").ok()?;
        }
        let sort = instantiate.apply(&self.decode(ty, &mut budget)?, &mut budget)?;
        let Term::Sort(level) = sort else {
            return None;
        };
        if !level.positive() {
            let mut ty = id_of(self.declarations.get(&constructor)?, "type").ok()?;
            let mut binders = Vec::new();
            for i in 0..count + fields {
                let pi = &self.expr(ty).ok()?["forallE"];
                let domain = id_of(pi, "type").ok()?;
                if i >= count {
                    let sort = self.infer(domain, &binders, &mut budget)?;
                    if instantiate.apply(&sort, &mut budget)? != Term::Sort(Level::Zero) {
                        return None;
                    }
                }
                binders.push(domain);
                ty = id_of(pi, "body").ok()?;
            }
        }
        Some(Structure {
            constructor: self.name(constructor),
            params: count.try_into().ok()?,
            fields: fields.try_into().ok()?,
        })
    }

    fn decode(&self, id: u64, budget: &mut TypeBudget) -> Option<Term> {
        budget.visit(|budget| {
            let (kind, node) = entry(self.expr(id).ok()?)?;
            let mut sub = |field: &str| self.decode(id_of(node, field).ok()?, budget).map(Box::new);
            Some(match kind {
                "bvar" => Term::Bvar(node.as_u64()?),
                "sort" => Term::Sort(self.level(node.as_u64()?, budget)?),
                "const" => Term::Const(
                    self.name(id_of(node, "name").ok()?),
                    self.levels(node, budget)?,
                ),
                "app" => Term::App(sub("fn")?, sub("arg")?),
                "lam" | "forallE" => {
                    let binder = Binder {
                        name: self.name(id_of(node, "name").ok()?),
                        info: BinderInfo::from_export(node["binderInfo"].as_str()?)?,
                        ty: sub("type")?,
                        body: sub("body")?,
                    };
                    if kind == "lam" {
                        Term::Lam(binder)
                    } else {
                        Term::Pi(binder)
                    }
                }
                "letE" => Term::Let(Let {
                    name: self.name(id_of(node, "name").ok()?),
                    ty: sub("type")?,
                    value: sub("value")?,
                    body: sub("body")?,
                    nondep: node["nondep"].as_bool().unwrap_or(false),
                }),
                "natVal" => Term::Nat(node.as_str()?.to_owned()),
                "strVal" => Term::Str(node.as_str()?.to_owned()),
                "proj" => {
                    let structure = self.name(id_of(node, "typeName").ok()?);
                    Term::Proj(structure, id_of(node, "idx").ok()?, sub("struct")?)
                }
                "mdata" => *sub("expr")?,
                _ => return None,
            })
        })
    }

    fn level(&self, id: u64, budget: &mut TypeBudget) -> Option<Level> {
        budget.visit(|budget| {
            if id == 0 {
                return Some(Level::Zero);
            }
            let (kind, node) = entry(self.levels.get(id)?)?;
            let mut sub = |v: &Value| self.level(v.as_u64()?, budget).map(Box::new);
            Some(match kind {
                "succ" => Level::Succ(sub(node)?),
                "param" => Level::Param(self.name(node.as_u64()?)),
                "max" => Level::Max(sub(&node[0])?, sub(&node[1])?),
                "imax" => Level::IMax(sub(&node[0])?, sub(&node[1])?),
                _ => return None,
            })
        })
    }

    fn levels(&self, constant: &Value, budget: &mut TypeBudget) -> Option<Vec<Level>> {
        let ids = constant["us"].as_array().into_iter().flatten();
        ids.map(|id| self.level(id.as_u64()?, budget)).collect()
    }

    /// The type of expression `id` under these binder domain rows, innermost last.
    pub(super) fn infer(&self, id: u64, binders: &[u64], budget: &mut TypeBudget) -> Option<Term> {
        budget.visit(|budget| {
            let (kind, node) = entry(self.expr(id).ok()?)?;
            let field = |name: &str| id_of(node, name).ok();
            let under = |domain| {
                let mut inner = binders.to_vec();
                inner.push(domain);
                inner
            };
            match kind {
                "bvar" => {
                    let index = usize::try_from(node.as_u64()?).ok()?;
                    let domain = *binders.iter().rev().nth(index)?;
                    let ty = self.decode(domain, budget)?;
                    Substitution::Lift(index as u64 + 1).apply(&ty, budget)
                }
                "sort" => Some(Term::Sort(Level::Succ(Box::new(
                    self.level(node.as_u64()?, budget)?,
                )))),
                "const" => {
                    let declaration = self.declarations.get(&field("name")?)?;
                    let params = declaration["levelParams"].as_array().into_iter().flatten();
                    let params: Vec<_> = params
                        .map(|p| Some(self.name(p.as_u64()?)))
                        .collect::<Option<_>>()?;
                    let levels = self.levels(node, budget)?;
                    if params.len() != levels.len() {
                        return None;
                    }
                    let ty = self.decode(id_of(declaration, "type").ok()?, budget)?;
                    if params.is_empty() {
                        Some(ty)
                    } else {
                        Substitution::Levels(&params, &levels).apply(&ty, budget)
                    }
                }
                "app" => self.application(id, binders, budget)?.result,
                "lam" => {
                    let domain = field("type")?;
                    Some(Term::Pi(Binder {
                        name: self.name(field("name")?),
                        info: BinderInfo::from_export(node["binderInfo"].as_str()?)?,
                        ty: Box::new(self.decode(domain, budget)?),
                        body: Box::new(self.infer(field("body")?, &under(domain), budget)?),
                    }))
                }
                "forallE" => {
                    let domain = field("type")?;
                    let Term::Sort(u) = self.infer(domain, binders, budget)? else {
                        return None;
                    };
                    let Term::Sort(v) = self.infer(field("body")?, &under(domain), budget)? else {
                        return None;
                    };
                    Some(Term::Sort(Level::imax(u, v)))
                }
                "letE" => {
                    let ty = self.infer(field("body")?, &under(field("type")?), budget)?;
                    self.instantiate(&ty, field("value")?, budget)
                }
                "natVal" => self.declared("Nat"),
                "strVal" => self.declared("String"),
                "mdata" => self.infer(field("expr")?, binders, budget),
                _ => None,
            }
        })
    }

    fn instantiate(&self, body: &Term, argument: u64, budget: &mut TypeBudget) -> Option<Term> {
        // A nondependent result still needs its loose indices lowered.
        let value = if body.uses(0) {
            self.decode(argument, budget)?
        } else {
            Term::Bvar(0)
        };
        Substitution::Value(&value).apply(body, budget)
    }

    /// The head and arguments with the types visible along the application.
    /// Even when the head lies beyond the path limit, nearby arguments can
    /// still be sites by inference on the argument itself.
    fn application(
        &self,
        mut id: u64,
        binders: &[u64],
        budget: &mut TypeBudget,
    ) -> Option<Application> {
        let mut arguments = Vec::new();
        let head = loop {
            let Some(app) = self.expr(id).ok()?.get("app") else {
                break Some(id);
            };
            if arguments.len() == MAX_PATH {
                break None;
            }
            arguments.push(id_of(app, "arg").ok()?);
            id = id_of(app, "fn").ok()?;
        };
        let head_ty = head.and_then(|id| self.infer(id, binders, budget));
        let mut ty = head_ty.clone();
        let mut typed = Vec::with_capacity(arguments.len());
        for argument in arguments.into_iter().rev() {
            let domain = if let Some(Term::Pi(pi)) = ty.take() {
                ty = self.instantiate(&pi.body, argument, budget);
                Some(*pi.ty)
            } else {
                None
            };
            typed.push((argument, domain));
        }
        Some(Application {
            head: head.map(|id| (id, head_ty)),
            arguments: typed,
            result: ty,
        })
    }

    fn declared(&self, name: &str) -> Option<Term> {
        let name = Name(vec![Part::Str(name.into())]);
        self.is_constant(&name)
            .then(|| Term::Const(name, Vec::new()))
    }
}

/// A structure-like inductive type; see [`Graph::structure`].
pub(crate) struct Structure {
    pub(crate) constructor: Name,
    pub(crate) params: usize,
    pub(crate) fields: usize,
}

fn entry(row: &Value) -> Option<(&str, &Value)> {
    let (kind, node) = row.as_object()?.iter().next()?;
    Some((kind.as_str(), node))
}

struct Application {
    head: Option<(u64, Option<Term>)>,
    arguments: Vec<(u64, Option<Term>)>,
    result: Option<Term>,
}

struct Walk<'a> {
    graph: &'a Graph,
    path: Vec<String>,
    binders: Vec<u64>,
    sites: Vec<Site>,
    visits: usize,
}

impl Walk<'_> {
    fn visit(&mut self, id: u64, expected: Option<Term>) -> Result<()> {
        if self.sites.len() == MAX_SITES
            || self.visits == MAX_VISITS
            || self.binders.len() > MAX_BINDERS
            || self.path.len() > MAX_PATH
        {
            return Ok(());
        }
        self.visits += 1;
        let graph = self.graph;
        let (kind, node) = entry(graph.expr(id)?).ok_or("empty expression row")?;
        let mut application = None;
        let ty = if kind == "app" {
            application = graph.application(id, &self.binders, &mut TypeBudget::new());
            expected.or_else(|| application.as_mut()?.result.take())
        } else {
            expected.or_else(|| graph.infer(id, &self.binders, &mut TypeBudget::new()))
        };
        if let Some(ty) = &ty {
            self.sites.push(Site {
                path: self.path.clone(),
                depth: self.binders.len() as u32,
                ty: ty.clone(),
            });
        }

        let field = |name: &str| id_of(node, name);
        match kind {
            "lam" | "forallE" | "letE" => {
                let domain = field("type")?;
                self.child(kind, "type", domain, None)?;
                let body_ty = match kind {
                    "lam" => match ty {
                        Some(Term::Row(row)) => {
                            graph.expr(row)?["forallE"]["body"].as_u64().map(Term::Row)
                        }
                        Some(Term::Pi(pi)) => Some(*pi.body),
                        _ => None,
                    },
                    "letE" => {
                        self.child(kind, "value", field("value")?, Some(Term::Row(domain)))?;
                        let mut budget = TypeBudget::new();
                        let ty = match ty {
                            Some(Term::Row(row)) => graph.decode(row, &mut budget),
                            ty => ty,
                        };
                        ty.and_then(|ty| Substitution::Lift(1).apply(&ty, &mut budget))
                    }
                    _ => None,
                };
                self.binders.push(domain);
                self.child(kind, "body", field("body")?, body_ty)?;
                self.binders.pop();
            }
            "app" => {
                if let Some(app) = application {
                    // Head first, then arguments in application order. Intermediate
                    // partial applications are ancestors on these paths.
                    let base = self.path.len();
                    self.path
                        .extend((0..app.arguments.len()).map(|_| "app.fn".to_owned()));
                    if let Some((id, ty)) = app.head {
                        self.visit(id, ty)?;
                    }
                    for (argument, domain) in app.arguments {
                        self.path.pop();
                        self.child("app", "arg", argument, domain)?;
                    }
                    debug_assert_eq!(self.path.len(), base);
                }
            }
            "proj" => self.child(kind, "struct", field("struct")?, None)?,
            "mdata" => self.child(kind, "expr", field("expr")?, ty)?,
            _ => {}
        }
        Ok(())
    }

    fn child(&mut self, kind: &str, field: &str, id: u64, expected: Option<Term>) -> Result<()> {
        self.path.push(format!("{kind}.{field}"));
        self.visit(id, expected)?;
        self.path.pop();
        Ok(())
    }
}

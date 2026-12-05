//! Typed positions in the last declaration's value: the edit sites.
//!
//! An annotation or a visible function domain supplies a position's expected
//! type. Otherwise the subterm supplies its own type, by syntax-directed
//! inference on the checked parent. Nothing here reduces terms or decides
//! definitional equality, so types hidden behind definitions stay unknown.

use serde::{Deserialize, Serialize};

use crate::{
    Result,
    export::{Expr, Graph, Kind, Step},
    term::{Binder, Budget, Level, Name, Substitution, Term},
};

/// Limits on the walk. A shared row is visited separately at each
/// occurrence, with the binders in scope along that path.
const MAX_SITES: usize = 128;
const MAX_VISITS: usize = 2048;
const MAX_BINDERS: usize = 64;
const MAX_PATH: usize = 256;

/// A subterm of the last declaration's value with a known type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Site {
    /// The steps from the value to the subterm; empty for the value itself.
    pub path: Vec<Step>,
    /// The number of bound variables in scope.
    pub depth: u32,
    /// The type a replacement must have, in the site's scope: a row of the
    /// parent, or a term found by inference.
    pub ty: Term,
}

/// The typed sites in pre-order, the value itself first.
pub fn sites(graph: &Graph) -> Result<Vec<Site>> {
    let mut walk = Walk {
        graph,
        path: Vec::new(),
        binders: Vec::new(),
        sites: Vec::new(),
        visits: 0,
    };
    graph.expr(graph.ty())?;
    walk.visit(graph.value(), Some(Term::Row(graph.ty())))?;
    Ok(walk.sites)
}

/// The type of expression `id` under binders whose types are these
/// expressions, innermost last.
pub(crate) fn infer(graph: &Graph, id: u64, binders: &[u64], budget: &mut Budget) -> Option<Term> {
    budget.visit(|budget| {
        let under = |domain| [binders, &[domain]].concat();
        match graph.expr(id).ok()? {
            Expr::Bvar(index) => {
                let index = usize::try_from(*index).ok()?;
                let domain = *binders.iter().rev().nth(index)?;
                let ty = graph.decode(domain, budget)?;
                Substitution::Lift(index as u64 + 1).apply(&ty, budget)
            }
            Expr::Sort(level) => Some(Term::Sort(graph.level(*level, budget)?.succ())),
            Expr::Const { name, us } => {
                let constant = graph.constant_named(*name)?;
                let params = graph.names(&constant.level_params);
                let levels = us.iter().map(|level| graph.level(*level, budget));
                let levels: Vec<_> = levels.collect::<Option<_>>()?;
                if params.len() != levels.len() {
                    return None;
                }
                let ty = graph.decode(constant.ty, budget)?;
                if params.is_empty() {
                    Some(ty)
                } else {
                    Substitution::Levels(&params, &levels).apply(&ty, budget)
                }
            }
            Expr::App { .. } => application(graph, id, binders, budget)?.result,
            Expr::Lam(b) => Some(Term::Pi(Binder {
                name: graph.name(b.name),
                info: b.binder_info,
                ty: Box::new(graph.decode(b.ty, budget)?),
                body: Box::new(infer(graph, b.body, &under(b.ty), budget)?),
            })),
            Expr::ForallE(b) => {
                let Term::Sort(u) = infer(graph, b.ty, binders, budget)? else {
                    return None;
                };
                let Term::Sort(v) = infer(graph, b.body, &under(b.ty), budget)? else {
                    return None;
                };
                Some(Term::Sort(Level::simplified_imax(u, v)))
            }
            Expr::LetE {
                ty, value, body, ..
            } => {
                let body_ty = infer(graph, *body, &under(*ty), budget)?;
                instantiate(graph, &body_ty, *value, budget)
            }
            Expr::NatVal(_) => declared(graph, "Nat"),
            Expr::StrVal(_) => declared(graph, "String"),
            Expr::Mdata { expr, .. } => infer(graph, *expr, binders, budget),
            Expr::Proj { .. } => None,
        }
    })
}

/// `body` with its loose variable 0 replaced by expression `argument`.
fn instantiate(graph: &Graph, body: &Term, argument: u64, budget: &mut Budget) -> Option<Term> {
    // A body that does not use the variable still needs its indices lowered.
    let value = if body.uses(0) {
        graph.decode(argument, budget)?
    } else {
        Term::Bvar(0)
    };
    Substitution::Value(&value).apply(body, budget)
}

/// An application's head and arguments with the types visible along it.
struct Application {
    /// The head and its type, unless the spine is longer than [`MAX_PATH`].
    head: Option<(u64, Option<Term>)>,
    /// Each argument and the domain it is applied at, if known.
    arguments: Vec<(u64, Option<Term>)>,
    result: Option<Term>,
}

/// Even when the head lies beyond the path limit, nearby arguments can still
/// be sites by inference on the argument itself.
fn application(
    graph: &Graph,
    mut id: u64,
    binders: &[u64],
    budget: &mut Budget,
) -> Option<Application> {
    let mut arguments = Vec::new();
    let head = loop {
        let Expr::App { function, arg } = graph.expr(id).ok()? else {
            break Some(id);
        };
        if arguments.len() == MAX_PATH {
            break None;
        }
        arguments.push(*arg);
        id = *function;
    };
    let head_ty = head.and_then(|id| infer(graph, id, binders, budget));
    let mut ty = head_ty.clone();
    let mut typed = Vec::with_capacity(arguments.len());
    for argument in arguments.into_iter().rev() {
        let domain = if let Some(Term::Pi(pi)) = ty.take() {
            ty = instantiate(graph, &pi.body, argument, budget);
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

/// The constant `name`, if the environment declares it.
fn declared(graph: &Graph, name: &str) -> Option<Term> {
    let name = Name::new(&[name]);
    graph
        .is_constant(&name)
        .then(|| Term::Const(name, Vec::new()))
}

/// A structure-like inductive type; see [`structure`].
pub(crate) struct Structure {
    pub constructor: Name,
    pub params: usize,
    pub fields: usize,
}

/// The inductive type `name` at these universe levels, if its constructor
/// rebuilds every value from the value's projections. It needs one
/// constructor, no indices and projectable fields. The kernel projects only
/// proofs out of a proposition, so a type that may be a proposition needs
/// every field to be a proof.
pub(crate) fn structure(graph: &Graph, name: &Name, levels: &[Level]) -> Option<Structure> {
    let inductive = graph.constant(name)?;
    let Kind::Inductive {
        constructors,
        params: count,
        indices: 0,
    } = &inductive.kind
    else {
        return None;
    };
    let [constructor] = constructors.as_slice() else {
        return None;
    };
    let params = graph.names(&inductive.level_params);
    if params.len() != levels.len() {
        return None;
    }
    let ctor = graph.constant_named(*constructor)?;
    let Kind::Constructor { fields } = ctor.kind else {
        return None;
    };
    let instantiate = Substitution::Levels(&params, levels);
    let mut budget = Budget::small();
    let mut ty = inductive.ty;
    for _ in 0..*count {
        let Expr::ForallE(pi) = graph.expr(ty).ok()? else {
            return None;
        };
        ty = pi.body;
    }
    let sort = instantiate.apply(&graph.decode(ty, &mut budget)?, &mut budget)?;
    let Term::Sort(level) = sort else {
        return None;
    };
    if !level.positive() {
        let (mut ty, mut binders) = (ctor.ty, Vec::new());
        for i in 0..count + fields {
            let Expr::ForallE(pi) = graph.expr(ty).ok()? else {
                return None;
            };
            if i >= *count {
                let sort = infer(graph, pi.ty, &binders, &mut budget)?;
                if instantiate.apply(&sort, &mut budget)? != Term::Sort(Level::Zero) {
                    return None;
                }
            }
            binders.push(pi.ty);
            ty = pi.body;
        }
    }
    Some(Structure {
        constructor: graph.name(*constructor),
        params: usize::try_from(*count).ok()?,
        fields: usize::try_from(fields).ok()?,
    })
}

struct Walk<'a> {
    graph: &'a Graph,
    path: Vec<Step>,
    /// The types of the binders in scope, innermost last.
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
        let row = graph.expr(id)?;
        let mut application_ty = None;
        let ty = if let Expr::App { .. } = row {
            application_ty = application(graph, id, &self.binders, &mut Budget::small());
            expected.or_else(|| application_ty.as_mut()?.result.take())
        } else {
            expected.or_else(|| infer(graph, id, &self.binders, &mut Budget::small()))
        };
        if let Some(ty) = &ty {
            self.sites.push(Site {
                path: self.path.clone(),
                depth: self.binders.len() as u32,
                ty: ty.clone(),
            });
        }

        match row {
            Expr::Lam(b) | Expr::ForallE(b) => {
                let (type_step, body_step) = if matches!(row, Expr::Lam(_)) {
                    (Step::LamType, Step::LamBody)
                } else {
                    (Step::ForallType, Step::ForallBody)
                };
                self.child(type_step, b.ty, None)?;
                // The body of a function has the codomain of its type.
                let body_ty = match (row, ty) {
                    (Expr::Lam(_), Some(Term::Row(row))) => match graph.expr(row)? {
                        Expr::ForallE(pi) => Some(Term::Row(pi.body)),
                        _ => None,
                    },
                    (Expr::Lam(_), Some(Term::Pi(pi))) => Some(*pi.body),
                    _ => None,
                };
                self.under(b.ty, body_step, b.body, body_ty)?;
            }
            Expr::LetE {
                ty: domain,
                value,
                body,
                ..
            } => {
                self.child(Step::LetType, *domain, None)?;
                self.child(Step::LetValue, *value, Some(Term::Row(*domain)))?;
                // The body has the let's type, lifted past the new binder.
                let mut budget = Budget::small();
                let ty = match ty {
                    Some(Term::Row(row)) => graph.decode(row, &mut budget),
                    ty => ty,
                };
                let body_ty = ty.and_then(|ty| Substitution::Lift(1).apply(&ty, &mut budget));
                self.under(*domain, Step::LetBody, *body, body_ty)?;
            }
            Expr::App { .. } => {
                if let Some(application) = application_ty {
                    // The head first, then the arguments in order. Partial
                    // applications are ancestors on these paths.
                    let base = self.path.len();
                    let spine = application.arguments.len();
                    self.path.extend(std::iter::repeat_n(Step::Function, spine));
                    if let Some((head, ty)) = application.head {
                        self.visit(head, ty)?;
                    }
                    for (argument, domain) in application.arguments {
                        self.path.pop();
                        self.child(Step::Argument, argument, domain)?;
                    }
                    debug_assert_eq!(self.path.len(), base);
                }
            }
            Expr::Proj { value, .. } => self.child(Step::ProjStruct, *value, None)?,
            Expr::Mdata { expr, .. } => self.child(Step::MdataExpr, *expr, ty)?,
            _ => {}
        }
        Ok(())
    }

    fn child(&mut self, step: Step, id: u64, expected: Option<Term>) -> Result<()> {
        self.path.push(step);
        self.visit(id, expected)?;
        self.path.pop();
        Ok(())
    }

    /// Visits a body with its binder, of type `domain`, in scope.
    fn under(&mut self, domain: u64, step: Step, body: u64, expected: Option<Term>) -> Result<()> {
        self.binders.push(domain);
        self.child(step, body, expected)?;
        self.binders.pop();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{
        export::tests::rows,
        text::{parse, render},
    };

    /// Each site's path, depth and expected type as text.
    fn shown(graph: &Graph) -> Vec<(String, u32, String)> {
        let show = |site: &Site| {
            let mut copy = graph.clone();
            let ty = copy.insert(&site.ty, site.depth.into()).unwrap();
            let path: Vec<_> = site.path.iter().map(Step::to_string).collect();
            (
                path.join(" "),
                site.depth,
                render(&copy, ty, 0, 200).unwrap(),
            )
        };
        sites(graph).unwrap().iter().map(show).collect()
    }

    fn expected(rows: &[(&str, u32, &str)]) -> Vec<(String, u32, String)> {
        let row =
            |(path, depth, ty): &(&str, u32, &str)| (path.to_string(), *depth, ty.to_string());
        rows.iter().map(row).collect()
    }

    /// `def id : ∀ (α : Type), α → α := fun α a => a`.
    fn identity() -> Graph {
        rows(&[
            json!({"in": 1, "str": {"pre": 0, "str": "α"}}),
            json!({"in": 2, "str": {"pre": 0, "str": "a"}}),
            json!({"il": 1, "succ": 0}),
            json!({"ie": 0, "sort": 1}),
            json!({"ie": 1, "bvar": 0}),
            json!({"ie": 2, "bvar": 1}),
            json!({"ie": 3, "forallE": {"name": 2, "type": 1, "body": 2, "binderInfo": "default"}}),
            json!({"ie": 4, "forallE": {"name": 1, "type": 0, "body": 3, "binderInfo": "default"}}),
            json!({"ie": 5, "lam": {"name": 2, "type": 1, "body": 1, "binderInfo": "default"}}),
            json!({"ie": 6, "lam": {"name": 1, "type": 0, "body": 5, "binderInfo": "default"}}),
            json!({"def": {"name": 0, "type": 4, "value": 6}}),
        ])
    }

    /// `identity` with value `term`.
    fn with_value(term: &str) -> Graph {
        let mut graph = identity();
        let value = graph.insert(&parse(term).unwrap(), 0).unwrap();
        let bytes = graph.replace(&[], value).unwrap().unwrap();
        Graph::parse(&bytes).unwrap()
    }

    #[test]
    fn sites_are_the_subterms_whose_type_is_known() {
        assert_eq!(
            shown(&identity()),
            expected(&[
                ("", 0, "∀ (α : Type), ∀ (a : α), α"),
                ("lam.type", 0, "Sort 2"),
                ("lam.body", 1, "∀ (a : #0), #0"),
                ("lam.body lam.type", 1, "Type"),
                ("lam.body lam.body", 2, "#1"),
            ])
        );
        let recorded: Site =
            serde_json::from_value(json!({"path": ["lam.body"], "ty": 3, "depth": 1})).unwrap();
        assert_eq!(recorded.ty, Term::Row(3));
        assert_eq!(serde_json::to_value(&recorded).unwrap()["ty"], 3);
    }

    /// `def f : P (idf.{1} N z) := h (idf.{1} N z)` with axioms `N : Type`,
    /// `z : N`, `P : N → Prop`, `h : ∀ (n : N), P n` and
    /// `idf.{u} : ∀ (α : Sort u), ∀ (x : α), α`.
    fn applications() -> Graph {
        let names = ["N", "z", "P", "h", "idf", "u", "α", "x", "n", "f"];
        let mut lines: Vec<_> = (1..)
            .zip(names)
            .map(|(id, name)| json!({"in": id, "str": {"pre": 0, "str": name}}))
            .collect();
        lines.extend([
            json!({"il": 1, "succ": 0}),
            json!({"il": 2, "param": 6}),
            json!({"ie": 0, "sort": 1}),
            json!({"ie": 1, "const": {"name": 1, "us": []}}),
            json!({"ie": 2, "sort": 0}),
            json!({"ie": 3, "forallE": {"name": 0, "type": 1, "body": 2, "binderInfo": "default"}}),
            json!({"ie": 4, "const": {"name": 3, "us": []}}),
            json!({"ie": 5, "bvar": 0}),
            json!({"ie": 6, "app": {"fn": 4, "arg": 5}}),
            json!({"ie": 7, "forallE": {"name": 9, "type": 1, "body": 6, "binderInfo": "default"}}),
            json!({"ie": 8, "sort": 2}),
            json!({"ie": 9, "bvar": 1}),
            json!({"ie": 10, "forallE": {"name": 8, "type": 5, "body": 9, "binderInfo": "default"}}),
            json!({"ie": 11, "forallE": {"name": 7, "type": 8, "body": 10, "binderInfo": "default"}}),
            json!({"ie": 12, "const": {"name": 5, "us": [1]}}),
            json!({"ie": 13, "const": {"name": 2, "us": []}}),
            json!({"ie": 14, "app": {"fn": 12, "arg": 1}}),
            json!({"ie": 15, "app": {"fn": 14, "arg": 13}}),
            json!({"ie": 16, "app": {"fn": 4, "arg": 15}}),
            json!({"ie": 17, "const": {"name": 4, "us": []}}),
            json!({"ie": 18, "app": {"fn": 17, "arg": 15}}),
        ]);
        for (name, ty, params) in [
            (1, 0, json!([])),
            (2, 1, json!([])),
            (3, 3, json!([])),
            (4, 7, json!([])),
            (5, 11, json!([6])),
        ] {
            lines.push(json!({"axiom": {"name": name, "type": ty, "levelParams": params}}));
        }
        lines.push(json!({"def": {"name": 10, "type": 16, "value": 18, "levelParams": []}}));
        rows(&lines)
    }

    #[test]
    fn application_heads_and_arguments_are_sites_with_instantiated_types() {
        let graph = applications();
        assert_eq!(
            shown(&graph),
            expected(&[
                ("", 0, "P (idf.{1} N z)"),
                ("app.fn", 0, "∀ (n : N), P n"),
                ("app.arg", 0, "N"),
                ("app.arg app.fn app.fn", 0, "∀ (α : Type), ∀ (x : α), α"),
                ("app.arg app.fn app.arg", 0, "Type"),
                ("app.arg app.arg", 0, "N"),
            ])
        );
        let mut copy = graph.clone();
        let inferred = infer(&graph, graph.value(), &[], &mut Budget::small()).unwrap();
        let ty = copy.insert(&inferred, 0).unwrap();
        assert_eq!(render(&copy, ty, 0, 200).unwrap(), "P (idf.{1} N z)");
    }

    #[test]
    fn a_polymorphic_relation_gets_the_simplified_product_sort() {
        let mut graph = applications();
        // Under A : Sort u (row 8), form the type of a binary relation on A.
        let relation = parse("∀ (a : #0), ∀ (b : #0), Prop").unwrap();
        let row = graph.insert(&relation, 1).unwrap();
        let ty = infer(&graph, row, &[8], &mut Budget::small()).unwrap();
        assert_eq!(ty, parse("Sort (max u 1)").unwrap());
    }

    #[test]
    fn shared_variables_have_a_site_and_type_at_each_occurrence() {
        let graph = with_value("fun (A : Type) => fun (a : A) => (fun (b : A) => b) a");
        let sites = sites(&graph).unwrap();
        let site = |path: &[Step]| sites.iter().find(|s| s.path == path).unwrap();
        use Step::*;
        let body = site(&[LamBody, LamBody, Function, LamBody]);
        let argument = site(&[LamBody, LamBody, Argument]);
        assert_eq!(
            graph.subterm(&body.path).unwrap(),
            graph.subterm(&argument.path).unwrap()
        );
        assert_eq!((body.depth, argument.depth), (3, 2));
        let shown = |site: &Site| {
            let mut copy = graph.clone();
            let ty = copy.insert(&site.ty, site.depth.into()).unwrap();
            render(&copy, ty, 0, 100).unwrap()
        };
        assert_eq!(shown(body), "#2");
        assert_eq!(shown(argument), "#1");
    }

    #[test]
    fn let_value_and_body_get_types_in_their_own_scope() {
        let graph = with_value("fun (A : Type) => fun (a : A) => let x : A := a; x");
        let sites = sites(&graph).unwrap();
        let depth_and_type = |step| {
            let path = [Step::LamBody, Step::LamBody, step];
            let site = sites.iter().find(|s| s.path == path).unwrap();
            let mut copy = graph.clone();
            let ty = copy.insert(&site.ty, site.depth.into()).unwrap();
            (site.depth, render(&copy, ty, 0, 100).unwrap())
        };
        assert_eq!(depth_and_type(Step::LetValue), (2, "#1".to_owned()));
        assert_eq!(depth_and_type(Step::LetBody), (3, "#2".to_owned()));
    }
}

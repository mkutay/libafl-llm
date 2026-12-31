//! Measure the trivial floor of a campaign: what replies that need no model reach.

use std::{collections::HashSet, path::Path};

use serde::Serialize;

use super::{Kernels, require_checker_setup, write_json};
use crate::{
    Result,
    lean::{Parents, Site},
    mutator::{Attempt, Outcome, edit},
    sha256,
};

/// Replies that take nothing from their site. Its nearest variable is one more.
const CONSTANTS: [&str; 3] = ["Prop", "Type", "fun (x : Prop) => x"];
const LEVEL_CONSTANTS: [&str; 3] = ["0", "1", "2"];

/// A row of `floor.json`: what became of a constant reply at a visited site.
#[derive(Serialize)]
struct Constant<'a> {
    parent: &'a str,
    site: &'a Site,
    reply: &'a str,
    #[serde(flatten)]
    outcome: Outcome,
}

/// Checks the constant replies at every distinct visited site with the official
/// kernel only, and writes `floor.json`.
pub(super) fn trivial_floor(
    attempts: &[Attempt],
    Parents { frontend, entries }: &mut Parents,
    kernels: &Kernels,
    output: &Path,
) -> Result<()> {
    let mut visited = HashSet::new();
    let mut floor = Vec::new();
    for Attempt { request, .. } in attempts {
        let (parent, site) = (&request.parent, &request.site);
        if !visited.insert((parent, site)) {
            continue;
        }
        let prepared = entries
            .get(parent)
            .and_then(|targets| targets.iter().flatten().find(|p| p.site == *site))
            .ok_or("a visited site was not prepared")?;
        let (constants, nearest) = if site.is_level() {
            (
                LEVEL_CONSTANTS,
                prepared.universes.last().map(String::as_str),
            )
        } else {
            (CONSTANTS, prepared.locals.last().map(String::as_str))
        };
        for reply in constants.into_iter().chain(nearest) {
            let outcome = match edit(frontend, parent, site, reply) {
                Err(outcome) => outcome,
                Ok(bytes) => {
                    let checked = Box::new(kernels.check_official(&bytes)?);
                    require_checker_setup(&checked, "while checking the trivial floor")?;
                    let mutant = sha256(&bytes);
                    Outcome::Checked {
                        mutant,
                        checked,
                        whole: None,
                    }
                }
            };
            floor.push(Constant {
                parent,
                site,
                reply,
                outcome,
            });
        }
    }
    write_json(&output.join("floor.json"), &floor)
}

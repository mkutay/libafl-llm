//! The replacement grammar shared by the random arm and the model arms.

use libafl_bolts::rands::Rand;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The most operators allowed above any leaf.
pub const MAX_NESTING: u32 = 2;

/// A replacement for the subterm at a site. In JSON it is `"original"`,
/// `{"bvar": N}`, `{"app": [F, A]}`, `{"beta": E}` or `{"let": E}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Recipe {
    /// The original subterm.
    Original,
    /// A bound variable; 0 is the nearest binder.
    Bvar(u32),
    /// `F A`.
    App(Box<Recipe>, Box<Recipe>),
    /// `(fun x : T => x) E`, where `T` is the expected type at the site.
    Beta(Box<Recipe>),
    /// `let x : T := E; x`, where `T` is the expected type at the site.
    Let(Box<Recipe>),
}

impl Recipe {
    /// Whether every variable is in scope and no leaf is under more than
    /// [`MAX_NESTING`] operators.
    pub fn fits(&self, depth: u32) -> bool {
        self.fits_within(depth, MAX_NESTING)
    }

    fn fits_within(&self, depth: u32, nesting: u32) -> bool {
        let inner = |recipe: &Self| nesting > 0 && recipe.fits_within(depth, nesting - 1);
        match self {
            Self::Original => true,
            Self::Bvar(index) => *index < depth,
            Self::App(function, argument) => inner(function) && inner(argument),
            Self::Beta(recipe) | Self::Let(recipe) => inner(recipe),
        }
    }

    /// A recipe that fits `depth`, choosing uniformly among the forms allowed
    /// at each level.
    pub fn random<R: Rand>(rand: &mut R, depth: u32) -> Self {
        Self::random_within(rand, depth, MAX_NESTING)
    }

    fn random_within<R: Rand>(rand: &mut R, depth: u32, nesting: u32) -> Self {
        let leaves = if depth > 0 { 2 } else { 1 };
        let forms = leaves + if nesting > 0 { 3 } else { 0 };
        let inner = |rand: &mut R| Box::new(Self::random_within(rand, depth, nesting - 1));
        match rand.below_or_zero(forms) {
            0 => Self::Original,
            1 if depth > 0 => Self::Bvar(rand.below_or_zero(depth as usize) as u32),
            form => match form - leaves {
                0 => Self::App(inner(rand), inner(rand)),
                1 => Self::Beta(inner(rand)),
                _ => Self::Let(inner(rand)),
            },
        }
    }
}

/// The JSON schema of recipes that fit `depth`, used to constrain model replies.
pub fn schema(depth: u32) -> Value {
    schema_within(depth, MAX_NESTING)
}

fn schema_within(depth: u32, nesting: u32) -> Value {
    let form = |key: &str, value: Value| json!({"type": "object", "properties": {key: value}, "required": [key], "additionalProperties": false});
    let mut forms = vec![json!({"const": "original"})];
    if depth > 0 {
        let indices: Vec<u32> = (0..depth).collect();
        forms.push(form("bvar", json!({"type": "integer", "enum": indices})));
    }
    if nesting > 0 {
        let inner = schema_within(depth, nesting - 1);
        let pair = json!({"type": "array", "items": inner, "minItems": 2, "maxItems": 2});
        forms.push(form("app", pair));
        forms.push(form("beta", inner.clone()));
        forms.push(form("let", inner));
    }
    json!({"anyOf": forms})
}

#[cfg(test)]
mod tests {
    use libafl_bolts::rands::StdRand;

    use super::*;

    fn beta(recipe: Recipe) -> Recipe {
        Recipe::Beta(Box::new(recipe))
    }

    #[test]
    fn recipes_use_the_documented_json() {
        let recipe = Recipe::App(Box::new(Recipe::Bvar(0)), Box::new(beta(Recipe::Original)));
        let text = r#"{"app":[{"bvar":0},{"beta":"original"}]}"#;
        assert_eq!(serde_json::to_string(&recipe).unwrap(), text);
        assert_eq!(serde_json::from_str::<Recipe>(text).unwrap(), recipe);
        for invalid in [
            r#"{"bvar":0,"beta":"original"}"#,
            r#"{"lam":"original"}"#,
            r#"{"bvar":-1}"#,
            r#"{"app":["original"]}"#,
        ] {
            assert!(
                serde_json::from_str::<Recipe>(invalid).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn recipes_fit_only_in_scope_and_shallow() {
        assert!(Recipe::Bvar(1).fits(2));
        assert!(!Recipe::Bvar(2).fits(2));
        assert!(beta(beta(Recipe::Original)).fits(0));
        assert!(!beta(beta(beta(Recipe::Original))).fits(0));
    }

    #[test]
    fn random_recipes_fit_and_schemas_list_only_variables_in_scope() {
        let mut rand = StdRand::with_seed(7);
        for depth in 0..4 {
            for _ in 0..200 {
                assert!(Recipe::random(&mut rand, depth).fits(depth));
            }
        }
        assert!(!schema(0).to_string().contains("bvar"));
        assert!(schema(2).to_string().contains(r#""enum":[0,1]"#));
    }
}

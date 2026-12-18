use std::{
    env,
    num::{NonZeroU32, NonZeroU64},
    path::PathBuf,
    time::Duration,
};

use clap::{ArgAction, Args, CommandFactory, Parser, builder::ArgPredicate};
use libafl_llm::{
    Result,
    arms::{Arm, Intent},
    checkers::Comparison,
    fuzz::{self, Config},
    mutator::Disposition,
    ollama::Sampling,
};

#[derive(Parser)]
#[command(about, flatten_help = true, disable_help_subcommand = true)]
enum Cli {
    /// Calibrate the seeds and checkers, then mutate one local subterm per request.
    Fuzz(FuzzArgs),
}

#[derive(Args)]
struct FuzzArgs {
    /// Context shown to the model (minimal or typed).
    #[arg(long)]
    arm: Arm,
    /// Lean executable from a KERNEL_COVERAGE build.
    #[arg(long, value_name = "PATH")]
    lean: PathBuf,
    /// nanoda_bin 0.4.33 at revision 7aa17cf.
    #[arg(long, value_name = "PATH")]
    nanoda: PathBuf,
    /// con-leche at revision b46cb0e, run with --verified --jobs=1.
    #[arg(long, value_name = "PATH")]
    con_leche: PathBuf,
    /// Directory of llvm-profdata and llvm-cov matching the Clang that built Lean.
    #[arg(long, value_name = "DIR")]
    llvm: PathBuf,
    /// New directory for the run.
    #[arg(long, value_name = "NEW_DIR")]
    output: PathBuf,
    /// Directory of .ndjson exports or a JSON manifest. Defaults to the bundled seeds.
    #[arg(long, value_name = "PATH")]
    seeds: Option<PathBuf>,
    /// Seed name prefix. Defaults to tutorial/ for bundled seeds and all names with --seeds.
    #[arg(
        long,
        value_name = "PREFIX",
        hide_default_value = true,
        default_value = "tutorial/",
        default_value_if("seeds", ArgPredicate::IsPresent, "")
    )]
    group: String,
    /// Separate directory or manifest of exports the checkers must reject.
    #[arg(
        long,
        value_name = "PATH",
        default_value = "arena/corpus/inputs/controls.json"
    )]
    controls: PathBuf,
    /// Comma-separated intents. Repeat an intent to give it more weight.
    #[arg(
        long,
        value_name = "LIST",
        value_delimiter = ',',
        action = ArgAction::Set,
        default_value = "same,near,boundary,cost"
    )]
    intents: Vec<Intent>,
    /// Number of mutation requests.
    #[arg(long, default_value = "100")]
    requests: NonZeroU64,
    /// Seed for the campaign's random choices.
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Admit accepted mutants that reach new kernel regions.
    #[arg(long, action = ArgAction::Set, default_value_t = true)]
    grow: bool,
    /// Deadline for each checker process in milliseconds.
    #[arg(long, default_value_t = 10_000)]
    timeout_ms: u64,

    /// Ollama model name.
    #[arg(long, default_value = "gemma4:12b-it-q4_K_M")]
    model: String,
    /// Ollama server address.
    #[arg(long, value_name = "HOST:PORT", default_value = "127.0.0.1:11434")]
    ollama: String,
    /// Deadline for each Ollama request in milliseconds.
    #[arg(long, default_value_t = 300_000)]
    model_timeout_ms: u64,
    /// Sampling temperature.
    #[arg(long, default_value_t = 0.7)]
    temperature: f64,
    /// Nucleus sampling probability.
    #[arg(long, default_value_t = 0.9)]
    top_p: f64,
    /// Context window in tokens.
    #[arg(long, default_value = "8192")]
    num_ctx: NonZeroU32,
    /// Maximum tokens per reply.
    #[arg(long, default_value = "512")]
    num_predict: NonZeroU32,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("libafl-llm: {error}");
        std::process::exit(2);
    }
}

fn run() -> Result<()> {
    if env::args_os().len() == 1 {
        Cli::command().print_help()?;
        return Ok(());
    }
    let Cli::Fuzz(args) = Cli::parse();
    let summary = fuzz::run(&Config {
        arm: args.arm,
        lean: args.lean,
        comparisons: [
            (Comparison::Nanoda, args.nanoda),
            (Comparison::ConLeche, args.con_leche),
        ]
        .into(),
        llvm: args.llvm,
        output: args.output,
        seeds: args
            .seeds
            .unwrap_or_else(|| "arena/corpus/inputs/seeds.json".into()),
        group: args.group,
        controls: args.controls,
        intents: args.intents,
        requests: args.requests,
        seed: args.seed,
        grow: args.grow,
        timeout: Duration::from_millis(args.timeout_ms),
        model: args.model,
        ollama: args.ollama,
        model_timeout: Duration::from_millis(args.model_timeout_ms),
        sampling: Sampling {
            temperature: args.temperature,
            top_p: args.top_p,
            num_ctx: args.num_ctx,
            num_predict: args.num_predict,
        },
    })?;
    let totals = &summary.totals;
    println!(
        "{} requests, {} checked, {} admitted, {} new regions from accepted runs, {} new checking regions, {} leads ({} reproduced)",
        totals.requests,
        totals.dispositions.get(&Disposition::Checked).unwrap_or(&0),
        totals.admitted,
        totals.coverage.new_regions,
        totals.coverage.new_checking_regions,
        summary.leads,
        summary.reproduced_leads
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(options: &[&str]) -> FuzzArgs {
        let required = [
            "libafl-llm",
            "fuzz",
            "--arm",
            "typed",
            "--lean",
            "lean",
            "--nanoda",
            "nanoda",
            "--con-leche",
            "con-leche",
            "--llvm",
            "llvm",
            "--output",
            "out",
        ];
        let Cli::Fuzz(args) = Cli::try_parse_from(required.iter().chain(options)).unwrap();
        args
    }

    #[test]
    fn custom_seeds_do_not_inherit_the_tutorial_filter() {
        assert_eq!(args(&[]).group, "tutorial/");
        assert_eq!(args(&["--group", ""]).group, "");
        assert_eq!(args(&["--seeds", "mine"]).group, "");
        assert_eq!(args(&["--seeds", "mine", "--group", "test"]).group, "test");
    }

    #[test]
    fn fixed_campaign_preserves_intent_order_and_weights() {
        let args = args(&["--grow", "false", "--intents", "same,near,near,cost"]);
        assert!(!args.grow);
        assert_eq!(
            args.intents,
            [Intent::Same, Intent::Near, Intent::Near, Intent::Cost]
        );
    }
}

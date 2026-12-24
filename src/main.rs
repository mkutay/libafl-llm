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
    fuzz::{self, Config, Harness, SiteCheckConfig},
    mutator::Disposition,
    ollama::Sampling,
};

#[derive(Parser)]
#[command(about, flatten_help = true, disable_help_subcommand = true)]
enum Cli {
    /// Calibrate the seeds and checkers, then mutate one local subterm per request.
    Fuzz(FuzzArgs),
    /// Check eligible sites and sampled wrappers without a model.
    CheckSites(CheckSitesArgs),
}

#[derive(Args)]
struct FuzzArgs {
    /// Context shown to the model (minimal or typed).
    #[arg(long)]
    arm: Arm,
    #[command(flatten)]
    harness: HarnessArgs,
    /// Comma-separated intents. Repeat an intent to give it more weight.
    #[arg(
        long,
        value_name = "LIST",
        value_delimiter = ',',
        action = ArgAction::Set,
        default_value = "same,near,boundary"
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
    /// Maximum output tokens per reply. A reply that reaches it fails.
    #[arg(long, default_value = "256")]
    num_predict: NonZeroU32,
}

#[derive(Args)]
struct CheckSitesArgs {
    #[command(flatten)]
    harness: HarnessArgs,
    /// Maximum wrappers per declaration and root. Use 0 for round trips only.
    #[arg(long, value_name = "K", default_value_t = 1)]
    wrappers: usize,
}

#[derive(Args)]
struct HarnessArgs {
    /// Directory of the Lean release that lean-toolchain names.
    #[arg(
        long,
        value_name = "DIR",
        env = "LIBAFL_LLM_LEAN",
        hide_env_values = true
    )]
    lean: PathBuf,
    /// Directory of a newer Lean release, such as a nightly, whose kernel joins the comparison.
    #[arg(
        long,
        value_name = "DIR",
        env = "LIBAFL_LLM_NIGHTLY",
        hide_env_values = true
    )]
    nightly: Option<PathBuf>,
    /// Directory of the instrumented kernel that scripts/build_kernel.py builds.
    #[arg(
        long,
        value_name = "DIR",
        env = "LIBAFL_LLM_KERNEL",
        hide_env_values = true,
        default_value = "target/kernel"
    )]
    kernel: PathBuf,
    /// New directory for the run.
    #[arg(long, value_name = "NEW_DIR")]
    output: PathBuf,
    /// Lean source file, directory of .lean files or a pinned JSON manifest. Defaults to the bundled seeds.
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
    /// Separate file, directory or manifest of Lean sources the checkers must reject.
    #[arg(long, value_name = "PATH", default_value = "seeds/controls.json")]
    controls: PathBuf,
    /// Deadline for each checker process in milliseconds.
    #[arg(long, default_value_t = 30_000)]
    timeout_ms: u64,
    /// Deadline for each Lean worker request, such as finding a file's sites, in milliseconds.
    #[arg(long, default_value_t = 60_000)]
    worker_timeout_ms: u64,
}

impl HarnessArgs {
    fn harness(self) -> Harness {
        Harness {
            seeds: self.seeds.unwrap_or_else(|| "seeds/seeds.json".into()),
            group: self.group,
            controls: self.controls,
            lean: self.lean,
            nightly: self.nightly,
            kernel: self.kernel,
            output: self.output,
            checker_timeout: Duration::from_millis(self.timeout_ms),
            worker_timeout: Duration::from_millis(self.worker_timeout_ms),
        }
    }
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
    match Cli::parse() {
        Cli::Fuzz(args) => campaign(args),
        Cli::CheckSites(args) => {
            let summary = fuzz::check_sites(&SiteCheckConfig {
                harness: args.harness.harness(),
                wrappers: args.wrappers,
            })?;
            println!("{summary}");
            Ok(())
        }
    }
}

fn campaign(args: FuzzArgs) -> Result<()> {
    let summary = fuzz::run(&Config {
        harness: args.harness.harness(),
        arm: args.arm,
        intents: args.intents,
        requests: args.requests,
        seed: args.seed,
        grow: args.grow,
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
    let beyond = totals.coverage.new_regions_beyond_floor;
    let beyond = match summary.floor_incomplete_sites {
        0 => format!("{beyond} beyond the trivial floor"),
        sites => format!(
            "at most {beyond} beyond the trivial floor, which is incomplete at {sites} sites"
        ),
    };
    println!(
        "{} requests, {} checked, {} admitted, {} new regions from accepted runs ({beyond}), {} new checking regions, {} leads ({} reproduced)",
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

    fn parse(command: &str, options: &[&str]) -> Cli {
        let required = "--lean lean --output out";
        let argv = ["libafl-llm", command]
            .into_iter()
            .chain(required.split_whitespace())
            .chain(options.iter().copied());
        Cli::try_parse_from(argv).unwrap()
    }

    fn args(options: &[&str]) -> FuzzArgs {
        let mut flags = vec!["--arm", "typed"];
        flags.extend_from_slice(options);
        let Cli::Fuzz(args) = parse("fuzz", &flags) else {
            panic!()
        };
        args
    }

    fn check_args(options: &[&str]) -> CheckSitesArgs {
        let Cli::CheckSites(args) = parse("check-sites", options) else {
            panic!()
        };
        args
    }

    #[test]
    fn custom_seeds_do_not_inherit_the_tutorial_filter() {
        for command in [
            |opts: &[&str]| args(opts).harness,
            |opts: &[&str]| check_args(opts).harness,
        ] {
            assert_eq!(command(&[]).group, "tutorial/");
            assert_eq!(command(&["--group", ""]).group, "");
            assert_eq!(command(&["--seeds", "mine"]).group, "");
            assert_eq!(
                command(&["--seeds", "mine", "--group", "test"]).group,
                "test"
            );
            assert_eq!(command(&[]).timeout_ms, 30_000);
            assert_eq!(command(&[]).worker_timeout_ms, 60_000);
            assert_eq!(command(&[]).controls, PathBuf::from("seeds/controls.json"));
            let harness = command(&[
                "--controls",
                "bad",
                "--timeout-ms",
                "15",
                "--worker-timeout-ms",
                "300000",
            ]);
            assert_eq!(harness.controls, PathBuf::from("bad"));
            assert_eq!(harness.timeout_ms, 15);
            assert_eq!(harness.worker_timeout_ms, 300_000);
        }
    }

    #[test]
    fn check_sites_defaults_to_one_wrapper_and_accepts_zero() {
        assert_eq!(check_args(&[]).wrappers, 1);
        assert_eq!(check_args(&["--wrappers", "0"]).wrappers, 0);
        assert_eq!(check_args(&["--wrappers", "7"]).wrappers, 7);
    }

    #[test]
    fn fixed_campaign_preserves_intent_order_and_weights() {
        let args = args(&["--grow", "false", "--intents", "same,near,near,boundary"]);
        assert!(!args.grow);
        assert_eq!(
            args.intents,
            [Intent::Same, Intent::Near, Intent::Near, Intent::Boundary]
        );
    }
}

use std::{env, time::Duration};

use clap::{CommandFactory, Parser};
use libafl_llm::{
    Result,
    fuzz::{self, Config, SiteCheckConfig},
    mutator::Disposition,
    ollama::Ollama,
};

#[derive(Parser)]
#[command(about, flatten_help = true, disable_help_subcommand = true)]
enum Cli {
    /// Calibrate the seeds and checkers, then mutate one local subterm per request.
    Fuzz(Config),
    /// Check eligible sites and sampled wrappers without a model.
    CheckSites(SiteCheckConfig),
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
        Cli::Fuzz(config) => campaign(&config),
        Cli::CheckSites(config) => {
            println!("{}", fuzz::check_sites(&config)?);
            Ok(())
        }
    }
}

fn campaign(config: &Config) -> Result<()> {
    let mut model = Ollama::new(
        &config.ollama,
        &config.model,
        Duration::from_millis(config.model_timeout_ms),
        config.sampling,
    );
    let summary = fuzz::run(config, &mut model)?;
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
    use libafl_llm::arms::Intent;
    use std::path::Path;

    fn parse(command: &str, options: &[&str]) -> Cli {
        let mut args = vec!["libafl-llm", command, "--lean", "lean", "--output", "out"];
        if command == "fuzz" {
            args.extend(["--arm", "typed"]);
        }
        args.extend_from_slice(options);
        Cli::try_parse_from(args).unwrap()
    }

    #[test]
    fn both_commands_share_seed_selection_and_timeouts() {
        for command in ["fuzz", "check-sites"] {
            let harness = |options: &[&str]| match parse(command, options) {
                Cli::Fuzz(c) => c.harness,
                Cli::CheckSites(c) => c.harness,
            };
            let default = harness(&[]);
            assert_eq!(default.seeds, Path::new("seeds/seeds.json"));
            assert_eq!(default.controls, Path::new("seeds/controls.json"));
            assert_eq!(default.group, "tutorial/");
            assert_eq!(default.checker_timeout_ms, 30_000);
            assert_eq!(default.worker_timeout_ms, 60_000);
            assert_eq!(harness(&["--group", ""]).group, "");
            assert_eq!(harness(&["--seeds", "seeds/seeds.json"]).group, "");
            assert_eq!(harness(&["--seeds", "mine"]).group, "");
            let custom = harness(&[
                "--seeds=mine",
                "--group=test",
                "--controls=bad",
                "--timeout-ms=15",
                "--worker-timeout-ms=300000",
            ]);
            assert_eq!(custom.group, "test");
            assert_eq!(custom.controls, Path::new("bad"));
            assert_eq!(custom.checker_timeout_ms, 15);
            assert_eq!(custom.worker_timeout_ms, 300_000);
        }
    }

    #[test]
    fn check_sites_defaults_to_one_wrapper_and_accepts_zero() {
        let wrappers = |args: &[&str]| match parse("check-sites", args) {
            Cli::CheckSites(c) => c.wrappers,
            _ => unreachable!(),
        };
        assert_eq!(wrappers(&[]), 1);
        assert_eq!(wrappers(&["--wrappers", "0"]), 0);
        assert_eq!(wrappers(&["--wrappers", "7"]), 7);
    }

    #[test]
    fn campaign_defaults_and_overrides() {
        let config = |args: &[&str]| match parse("fuzz", args) {
            Cli::Fuzz(c) => c,
            _ => unreachable!(),
        };
        let default = config(&[]);
        assert_eq!(default.model_timeout_ms, 300_000);
        assert_eq!(default.intents, Intent::ALL);
        assert_eq!(default.sampling.temperature, 0.7);
        assert_eq!(default.sampling.top_p, 0.9);
        assert_eq!(default.sampling.num_ctx.get(), 8192);
        assert_eq!(default.sampling.num_predict.get(), 256);
        let custom = config(&[
            "--model-timeout-ms=25",
            "--num-predict=512",
            "--grow=false",
            "--intents=same,near,near,boundary",
        ]);
        assert_eq!(custom.model_timeout_ms, 25);
        assert_eq!(custom.sampling.num_predict.get(), 512);
        assert!(!custom.grow);
        use Intent::*;
        assert_eq!(custom.intents, [Same, Near, Near, Boundary]);
    }
}

use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, Write},
    time::Duration,
};

use clap::{CommandFactory, Parser};
use libafl_llm::{
    Result,
    fuzz::{self, CheckerOptions, Config, SiteCheckConfig},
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
    /// Read export paths on standard input and print the verdicts as one JSON line per export.
    CheckExports {
        #[command(flatten)]
        options: CheckerOptions,
        /// Comma-separated checker names. Defaults to all available checkers.
        #[arg(long, value_name = "LIST", value_delimiter = ',')]
        checkers: Vec<String>,
    },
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
        Cli::CheckExports { options, checkers } => check_exports(&options, checkers),
    }
}

fn check_exports(options: &CheckerOptions, names: Vec<String>) -> Result<()> {
    let checkers = options.open()?;
    let available: Vec<_> = checkers.names().collect();
    let selected: BTreeSet<_> = if names.is_empty() {
        available.into_iter().map(str::to_owned).collect()
    } else {
        for name in &names {
            if !available.contains(&name.as_str()) {
                return Err(format!(
                    "unknown checker '{name}', available: {}",
                    available.join(", ")
                )
                .into());
            }
        }
        names.into_iter().collect()
    };

    let work = tempfile::tempdir()?;
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lines() {
        let path = line?;
        if path.is_empty() {
            continue;
        }
        let export = fs::read(&path).map_err(|error| format!("{path}: {error}"))?;
        let results = checkers.check_with_output(&export, work.path(), &selected)?;
        serde_json::to_writer(&mut stdout, &results)?;
        writeln!(stdout)?;
        stdout.flush()?;
    }
    Ok(())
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
    println!(
        "{} requests, {} checked, {} admitted, {} new regions from accepted runs, {} leads ({} reproduced)",
        totals.requests,
        totals.dispositions.get(&Disposition::Checked).unwrap_or(&0),
        totals.admitted,
        totals.new_regions,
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
        let mut args = vec!["libafl-llm", command, "--lean", "lean"];
        if command != "check-exports" {
            args.extend(["--output", "out"]);
        }
        if command == "fuzz" {
            args.extend(["--arm", "typed"]);
        }
        args.extend_from_slice(options);
        Cli::try_parse_from(args).unwrap()
    }

    #[test]
    fn all_commands_share_checker_options() {
        for command in ["fuzz", "check-sites", "check-exports"] {
            let options = |args: &[&str]| match parse(command, args) {
                Cli::Fuzz(c) => c.harness.checkers,
                Cli::CheckSites(c) => c.harness.checkers,
                Cli::CheckExports { options, .. } => options,
            };
            assert_eq!(options(&[]).checker_timeout_ms, 30_000);
            let custom = options(&["--release=latest", "--kernel=built", "--timeout-ms=15"]);
            assert_eq!(custom.lean, Path::new("lean"));
            assert_eq!(custom.release.as_deref(), Some(Path::new("latest")));
            assert_eq!(custom.kernel, Path::new("built"));
            assert_eq!(custom.checker_timeout_ms, 15);
        }
    }

    #[test]
    fn check_exports_takes_an_optional_list_of_checkers() {
        let names = |args: &[&str]| match parse("check-exports", args) {
            Cli::CheckExports { checkers, .. } => checkers,
            _ => unreachable!(),
        };
        assert!(names(&[]).is_empty());
        assert_eq!(
            names(&["--checkers", "con-ron,official"]),
            ["con-ron", "official"]
        );
    }

    #[test]
    fn fuzz_and_check_sites_share_seed_selection_and_worker_timeout() {
        for command in ["fuzz", "check-sites"] {
            let harness = |options: &[&str]| match parse(command, options) {
                Cli::Fuzz(c) => c.harness,
                Cli::CheckSites(c) => c.harness,
                _ => unreachable!(),
            };
            let default = harness(&[]);
            assert_eq!(default.seeds, Path::new("seeds/seeds.json"));
            assert_eq!(default.controls, Path::new("seeds/controls.json"));
            assert_eq!(default.group, "tutorial/");
            assert_eq!(default.worker_timeout_ms, 60_000);
            assert_eq!(harness(&["--group", ""]).group, "");
            assert_eq!(harness(&["--seeds", "seeds/seeds.json"]).group, "");
            assert_eq!(harness(&["--seeds", "mine"]).group, "");
            let custom = harness(&[
                "--seeds=mine",
                "--group=test",
                "--controls=bad",
                "--worker-timeout-ms=300000",
            ]);
            assert_eq!(custom.group, "test");
            assert_eq!(custom.controls, Path::new("bad"));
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
        assert!(default.floor);
        assert_eq!(default.sampling.temperature, 0.7);
        assert_eq!(default.sampling.top_p, 0.9);
        assert_eq!(default.sampling.num_ctx.get(), 8192);
        assert_eq!(default.sampling.num_predict.get(), 256);
        assert!(!default.sampling.stop_at_blank_line);
        let custom = config(&[
            "--model-timeout-ms=25",
            "--num-predict=512",
            "--grow=false",
            "--floor",
            "false",
            "--stop-at-blank-line",
            "true",
            "--intents=same,near,near,boundary",
        ]);
        assert_eq!(custom.model_timeout_ms, 25);
        assert_eq!(custom.sampling.num_predict.get(), 512);
        assert!(!custom.grow);
        assert!(!custom.floor);
        assert!(custom.sampling.stop_at_blank_line);
        use Intent::*;
        assert_eq!(custom.intents, [Same, Near, Near, Boundary]);
    }
}

use std::{collections::BTreeMap, env, ffi::OsString, fs, path::PathBuf, time::Duration};

use libafl_llm::{
    Result, arena,
    campaign::run_campaign,
    elaborator_observability::observe_elaborator,
    execute_lean,
    experiment::{analyze_experiment, run_experiment},
    fixed_sites::{coercions, ollama, run_fixed_sites_study},
    kernel_pilot, kernel_study,
};

const USAGE: &str = "Usage:
  libafl-llm arena fetch --output-dir NEW_DIR [--base-url HTTPS_URL] [--revision GIT_SHA]
  libafl-llm arena import --results JSON --tests-archive TAR_GZ --source-archive TAR_GZ --output-dir NEW_DIR
  libafl-llm arena verify --input-dir DIR
  libafl-llm arena seeds --input-dir DIR --output NEW_JSON [--group PREFIX]
  libafl-llm arena check --input-dir DIR --selection JSON --lean PATH --nanoda PATH --output-dir NEW_DIR [--repeats N] [--timeout-ms N] [--profiles true|false]
  libafl-llm arena analyze --input-dir STUDY_DIR
  libafl-llm arena mutation-plan --baseline DIR --output NEW_JSON [--max-sites N]
  libafl-llm arena mutate --baseline DIR --plan JSON --lean PATH --nanoda PATH --output-dir NEW_DIR [--repeats N] [--timeout-ms N] [--profiles true|false]
  libafl-llm kernel-pilot --lean PATH --nanoda PATH --output-dir NEW_DIR [--depth N] [--repeats N] [--timeout-ms N] [--profiles true|false]
  libafl-llm kernel-analyze --input-dir DIR
  libafl-llm kernel-coverage --input-dir DIR --llvm-bin DIR --output-dir NEW_OR_PARTIAL_DIR
  libafl-llm kernel-coverage-analyze --input-dir DIR --coverage-dir DIR
  libafl-llm experiment --lean PATH --output-dir NEW_DIR [--fixtures DIR] [--timeout-ms N]
  libafl-llm analyze --input-dir DIR
  libafl-llm observe-elaborator --lean PATH --output NEW_FILE
  libafl-llm fixed-sites --lean PATH --output-dir NEW_DIR [--study pilot|instance-selection|returned-instance]
  libafl-llm sample-gemma --baseline DIR --output-dir NEW_DIR [--model 12b|e4b]
    [--prompt-format original|plain-lean|no-backticks] [--alias-context full|named-constructor|hidden-instance]
    [--instance-context full|hidden]
  libafl-llm check-gemma --lean PATH --samples DIR --review JSON --output-dir NEW_DIR
  libafl-llm summarize-gemma --samples DIR --checked DIR
  libafl-llm coercions prepare --lean PATH --split development|held-out --run NEW_DIR [--seeds N] [--fixtures DIR] [--worked-form example|typed]
  libafl-llm coercions sample --run DIR [--model 12b|e4b]
  libafl-llm coercions check --lean PATH --run DIR --output-dir NEW_DIR [--syntax standalone|retained-ascription]
  libafl-llm coercions summarize --run DIR --checked DIR
  libafl-llm campaign --lean PATH --plan JSON --output-dir NEW_DIR [--steps N] [--rng-seed N] [--timeout-ms N]
  libafl-llm execute --lean PATH --source FILE [--timeout-ms N] [--output FILE]

experiment: Run the bounded cache trials, inference controls and offline analysis.
arena: Acquire Arena seeds, calibrate checkers, freeze scoped mutation plans and verify saved studies offline.
kernel-pilot: Calibrate shared exported declarations with three checkers; optionally collect Nanoda profiles.
kernel-analyze: Verify saved kernel inputs and process records without running checkers.
kernel-coverage: Convert bound Nanoda profiles with matching LLVM tools; resume compatible partial output.
kernel-coverage-analyze: Verify saved region measurements without LLVM tools or checker binaries.
analyze: Verify saved experiment artifacts and rebuild derived JSON/CSV without Lean.
observe-elaborator: Compare source-local instance-synthesis trace modes on the shipped catalog.
fixed-sites: Calibrate the selected study and run its structured local-edit baseline.
sample-gemma: Collect ten replies per selected site or study arm. Defaults to 12B, the original instruction and full source.
check-gemma: Replay reviewed replies on the pinned Lean toolchain and record every disposition.
summarize-gemma: Verify checked replies and summarize the saved observations without Lean or Ollama.
campaign: Run one custom local-mutation catalog.
execute: Record one Lean execution (the original flag-only syntax also works).

experiment/campaign default to a 10000 ms deadline; execute defaults to 20000 ms.
CLI status 2 indicates a configuration/execution error or failed experiment checks.
execute returns 0 for a completed record, including a target rejection or timeout.";

fn main() {
    if let Err(error) = run() {
        eprintln!("libafl-llm: {error}");
        std::process::exit(2);
    }
}

type Arguments = BTreeMap<String, OsString>;

fn parse(args: Vec<OsString>, allowed: &[&str]) -> Result<Arguments> {
    let mut parsed = Arguments::new();
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let flag = flag.to_str().ok_or("invalid argument")?;
        if !allowed.contains(&flag) {
            return Err(format!("unknown argument: {flag}").into());
        }
        let value = args
            .next()
            .ok_or_else(|| format!("missing value after {flag}"))?;
        if parsed.insert(flag.to_owned(), value).is_some() {
            return Err(format!("duplicate argument: {flag}").into());
        }
    }
    Ok(parsed)
}

fn path(args: &Arguments, flag: &str) -> Result<PathBuf> {
    args.get(flag)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{flag} is required").into())
}

fn option<'a>(args: &'a Arguments, flag: &str, default: &'a str) -> Result<&'a str> {
    match args.get(flag) {
        Some(value) => value
            .to_str()
            .ok_or_else(|| format!("invalid text for {flag}").into()),
        None => Ok(default),
    }
}

fn number(args: &Arguments, flag: &str, default: u64) -> Result<u64> {
    match args.get(flag) {
        Some(value) => Ok(value.to_str().ok_or("invalid number")?.parse()?),
        None => Ok(default),
    }
}

fn run() -> Result<()> {
    let mut args: Vec<_> = env::args_os().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let mode = match args[0].to_str() {
        Some(
            "experiment"
            | "arena"
            | "analyze"
            | "observe-elaborator"
            | "fixed-sites"
            | "sample-gemma"
            | "check-gemma"
            | "summarize-gemma"
            | "campaign"
            | "execute"
            | "coercions"
            | "kernel-pilot"
            | "kernel-analyze"
            | "kernel-coverage"
            | "kernel-coverage-analyze",
        ) => args.remove(0).into_string().unwrap(),
        _ => "execute".into(),
    };
    match mode.as_str() {
        "arena" => {
            let action = args
                .first()
                .and_then(|s| s.to_str())
                .ok_or("expected arena fetch, import, verify, seeds, check, analyze, mutation-plan or mutate")?
                .to_owned();
            let allowed: &[&str] = match action.as_str() {
                "fetch" => &["--output-dir", "--base-url", "--revision"],
                "import" => &[
                    "--output-dir",
                    "--results",
                    "--tests-archive",
                    "--source-archive",
                ],
                "verify" => &["--input-dir"],
                "seeds" => &["--input-dir", "--output", "--group"],
                "check" => &[
                    "--input-dir",
                    "--selection",
                    "--lean",
                    "--nanoda",
                    "--output-dir",
                    "--repeats",
                    "--timeout-ms",
                    "--profiles",
                ],
                "analyze" => &["--input-dir"],
                "mutation-plan" => &["--baseline", "--output", "--max-sites"],
                "mutate" => &[
                    "--baseline",
                    "--plan",
                    "--lean",
                    "--nanoda",
                    "--output-dir",
                    "--repeats",
                    "--timeout-ms",
                    "--profiles",
                ],
                _ => return Err("expected arena fetch, import, verify, seeds, check, analyze, mutation-plan or mutate".into()),
            };
            let args = parse(args.into_iter().skip(1).collect(), allowed)?;
            if action == "mutation-plan" {
                let proposal = arena::mutations::write_plan(
                    &path(&args, "--baseline")?,
                    number(&args, "--max-sites", 12)?.try_into()?,
                    &path(&args, "--output")?,
                )?;
                println!(
                    "{} sites; {} attempts; {} planned checker executions at two repeats",
                    proposal["sites"].as_array().unwrap().len(),
                    proposal["attempts"].as_array().unwrap().len(),
                    proposal["planned_checker_executions_at_two_repeats"]
                );
                return Ok(());
            }
            if action == "check" || action == "analyze" || action == "mutate" {
                let report = if action == "analyze" {
                    kernel_study::analyze(&path(&args, "--input-dir")?)?
                } else if action == "mutate" {
                    arena::mutations::run(
                        &path(&args, "--baseline")?,
                        &path(&args, "--plan")?,
                        &path(&args, "--lean")?,
                        &path(&args, "--nanoda")?,
                        &path(&args, "--output-dir")?,
                        kernel_study::Options {
                            repeats: number(&args, "--repeats", 2)?.try_into()?,
                            timeout: Duration::from_millis(number(&args, "--timeout-ms", 10000)?),
                            profiles: option(&args, "--profiles", "true")?.parse()?,
                        },
                    )?
                } else {
                    arena::study::calibrate(
                        &path(&args, "--input-dir")?,
                        &path(&args, "--selection")?,
                        &path(&args, "--lean")?,
                        &path(&args, "--nanoda")?,
                        &path(&args, "--output-dir")?,
                        kernel_study::Options {
                            repeats: number(&args, "--repeats", 2)?.try_into()?,
                            timeout: Duration::from_millis(number(&args, "--timeout-ms", 10000)?),
                            profiles: option(&args, "--profiles", "true")?.parse()?,
                        },
                    )?
                };
                println!(
                    "{} checker executions; {} ready seeds; checks passed: {}",
                    report["checker_executions"],
                    report["ready_seed_count"],
                    report["checks_passed"]
                );
                if report["checks_passed"] != true {
                    return Err("Arena checker-study checks failed; inspect report.json".into());
                }
                return Ok(());
            }
            if action == "seeds" {
                let report = arena::select_seeds(
                    &path(&args, "--input-dir")?,
                    args.get("--group")
                        .map(|v| v.to_str().ok_or("invalid Arena group"))
                        .transpose()?,
                    &path(&args, "--output")?,
                )?;
                println!(
                    "{} Arena seed candidates selected; local calibration pending",
                    report["selected_seeds"]
                );
                return Ok(());
            }
            let report = match action.as_str() {
                "fetch" => arena::fetch(
                    option(&args, "--base-url", arena::DEFAULT_BASE)?,
                    args.get("--revision")
                        .map(|v| v.to_str().ok_or("invalid Arena revision"))
                        .transpose()?,
                    &path(&args, "--output-dir")?,
                )?,
                "import" => arena::import(
                    &path(&args, "--results")?,
                    &path(&args, "--tests-archive")?,
                    &path(&args, "--source-archive")?,
                    &path(&args, "--output-dir")?,
                )?,
                _ => arena::verify(&path(&args, "--input-dir")?)?,
            };
            println!(
                "{} of {} Arena tests available; {} axiom-free seed candidates; local calibration: {}",
                report["available_tests"],
                report["catalog_tests"],
                report["seed_candidates"],
                report["local_calibration"]
            );
        }
        "kernel-coverage" | "kernel-coverage-analyze" => {
            let report = if mode == "kernel-coverage" {
                let args = parse(args, &["--input-dir", "--llvm-bin", "--output-dir"])?;
                kernel_pilot::coverage::run(
                    &path(&args, "--input-dir")?,
                    &path(&args, "--llvm-bin")?,
                    &path(&args, "--output-dir")?,
                )?
            } else {
                let args = parse(args, &["--input-dir", "--coverage-dir"])?;
                kernel_pilot::coverage::analyze(
                    &path(&args, "--input-dir")?,
                    &path(&args, "--coverage-dir")?,
                )?
            };
            println!(
                "{} profiles; selected region sets repeatable: {}; checks passed: {}",
                report["profiles"], report["region_sets_repeatable"], report["checks_passed"]
            );
            if report["checks_passed"] != true {
                return Err("kernel coverage checks failed; inspect report.json".into());
            }
        }
        "kernel-pilot" | "kernel-analyze" => {
            let report = if mode == "kernel-analyze" {
                let args = parse(args, &["--input-dir"])?;
                kernel_pilot::analyze(&path(&args, "--input-dir")?)?
            } else {
                let args = parse(
                    args,
                    &[
                        "--lean",
                        "--nanoda",
                        "--output-dir",
                        "--depth",
                        "--repeats",
                        "--timeout-ms",
                        "--profiles",
                    ],
                )?;
                let profiles = option(&args, "--profiles", "false")?.parse::<bool>()?;
                kernel_pilot::run(
                    &path(&args, "--lean")?,
                    &path(&args, "--nanoda")?,
                    &path(&args, "--output-dir")?,
                    number(&args, "--depth", 8)?.try_into()?,
                    number(&args, "--repeats", 2)?.try_into()?,
                    Duration::from_millis(number(&args, "--timeout-ms", 10000)?),
                    profiles,
                )?
            };
            println!(
                "{} checker executions; checks passed: {}",
                report["checker_executions"], report["checks_passed"]
            );
            if report["checks_passed"] != true {
                return Err("kernel pilot checks failed; inspect report.json".into());
            }
        }
        "coercions" => {
            let action = args
                .first()
                .and_then(|s| s.to_str())
                .ok_or("missing coercions action")?
                .to_owned();
            let allowed: &[&str] = match action.as_str() {
                "prepare" => &[
                    "--run",
                    "--lean",
                    "--split",
                    "--seeds",
                    "--fixtures",
                    "--worked-form",
                ],
                "sample" => &["--run", "--model"],
                "check" => &["--run", "--lean", "--output-dir", "--syntax"],
                "summarize" => &["--run", "--checked"],
                _ => return Err("expected coercions prepare, sample, check or summarize".into()),
            };
            let args = parse(args.into_iter().skip(1).collect(), allowed)?;
            let run = path(&args, "--run")?;
            match action.as_str() {
                "prepare" => {
                    let split = option(&args, "--split", "held-out")?;
                    let seeds =
                        number(&args, "--seeds", if split == "development" { 3 } else { 6 })?
                            .try_into()?;
                    let fixtures = args
                        .get("--fixtures")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| "experiments/coercions".into());
                    let worked_form = option(
                        &args,
                        "--worked-form",
                        if split == "development" {
                            "example"
                        } else {
                            "typed"
                        },
                    )?;
                    coercions::prepare(
                        &path(&args, "--lean")?,
                        &fixtures,
                        split,
                        seeds,
                        worked_form,
                        &run,
                    )?;
                }
                "sample" => {
                    coercions::sample(&run, option(&args, "--model", ollama::DEFAULT_MODEL)?)?
                }
                "check" => coercions::check(
                    &path(&args, "--lean")?,
                    &run,
                    &path(&args, "--output-dir")?,
                    option(&args, "--syntax", "standalone")?,
                )?,
                _ => println!(
                    "{}",
                    serde_json::to_string_pretty(&coercions::summarize(
                        &run,
                        &path(&args, "--checked")?
                    )?)?
                ),
            }
        }
        "summarize-gemma" => {
            let args = parse(args, &["--samples", "--checked"])?;
            let summary =
                ollama::summarize(&path(&args, "--samples")?, &path(&args, "--checked")?)?;
            println!("{}", serde_json::to_string_pretty(&summary)?);
        }
        "check-gemma" => {
            let args = parse(args, &["--lean", "--samples", "--review", "--output-dir"])?;
            ollama::evaluate(
                &path(&args, "--lean")?,
                &path(&args, "--samples")?,
                &path(&args, "--review")?,
                &path(&args, "--output-dir")?,
            )?;
        }
        "sample-gemma" => {
            let args = parse(
                args,
                &[
                    "--baseline",
                    "--output-dir",
                    "--model",
                    "--prompt-format",
                    "--alias-context",
                    "--instance-context",
                ],
            )?;
            ollama::sample_configured(
                &path(&args, "--baseline")?,
                &path(&args, "--output-dir")?,
                option(&args, "--model", ollama::DEFAULT_MODEL)?,
                option(&args, "--prompt-format", "original")?,
                option(&args, "--alias-context", "full")?,
                option(&args, "--instance-context", "full")?,
            )?;
        }
        "fixed-sites" => {
            let args = parse(args, &["--lean", "--output-dir", "--study"])?;
            run_fixed_sites_study(
                &path(&args, "--lean")?,
                &path(&args, "--output-dir")?,
                option(&args, "--study", "pilot")?,
            )?;
        }
        "observe-elaborator" => {
            let args = parse(args, &["--lean", "--output"])?;
            let report = observe_elaborator(&path(&args, "--lean")?, &path(&args, "--output")?)?;
            println!(
                "{} target evaluations; checks passed: {}",
                report["target_evaluations"], report["checks_passed"]
            );
            if report["checks_passed"] != true {
                return Err("observation checks failed; inspect the saved report".into());
            }
        }
        "experiment" | "analyze" => {
            let allowed = if mode == "experiment" {
                &["--lean", "--fixtures", "--output-dir", "--timeout-ms"][..]
            } else {
                &["--input-dir"][..]
            };
            let args = parse(args, allowed)?;
            let report = if mode == "experiment" {
                run_experiment(
                    &path(&args, "--lean")?,
                    args.get("--fixtures").map(PathBuf::from).as_deref(),
                    &path(&args, "--output-dir")?,
                    Duration::from_millis(number(&args, "--timeout-ms", 10000)?),
                )?
            } else {
                analyze_experiment(&path(&args, "--input-dir")?)?
            };
            println!(
                "{} candidate evaluations; checks passed: {}",
                report["total_target_executions"], report["checks_passed"]
            );
            if report["checks_passed"] != true {
                return Err("experiment checks failed; inspect the saved report.json".into());
            }
        }
        "campaign" => {
            let args = parse(
                args,
                &[
                    "--lean",
                    "--plan",
                    "--output-dir",
                    "--steps",
                    "--rng-seed",
                    "--timeout-ms",
                ],
            )?;
            let report = run_campaign(
                &path(&args, "--lean")?,
                &path(&args, "--plan")?,
                &path(&args, "--output-dir")?,
                number(&args, "--steps", 8)?,
                number(&args, "--rng-seed", 1)?,
                Duration::from_millis(number(&args, "--timeout-ms", 10000)?),
            )?;
            println!(
                "{} main executions, {} retained inputs",
                report["main_executions"], report["corpus_size"]
            );
        }
        _ => {
            let args = parse(args, &["--lean", "--source", "--output", "--timeout-ms"])?;
            let result = execute_lean(
                &path(&args, "--lean")?,
                &fs::read(path(&args, "--source")?)?,
                Duration::from_millis(number(&args, "--timeout-ms", 20000)?),
            )?;
            let json = serde_json::to_string(&result)? + "\n";
            if let Some(output) = args.get("--output") {
                fs::write(output, json)?;
            } else {
                print!("{json}");
            }
        }
    }
    Ok(())
}

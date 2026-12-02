use std::{collections::BTreeMap, env, ffi::OsString, path::PathBuf, time::Duration};

use libafl_llm::{
    Result,
    arena::{corpus, coverage, model, mutations, study},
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
  libafl-llm arena model-plan --baseline DIR --output NEW_JSON [--max-sites N] [--seeds N] [--model NAME] [--request-timeout-seconds N]
  libafl-llm arena model-sample --baseline DIR --plan JSON --output-dir NEW_DIR
  libafl-llm arena model-check --baseline DIR --plan JSON --samples DIR --lean PATH --nanoda PATH --output-dir NEW_DIR [--repeats N] [--timeout-ms N] [--profiles true|false]
  libafl-llm kernel-coverage --input-dir DIR --llvm-bin DIR --output-dir NEW_OR_PARTIAL_DIR
  libafl-llm kernel-coverage-analyze --input-dir DIR --coverage-dir DIR

arena: Acquire Arena seeds, calibrate checkers, freeze scoped mutation plans and verify saved studies offline.
kernel-coverage: Convert bound Nanoda profiles with matching LLVM tools; resume compatible partial output.
kernel-coverage-analyze: Verify saved region measurements without LLVM tools or checker binaries.

Live checking defaults to two repeats and a 10000 ms direct-child deadline.
CLI status 2 indicates invalid configuration, failed checks or incomplete evidence.";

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
    let mode = args
        .remove(0)
        .into_string()
        .map_err(|_| "invalid command")?;
    match mode.as_str() {
        "arena" => {
            let action = args
                .first()
                .and_then(|s| s.to_str())
                .ok_or("expected an Arena command (see --help)")?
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
                "model-plan" => &[
                    "--baseline",
                    "--output",
                    "--max-sites",
                    "--seeds",
                    "--model",
                    "--request-timeout-seconds",
                ],
                "model-sample" => &["--baseline", "--plan", "--output-dir"],
                "model-check" => &[
                    "--baseline",
                    "--plan",
                    "--samples",
                    "--lean",
                    "--nanoda",
                    "--output-dir",
                    "--repeats",
                    "--timeout-ms",
                    "--profiles",
                ],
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
                _ => return Err(format!("unknown Arena command: {action} (see --help)").into()),
            };
            let args = parse(args.into_iter().skip(1).collect(), allowed)?;
            if action == "model-plan" {
                let plan = model::write_plan(
                    &path(&args, "--baseline")?,
                    number(&args, "--max-sites", 3)?.try_into()?,
                    number(&args, "--seeds", 1)?.try_into()?,
                    option(&args, "--model", model::DEFAULT_MODEL)?,
                    number(&args, "--request-timeout-seconds", 300)?.try_into()?,
                    &path(&args, "--output")?,
                )?;
                println!(
                    "{} frozen model requests",
                    plan["requests"].as_array().unwrap().len()
                );
                return Ok(());
            }
            if action == "model-sample" {
                let summary = model::sample(
                    &path(&args, "--baseline")?,
                    &path(&args, "--plan")?,
                    &path(&args, "--output-dir")?,
                )?;
                println!(
                    "{} completed model requests; model digest {}",
                    summary["requests"], summary["model_digest"]
                );
                return Ok(());
            }
            if action == "mutation-plan" {
                let proposal = mutations::write_plan(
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
            if matches!(
                action.as_str(),
                "check" | "analyze" | "mutate" | "model-check"
            ) {
                let report = if action == "analyze" {
                    study::analyze(&path(&args, "--input-dir")?)?
                } else {
                    let lean = path(&args, "--lean")?;
                    let nanoda = path(&args, "--nanoda")?;
                    let output = path(&args, "--output-dir")?;
                    let options = study::Options {
                        repeats: number(&args, "--repeats", 2)?.try_into()?,
                        timeout: Duration::from_millis(number(&args, "--timeout-ms", 10000)?),
                        profiles: option(&args, "--profiles", "true")?.parse()?,
                    };
                    match action.as_str() {
                        "model-check" => model::evaluate(
                            &path(&args, "--baseline")?,
                            &path(&args, "--plan")?,
                            &path(&args, "--samples")?,
                            &lean,
                            &nanoda,
                            &output,
                            options,
                        )?,
                        "mutate" => mutations::run(
                            &path(&args, "--baseline")?,
                            &path(&args, "--plan")?,
                            &lean,
                            &nanoda,
                            &output,
                            options,
                        )?,
                        _ => study::calibrate(
                            &path(&args, "--input-dir")?,
                            &path(&args, "--selection")?,
                            &lean,
                            &nanoda,
                            &output,
                            options,
                        )?,
                    }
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
                let report = corpus::select_seeds(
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
                "fetch" => corpus::fetch(
                    option(&args, "--base-url", corpus::DEFAULT_BASE)?,
                    args.get("--revision")
                        .map(|v| v.to_str().ok_or("invalid Arena revision"))
                        .transpose()?,
                    &path(&args, "--output-dir")?,
                )?,
                "import" => corpus::import(
                    &path(&args, "--results")?,
                    &path(&args, "--tests-archive")?,
                    &path(&args, "--source-archive")?,
                    &path(&args, "--output-dir")?,
                )?,
                _ => corpus::verify(&path(&args, "--input-dir")?)?,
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
                coverage::run(
                    &path(&args, "--input-dir")?,
                    &path(&args, "--llvm-bin")?,
                    &path(&args, "--output-dir")?,
                )?
            } else {
                let args = parse(args, &["--input-dir", "--coverage-dir"])?;
                coverage::analyze(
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
        _ => return Err(format!("unknown command: {mode}").into()),
    }
    Ok(())
}

use std::{collections::BTreeMap, env, time::Duration};

use libafl_llm::{
    Result,
    fuzz::{self, Config},
    mutator::Disposition,
    ollama,
};

const USAGE: &str = "\
Usage:
  libafl-llm fuzz --arm random|structured|minimal|typed --lean PATH --nanoda PATH
                  --con-leche PATH --llvm DIR --output NEW_DIR [--corpus DIR] [--group PREFIX]
                  [--intents LIST] [--requests N] [--seed N] [--grow true|false] [--model NAME]
                  [--ollama HOST:PORT] [--timeout-ms N]

fuzz: check the Arena seeds and oracle controls, then replace one local subterm per
request, check every new export with the official Lean kernel, Nanoda and con-leche,
and measure the official kernel's region coverage. Each request draws an intent
from --intents, a comma-separated list of same, near, boundary and cost.
--lean takes the lean executable from a KERNEL_COVERAGE build. --nanoda takes
nanoda_bin 0.4.33 at revision 7aa17cf. --con-leche takes the con-leche executable at
revision b46cb0e, which the runner calls with --verified --jobs=1. --llvm takes
the directory of the llvm-profdata and llvm-cov that match the Clang that built Lean.

Defaults: --corpus arena/corpus --group tutorial/ --intents same,near,boundary,cost
          --requests 100 --seed 1 --grow true --model gemma4:12b-it-q4_K_M
          --ollama 127.0.0.1:11434 --timeout-ms 10000";

fn main() {
    if let Err(error) = run(env::args().skip(1).collect()) {
        eprintln!("libafl-llm: {error}");
        std::process::exit(2);
    }
}

fn run(args: Vec<String>) -> Result<()> {
    let Some((command, rest)) = args.split_first() else {
        println!("{USAGE}");
        return Ok(());
    };
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    match command.as_str() {
        "fuzz" => {
            let flags = Flags::parse(
                rest,
                &[
                    "--arm",
                    "--lean",
                    "--nanoda",
                    "--con-leche",
                    "--llvm",
                    "--output",
                    "--corpus",
                    "--group",
                    "--intents",
                    "--requests",
                    "--seed",
                    "--grow",
                    "--model",
                    "--ollama",
                    "--timeout-ms",
                ],
            )?;
            let summary = fuzz::run(&Config {
                arm: flags.required("--arm")?.parse()?,
                lean: flags.required("--lean")?.into(),
                nanoda: flags.required("--nanoda")?.into(),
                con_leche: flags.required("--con-leche")?.into(),
                llvm: flags.required("--llvm")?.into(),
                output: flags.required("--output")?.into(),
                corpus: flags.or("--corpus", "arena/corpus").into(),
                group: flags.or("--group", "tutorial/").into(),
                intents: flags
                    .or("--intents", "same,near,boundary,cost")
                    .split(',')
                    .map(str::parse)
                    .collect::<std::result::Result<_, _>>()?,
                requests: flags.or("--requests", "100").parse()?,
                seed: flags.or("--seed", "1").parse()?,
                grow: flags.or("--grow", "true").parse()?,
                model: flags.or("--model", ollama::DEFAULT_MODEL).into(),
                ollama: flags.or("--ollama", ollama::DEFAULT_ADDRESS).into(),
                timeout: Duration::from_millis(flags.or("--timeout-ms", "10000").parse()?),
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
        _ => Err(format!("unknown command: {command} (see --help)").into()),
    }
}

/// `--flag value` pairs.
struct Flags(BTreeMap<String, String>);

impl Flags {
    fn parse(args: &[String], allowed: &[&str]) -> Result<Self> {
        let mut flags = BTreeMap::new();
        for pair in args.chunks(2) {
            let flag = &pair[0];
            if !allowed.contains(&flag.as_str()) {
                return Err(format!("unknown argument: {flag}").into());
            }
            let value = pair
                .get(1)
                .ok_or_else(|| format!("missing value after {flag}"))?;
            if flags.insert(flag.clone(), value.clone()).is_some() {
                return Err(format!("duplicate argument: {flag}").into());
            }
        }
        Ok(Self(flags))
    }

    fn required(&self, flag: &str) -> Result<&str> {
        let value = self.0.get(flag).map(String::as_str);
        value.ok_or_else(|| format!("{flag} is required").into())
    }

    fn or<'a>(&'a self, flag: &str, default: &'a str) -> &'a str {
        self.0.get(flag).map_or(default, String::as_str)
    }
}

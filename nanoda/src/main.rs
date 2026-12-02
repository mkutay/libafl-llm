use std::{io::Write, panic::AssertUnwindSafe, path::Path, process::ExitCode};

use nanoda_lib::util::Config;

fn stage(name: &str) {
    println!("NANODA_PROBE {name}");
    std::io::stdout().flush().expect("flush stage marker");
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--version" {
        println!("nanoda-probe 0.1.0 nanoda 7aa17cf6d5aca6a298db935f5a317076db2d1e25");
        return ExitCode::SUCCESS;
    }
    if args.len() != 1 {
        eprintln!("Usage: nanoda-probe CONFIG_JSON");
        return ExitCode::from(10);
    }
    let parsed = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let config = Config::try_from(Path::new(&args[0]))?;
        config.to_export_file()
    }));
    let file = match parsed {
        Ok(Ok((file, skipped))) if skipped.is_empty() => file,
        Ok(Ok((_, skipped))) => {
            eprintln!("Unexpected skipped axioms: {skipped:?}");
            return ExitCode::from(11);
        }
        Ok(Err(error)) => {
            eprintln!("{error}");
            return ExitCode::from(11);
        }
        Err(_) => return ExitCode::from(12),
    };
    stage("parsed");
    match std::panic::catch_unwind(AssertUnwindSafe(|| file.check_all_declars())) {
        Ok(()) => {
            stage("accepted");
            ExitCode::SUCCESS
        }
        Err(_) => {
            stage("checking_panic");
            ExitCode::from(20)
        }
    }
}

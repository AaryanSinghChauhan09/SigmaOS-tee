#![forbid(unsafe_code)]
use sigmaos_tee::{tee, TeeOpts};
use std::env;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "--version") {
        println!("Usage: tee [OPTION]... [FILE]...\n\nCopy standard input to each FILE, and also to standard output.\n\n  -a, --append        append to the given FILEs, do not overwrite\n  -i, --ignore-interrupts  ignore interrupt signals\n      --help        display this help and exit\n      --version     output version information and exit");
        return ExitCode::SUCCESS;
    }
    let mut o = TeeOpts::default();
    let mut files: Vec<String> = Vec::new();
    for a in &args {
        match a.as_str() {
            "-a" | "--append" => o.append = true,
            "-i" | "--ignore-interrupts" => {}
            s if s.starts_with('-') && s.len() > 1 => {
                let mut ok = true;
                for c in s[1..].chars() {
                    match c {
                        'a' => o.append = true,
                        'i' => {}
                        _ => ok = false,
                    }
                }
                if !ok {
                    eprintln!("tee: invalid option -- '{}'", &s[1..2]);
                    eprintln!("Try 'tee --help' for more information.");
                    return ExitCode::from(1);
                }
            }
            _ => files.push(a.clone()),
        }
    }
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let wanted: std::collections::HashSet<String> = files.iter().cloned().collect();
    match tee(stdin.lock(), &files, &o, &mut out) {
        Ok(done) => {
            for f in &wanted {
                if !done.contains(f) {
                    eprintln!("tee: {f}: Permission denied");
                    return ExitCode::from(1);
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            let _ = writeln!(io::stderr(), "tee: {e}");
            ExitCode::from(1)
        }
    }
}

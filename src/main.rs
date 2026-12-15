// SPDX-License-Identifier: GPL-3.0-or-later
//! CLI for the SigmaOS `tee` port — faithful to GNU coreutils tee:
//! permuting getopt "aip" + long options, --output-error[=MODE]
//! argmatch, quotef diagnostics, SIGPIPE-death emulation.
#![forbid(unsafe_code)]

use sigmaos_tee::{tee_files, OutputError, TeeFail, TeeOpts};
use std::env;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

fn prog() -> Vec<u8> {
    env::args_os()
        .next()
        .map(|s| {
            let b = s.as_bytes();
            match b.iter().rposition(|&c| c == b'/') {
                Some(i) => b[i + 1..].to_vec(),
                None => b.to_vec(),
            }
        })
        .unwrap_or_else(|| b"tee".to_vec())
}

const HELP_BODY: &str = r#"Copy standard input to each FILE, and also to standard output.

  -a, --append              append to the given FILEs, do not overwrite
  -i, --ignore-interrupts   ignore interrupt signals
  -p                        operate in a more appropriate MODE with pipes.
      --output-error[=MODE]   set behavior on write error.  See MODE below
      --help        display this help and exit
      --version     output version information and exit

MODE determines behavior with write errors on the outputs:
  warn           diagnose errors writing to any output
  warn-nopipe    diagnose errors writing to any output not a pipe
  exit           exit on error writing to any output
  exit-nopipe    exit on error writing to any output not a pipe
The default MODE for the -p option is 'warn-nopipe'.
With "nopipe" MODEs, exit immediately if all outputs become broken pipes.
The default operation when --output-error is not specified, is to
exit immediately on error writing to a pipe, and diagnose errors
writing to non pipe outputs.

GNU coreutils online help: <https://www.gnu.org/software/coreutils/>
Full documentation <https://www.gnu.org/software/coreutils/tee>
or available locally via: info '(coreutils) tee invocation'
"#;

fn help_text() -> String {
    let p = prog();
    let p = String::from_utf8_lossy(&p);
    with_translation_line(&format!("Usage: {p} [OPTION]... [FILE]...\n{HELP_BODY}"))
}

fn version() -> &'static str {
    "tee (GNU coreutils) 9.4\n\
Copyright (C) 2023 Free Software Foundation, Inc.\n\
License GPLv3+: GNU GPL version 3 or later <https://gnu.org/licenses/gpl.html>.\n\
This is free software: you are free to change and redistribute it.\n\
There is NO WARRANTY, to the extent permitted by law.\n\
\n\
Written by Mike Parker, Richard M. Stallman, and David MacKenzie.\n"
}

fn try_help() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"Try '");
    out.extend_from_slice(&prog());
    out.extend_from_slice(b" --help' for more information.\n");
    out
}

fn opt_fail(msg: &[u8]) -> ExitCode {
    let mut err = io::stderr().lock();
    let p = prog();
    let _ = err.write_all(&p);
    let _ = err.write_all(b": ");
    let _ = err.write_all(msg);
    let _ = err.write_all(b"\n");
    let _ = err.write_all(&try_help());
    ExitCode::FAILURE
}

// ---- locale helpers for the conditional --help line ----

fn lc_messages_is_en() -> bool {
    let candidate = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_else(|| "C".to_string());
    candidate.starts_with("en_") && locale_installed(&candidate)
}

fn locale_installed(name: &str) -> bool {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let list = LIST.get_or_init(|| {
        std::process::Command::new("locale")
            .arg("-a")
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    });
    let want = split_locale(name);
    list.iter()
        .map(|e| split_locale(e.trim()))
        .any(|(l, c)| l == want.0 && c == want.1)
}

fn split_locale(name: &str) -> (String, String) {
    match name.split_once('.') {
        Some((l, c)) => (l.to_string(), normalize_codeset(c)),
        None => (name.to_string(), String::new()),
    }
}

fn normalize_codeset(codeset: &str) -> String {
    codeset
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn with_translation_line(help: &str) -> String {
    if lc_messages_is_en() {
        return help.to_string();
    }
    const ANCHOR: &str = "GNU coreutils online help: <https://www.gnu.org/software/coreutils/>\n";
    help.replacen(
        ANCHOR,
        &format!("{ANCHOR}Report any translation bugs to <https://translationproject.org/team/>\n"),
        1,
    )
}

// ---- option parsing: permuting getopt "aip" + long options ----

const LONG_OPTS: &[(&str, u8, bool)] = &[
    // (name, short-equiv or 0, takes_arg)
    ("append", b'a', false),
    ("ignore-interrupts", b'i', false),
    ("output-error", b'p', true), // optional_argument
    ("help", 0, false),
    ("version", 0, false),
];

const MODES: &[(&str, OutputError)] = &[
    ("warn", OutputError::Warn),
    ("warn-nopipe", OutputError::WarnNopipe),
    ("exit", OutputError::Exit),
    ("exit-nopipe", OutputError::ExitNopipe),
];

struct Parsed {
    opts: TeeOpts,
    files: Vec<Vec<u8>>,
}

/// argmatch for --output-error: exact or unique-prefix? GNU argmatch
/// accepts exact strings only (no prefix matching for these).
fn argmatch_mode(arg: &[u8]) -> Result<OutputError, Vec<u8>> {
    // argmatch(): exact match wins, else unambiguous prefix.
    for (name, m) in MODES {
        if arg == name.as_bytes() {
            return Ok(*m);
        }
    }
    let matches: Vec<&(&str, OutputError)> = MODES
        .iter()
        .filter(|(name, _)| name.as_bytes().starts_with(arg))
        .collect();
    if matches.len() == 1 {
        return Ok(matches[0].1);
    }
    // GNU argmatch error + valid-args list + try-help, exit 1
    let mut m = Vec::new();
    m.extend_from_slice(if matches.is_empty() {
        b"invalid argument "
    } else {
        b"ambiguous argument "
    });
    m.extend_from_slice(&quote_locale_pub(arg));
    m.extend_from_slice(b" for ");
    m.extend_from_slice(&quote_locale_pub(b"--output-error"));
    m.extend_from_slice(b"\nValid arguments are:\n");
    for (i, (name, _)) in MODES.iter().enumerate() {
        m.extend_from_slice(b"  - ");
        m.extend_from_slice(&quote_locale_pub(name.as_bytes()));
        if i + 1 < MODES.len() {
            m.push(b'\n');
        }
    }
    Err(m)
}

/// locale quoting for argmatch diagnostics (quote() in argmatch.c).
fn quote_locale_pub(arg: &[u8]) -> Vec<u8> {
    sigmaos_tee::quote_locale(arg)
}

fn parse(args: &[Vec<u8>]) -> Result<Parsed, ExitCode> {
    let mut opts = TeeOpts::default();
    let mut files: Vec<Vec<u8>> = Vec::new();
    let mut i = 0usize;
    let n = args.len();
    // permuting getopt: options and operands interleave; non-options
    // are collected and option processing continues.
    while i < n {
        let a = &args[i];
        if a.len() >= 2 && a[0] == b'-' {
            if a.len() == 2 && a[1] == b'-' {
                // "--": end of options; rest are operands
                files.extend(args[i + 1..].iter().cloned());
                break;
            }
            if a.len() > 2 && a[1] == b'-' {
                // long option, unique-prefix
                let body = &a[2..];
                let eq = body.iter().position(|&c| c == b'=');
                let name = match eq {
                    Some(p) => &body[..p],
                    None => body,
                };
                let attached = eq.map(|p| body[p + 1..].to_vec());
                let matches: Vec<&'static str> = LONG_OPTS
                    .iter()
                    .map(|(l, _, _)| *l)
                    .filter(|l| l.as_bytes().starts_with(name))
                    .collect();
                if matches.is_empty() {
                    let mut m = Vec::new();
                    m.extend_from_slice(b"unrecognized option '--");
                    m.extend_from_slice(name);
                    m.push(b'\'');
                    return Err(opt_fail(&m));
                }
                if matches.len() > 1 {
                    let mut m = Vec::new();
                    m.extend_from_slice(b"option '--");
                    m.extend_from_slice(name);
                    m.extend_from_slice(b"' is ambiguous");
                    for mm in &matches {
                        m.extend_from_slice(b"; possibilities: '--");
                        m.extend_from_slice(mm.as_bytes());
                        m.push(b'\'');
                    }
                    return Err(opt_fail(&m));
                }
                let lname = matches[0];
                match lname {
                    "help" => {
                        if attached.is_some() {
                            return Err(opt_fail(b"option '--help' doesn't allow an argument"));
                        }
                        print!("{}", help_text());
                        return Err(ExitCode::SUCCESS);
                    }
                    "version" => {
                        if attached.is_some() {
                            return Err(opt_fail(b"option '--version' doesn't allow an argument"));
                        }
                        print!("{}", version());
                        return Err(ExitCode::SUCCESS);
                    }
                    "append" | "ignore-interrupts" => {
                        if attached.is_some() {
                            let mut m = Vec::new();
                            m.extend_from_slice(
                                format!("option '--{}' doesn't allow an argument", lname)
                                    .as_bytes(),
                            );
                            return Err(opt_fail(&m));
                        }
                        if lname == "append" {
                            opts.append = true;
                        } else {
                            opts.ignore_interrupts = true;
                        }
                        i += 1;
                    }
                    "output-error" => {
                        // optional_argument: only '=' attached counts
                        match attached {
                            Some(v) => match argmatch_mode(&v) {
                                Ok(m) => {
                                    opts.output_error = m;
                                }
                                Err(m) => return Err(opt_fail(&m)),
                            },
                            None => {
                                opts.output_error = OutputError::WarnNopipe;
                            }
                        }
                        i += 1;
                    }
                    _ => unreachable!(),
                }
            } else {
                // short option cluster "aip"
                let mut j = 1usize;
                while j < a.len() {
                    let c = a[j];
                    match c {
                        b'a' => opts.append = true,
                        b'i' => opts.ignore_interrupts = true,
                        b'p' => {
                            // -p takes NO argument (warn-nopipe); any
                            // attached text is parsed as more short opts.
                            opts.output_error = OutputError::WarnNopipe;
                        }
                        _ => {
                            let mut m = Vec::new();
                            m.extend_from_slice(
                                format!("invalid option -- '{}'", c as char).as_bytes(),
                            );
                            return Err(opt_fail(&m));
                        }
                    }
                    j += 1;
                }
                i += 1;
            }
        } else {
            files.push(a.clone());
            i += 1;
        }
    }
    Ok(Parsed { opts, files })
}

fn main() -> ExitCode {
    let args: Vec<Vec<u8>> = env::args_os()
        .skip(1)
        .map(|a| a.as_bytes().to_vec())
        .collect();
    let parsed = match parse(&args) {
        Ok(p) => p,
        Err(code) => return code,
    };

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = stdin.lock();
    let mut out = stdout.lock();
    let mut err = io::stderr().lock();

    match tee_files(
        &mut input,
        &parsed.files,
        &parsed.opts,
        &prog(),
        &mut out,
        &mut err,
    ) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(TeeFail::SigpipeDeath) => {
            // real tee dies of SIGPIPE (exit status 141)
            ExitCode::from(141)
        }
    }
}

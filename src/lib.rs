// SPDX-License-Identifier: GPL-3.0-or-later
//! tee — faithful port of GNU coreutils tee.c: unbuffered fan-out of
//! stdin to stdout and files, -a/-i/-p/--output-error modes, quotef
//! diagnostics, and GNU-exact exit statuses.
#![forbid(unsafe_code)]

use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::sync::OnceLock;

// ------------------------------------------------------------------
// quotearg: faithful port of gnulib quotearg (quotef/quoteaf/quote_locale)
// ------------------------------------------------------------------
// ------------------------------------------------------------------
// quotearg: faithful port of gnulib quotearg (quotef/quoteaf/quote_locale)
// ------------------------------------------------------------------
// Locale detection (gnulib gettext_quote / MB_CUR_MAX)
// ------------------------------------------------------------------

/// Whether the locale codeset is UTF-8 (single-byte locales get ''
/// quotes and per-byte isprint checks, like MB_CUR_MAX == 1).
pub fn is_utf8_locale() -> bool {
    static UTF8: OnceLock<bool> = OnceLock::new();
    *UTF8.get_or_init(|| {
        // gnulib resolves the codeset via setlocale(LC_ALL, "") +
        // nl_langinfo(CODESET); locale names like "en_IN" carry no
        // codeset suffix yet resolve to UTF-8 through the locale
        // archive, so ask `locale charmap` when available and fall
        // back to the environment otherwise.
        if let Ok(out) = std::process::Command::new("locale")
            .arg("charmap")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        {
            if out.status.success() {
                let cs = String::from_utf8_lossy(&out.stdout).to_ascii_uppercase();
                let cs = cs.trim();
                if cs.contains("UTF-8") || cs.contains("UTF8") {
                    return true;
                }
                if !cs.is_empty() {
                    return false;
                }
            }
        }
        for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
            if let Ok(v) = std::env::var(var) {
                if v.is_empty() {
                    continue;
                }
                let u = v.to_ascii_uppercase();
                return u.contains("UTF-8") || u.contains("UTF8");
            }
        }
        false
    })
}

fn unibyte_locale() -> bool {
    !is_utf8_locale()
}

// ------------------------------------------------------------------
// quotearg: faithful port of quotearg_buffer_restyled for the styles
// pathchk needs (shell_escape+colon, shell_escape_always, locale).
// ------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum QStyle {
    /// Resolved shell_always_quoting_style (all shell styles resolve
    /// to this inside quotearg_buffer_restyled).
    ShellAlways,
    /// c_quoting_style (single-quote restyle).
    CQuote,
    /// locale_quoting_style.
    Locale,
}

struct QState {
    out: Vec<u8>,
    elide: bool,
    style: QStyle,
    escaping: bool,
    pending_shell_escape_end: bool,
    encountered_single_quote: bool,
    all_compat: bool,
    unibyte: bool,
    qtt_colon: bool,
}

impl QState {
    #[inline]
    fn store(&mut self, c: u8) {
        self.out.push(c);
    }

    /// START_ESC — Err means C `goto force_outer_quoting_style`.
    fn start_esc(&mut self) -> Result<(), ()> {
        if self.elide {
            return Err(());
        }
        self.escaping = true;
        if self.style == QStyle::ShellAlways && !self.pending_shell_escape_end {
            self.store(b'\'');
            self.store(b'$');
            self.store(b'\'');
            self.pending_shell_escape_end = true;
        }
        self.store(b'\\');
        Ok(())
    }

    /// END_ESC — runs before every store_c.
    fn end_esc(&mut self) {
        if self.pending_shell_escape_end && !self.escaping {
            self.store(b'\'');
            self.store(b'\'');
            self.pending_shell_escape_end = false;
        }
    }
}

/// UTF-8 quote marks for locale_quoting_style (gettext_quote fallback).
fn locale_quotes() -> (&'static [u8], &'static [u8]) {
    if is_utf8_locale() {
        ("\u{2018}".as_bytes(), "\u{2019}".as_bytes())
    } else {
        (b"'", b"'")
    }
}

/// scan one char / multibyte sequence: (length, printable)
fn scan_mb(arg: &[u8], i: usize, unibyte: bool) -> (usize, bool) {
    if unibyte {
        let c = arg[i];
        return (1, (0x20..=0x7e).contains(&c));
    }
    let rest = &arg[i..];
    match std::str::from_utf8(rest) {
        Ok(s) => {
            let ch = s.chars().next().unwrap();
            (ch.len_utf8(), is_c32print(ch))
        }
        Err(e) => {
            let v = e.valid_up_to();
            if v > 0 {
                let ch = std::str::from_utf8(&rest[..v])
                    .unwrap()
                    .chars()
                    .next()
                    .unwrap();
                (ch.len_utf8(), is_c32print(ch))
            } else {
                (1, false)
            }
        }
    }
}

/// gnulib c32isprint on glibc/Linux resolves to the system iswprint(3)
/// under the (already set) locale.
fn is_c32print(ch: char) -> bool {
    !ch.is_control()
}

/// Result of one quotearg_buffer_restyled pass: output bytes plus the
/// state variables that persist across C's `goto process_input`
/// re-run (pending_shell_escape_end, encountered_single_quote,
/// all_c_and_shell_quote_compat are declared before the label in
/// coreutils 9.4's quotearg.c and therefore carry over).
#[derive(Default)]
pub struct QResult {
    out: Vec<u8>,
    pending_end: bool,
    all_compat: bool,
    encountered_sq: bool,
}

/// One pass of quotearg_buffer_restyled.
/// `pending0` seeds pending_shell_escape_end (nonzero only on the
/// C-faithful re-run after the single-quote scan pass).
/// Err(()) == C `goto force_outer_quoting_style`.
fn quotearg_pass(
    arg: &[u8],
    elide: bool,
    style: QStyle,
    qtt_colon: bool,
    pending0: bool,
) -> Result<QResult, ()> {
    let n = arg.len();
    let (left_quote, right_quote) = if style == QStyle::Locale {
        locale_quotes()
    } else {
        (&b"'"[..], &b"'"[..])
    };
    // quote_string: c/shell styles use "'" (shell) or "\"" (c);
    // locale uses right_quote.
    let quote_string: &[u8] = match style {
        QStyle::CQuote => b"\"",
        QStyle::Locale => right_quote,
        _ => b"'",
    };
    // is_shell: C `quoting_style == shell_always_quoting_style` after
    // style resolution — true for both ShellAlways and CQuote? No:
    // CQuote is the literal c_quoting_style, not shell_always.
    let is_shell = style == QStyle::ShellAlways;

    let mut q = QState {
        out: Vec::new(),
        elide,
        style,
        escaping: false,
        pending_shell_escape_end: pending0,
        encountered_single_quote: false,
        all_compat: true,
        unibyte: unibyte_locale(),
        qtt_colon,
    };

    // ---- style-resolution switch ----
    match style {
        QStyle::CQuote => {
            if !elide {
                q.store(b'"');
            }
        }
        QStyle::Locale => {
            if !elide {
                for &b in left_quote {
                    q.store(b);
                }
            }
        }
        QStyle::ShellAlways => {
            if !elide {
                q.store(b'\'');
            }
        }
    }

    let mut i = 0usize;
    while i < n {
        q.escaping = false;
        let mut is_right_quote = false;
        // backslash_escapes && style != shell_always && quote_string_len
        // && memeq(arg+i, quote_string)
        if style != QStyle::ShellAlways
            && !quote_string.is_empty()
            && arg[i..].starts_with(quote_string)
        {
            if elide {
                return Err(());
            }
            is_right_quote = true;
        }

        let c = arg[i];
        let mut compat = false;
        let mut esc: Option<u8> = None;
        let mut mb: Option<(usize, bool)> = None;
        let mut pre: Option<&'static [u8]> = None;

        match c {
            0 => {
                q.start_esc()?;
                if style != QStyle::ShellAlways && i + 1 < n && arg[i + 1].is_ascii_digit() {
                    q.store(b'0');
                    q.store(b'0');
                }
                // c = '0' → store_c stores '0' after the escape prefix
                q.end_esc();
                q.store(b'0');
                if !compat {
                    q.all_compat = false;
                }
                i += 1;
                continue;
            }
            b'?' => {
                // trigraph split only for c_quoting_style with
                // QA_SPLIT_TRIGRAPHS — never set for our callers.
                if is_shell && elide {
                    return Err(());
                }
            }
            0x07 => esc = Some(b'a'),
            0x08 => esc = Some(b'b'),
            0x0c => esc = Some(b'f'),
            b'\n' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b'n');
            }
            b'\r' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b'r');
            }
            b'\t' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b't');
            }
            0x0b => esc = Some(b'v'),
            b'\\' => {
                if is_shell {
                    if elide {
                        return Err(());
                    }
                    // goto store_c: raw backslash
                } else {
                    esc = Some(b'\\');
                }
            }
            b'{' | b'}' => {
                if n == 1 {
                    // isolated → falls into #/~ group → i==0 →
                    // space/special group
                    compat = true;
                    if is_shell && elide {
                        return Err(());
                    }
                }
            }
            b'#' | b'~' => {
                if i == 0 {
                    compat = true;
                    if is_shell && elide {
                        return Err(());
                    }
                }
            }
            b' ' => {
                compat = true;
                if is_shell && elide {
                    return Err(());
                }
            }
            b'!' | b'"' | b'$' | b'&' | b'(' | b')' | b'*' | b';' | b'<' | b'=' | b'>' | b'['
            | b'^' | b'`' | b'|' => {
                if is_shell && elide {
                    return Err(());
                }
            }
            b'\'' => {
                q.encountered_single_quote = true;
                compat = true;
                if is_shell {
                    if elide {
                        return Err(());
                    }
                    pre = Some(b"'\\'");
                    q.pending_shell_escape_end = false;
                }
            }
            b'%'
            | b'+'
            | b','
            | b'-'
            | b'.'
            | b'/'
            | b'0'..=b'9'
            | b'A'..=b'Z'
            | b']'
            | b'_'
            | b'a'..=b'z'
            | b':' => {
                compat = true;
            }
            _ => {
                mb = Some(scan_mb(arg, i, q.unibyte));
            }
        }

        if let Some((m, printable)) = mb {
            compat = printable;
            if 1 < m || (!printable) {
                // multibyte sequence or unprintable unibyte char
                let ilim = i + m;
                let mut j = i;
                let mut cc = arg[j];
                loop {
                    if !printable {
                        q.start_esc()?;
                        q.store(b'0' + (cc >> 6));
                        q.store(b'0' + ((cc >> 3) & 7));
                        cc = b'0' + (cc & 7);
                    } else if is_right_quote {
                        q.store(b'\\');
                        is_right_quote = false;
                    }
                    if ilim <= j + 1 {
                        break;
                    }
                    q.end_esc();
                    q.store(cc);
                    j += 1;
                    cc = arg[j];
                }
                q.end_esc();
                q.store(cc);
                if !compat {
                    q.all_compat = false;
                }
                i = j + 1;
                continue;
            }
        }

        // quote_these_too escape: consulted when
        // ((backslash_escapes && style != shell_always) || elide)
        // && quote_these_too && bit(c).  backslash_escapes and
        // quote_string_len are always true for our styles; only ':'
        // is ever flagged.
        if !is_right_quote && (!is_shell || elide) && q.qtt_colon && c == b':' {
            q.start_esc()?;
            q.end_esc();
            q.store(b':');
            if !compat {
                q.all_compat = false;
            }
            i += 1;
            continue;
        }

        if let Some(p) = pre {
            for &b in p {
                q.store(b);
            }
        }
        if esc.is_some() {
            q.start_esc()?;
        }
        q.end_esc();
        q.store(esc.unwrap_or(c));
        if !compat {
            q.all_compat = false;
        }
        i += 1;
    }

    if q.out.is_empty() && is_shell && elide {
        return Err(());
    }

    // closing quote_string
    if !elide {
        for &b in quote_string {
            q.store(b);
        }
    }
    Ok(QResult {
        out: q.out,
        pending_end: q.pending_shell_escape_end,
        all_compat: q.all_compat,
        encountered_sq: q.encountered_single_quote,
    })
}

/// Non-elide shell_always pass with the C-faithful single-quote
/// handling: a scan pass detects whether every character is compatible
/// with both C and shell quoting; if so the result is restyled to
/// c_quoting_style, otherwise the pass re-runs with
/// pending_shell_escape_end carried over from the scan.
fn quotearg_shell_full(arg: &[u8], qtt_colon: bool) -> Vec<u8> {
    let r = quotearg_pass(arg, false, QStyle::ShellAlways, qtt_colon, false).unwrap_or_default();
    if !r.encountered_sq {
        return r.out;
    }
    if r.all_compat {
        return quotearg_pass(arg, false, QStyle::CQuote, qtt_colon, false)
            .map(|x| x.out)
            .unwrap_or_default();
    }
    quotearg_pass(arg, false, QStyle::ShellAlways, qtt_colon, r.pending_end)
        .map(|x| x.out)
        .unwrap_or_default()
}

/// quotef(): shell-escape quoting with ':' in quote_these_too.
/// Used for file-name diagnostics (coreutils quotef).
pub fn quotef(name: &[u8]) -> Vec<u8> {
    match quotearg_pass(name, true, QStyle::ShellAlways, true, false) {
        Ok(v) => v.out,
        Err(()) => quotearg_shell_full(name, false),
    }
}

/// quoteaf(): shell_escape_always_quoting_style — always '…' quoted,
/// restyled to "…" when a single quote is the only problem.
pub fn quoteaf(name: &[u8]) -> Vec<u8> {
    quotearg_shell_full(name, false)
}

/// quote(): locale_quoting_style — always quoted, C-style escapes.
pub fn quote_locale(name: &[u8]) -> Vec<u8> {
    quotearg_pass(name, false, QStyle::Locale, false, false)
        .map(|x| x.out)
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// tee engine (tee_files in tee.c)
// ---------------------------------------------------------------------------

/// Behavior on write error (enum output_error in tee.c).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputError {
    /// Default: die on SIGPIPE (modeled as Err(Epipe) -> exit 141).
    Sigpipe,
    Warn,
    WarnNopipe,
    Exit,
    ExitNopipe,
}

#[derive(Debug, Clone)]
pub struct TeeOpts {
    pub append: bool,
    pub ignore_interrupts: bool,
    pub output_error: OutputError,
}

impl Default for TeeOpts {
    fn default() -> Self {
        Self {
            append: false,
            ignore_interrupts: false,
            output_error: OutputError::Sigpipe,
        }
    }
}

/// Why the run ended abnormally.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeeFail {
    /// Write hit EPIPE while SIGPIPE was the operative disposition —
    /// the real process dies of signal 13 before write() returns.
    SigpipeDeath,
}

fn errno_text(e: &io::Error) -> Vec<u8> {
    let s = e.to_string();
    // strip Rust's " (os error N)" suffix to match strerror(3)
    match s.rfind(" (os error") {
        Some(i) => s.as_bytes()[..i].to_vec(),
        None => s.into_bytes(),
    }
}

fn diag<W: Write>(err: &mut W, prog: &[u8], msg: &[u8]) {
    let _ = err.write_all(prog);
    let _ = err.write_all(b": ");
    let _ = err.write_all(msg);
    let _ = err.write_all(b"\n");
}

fn open_error<W: Write>(err: &mut W, prog: &[u8], name: &[u8], e: &io::Error) {
    let mut m = quotef(name);
    m.extend_from_slice(b": ");
    m.extend_from_slice(&errno_text(e));
    diag(err, prog, &m);
}

struct Out {
    name: Vec<u8>, // files[i] bytes; stdout uses b"standard output"
    file: Option<Box<dyn Write>>,
    is_stdout: bool,
    last_errno: i32,
    last_error: Option<io::Error>,
}

/// fail_output(): drop a failed output; report per mode.
/// Returns (reportable_error, exit_now).
fn fail_output(o: &mut Out, err: &mut impl Write, prog: &[u8], mode: OutputError) -> (bool, bool) {
    let w_errno = o.last_errno;
    let is_epipe = w_errno == 32; // EPIPE
    let fail = !is_epipe || mode == OutputError::Exit || mode == OutputError::Warn;
    let mut reported = false;
    if fail {
        let mut m = quotef(&o.name);
        m.extend_from_slice(b": ");
        m.extend_from_slice(&errno_text(
            &o.last_error
                .take()
                .unwrap_or_else(|| io::Error::from_raw_os_error(w_errno)),
        ));
        diag(err, prog, &m);
        reported = true;
    }
    o.file = None;
    let exit_now = fail && (mode == OutputError::Exit || mode == OutputError::ExitNopipe);
    (reported, exit_now)
}

/// tee_files(): fan stdin out to stdout + files.
/// `prog` is argv[0] basename for diagnostics. `files` are raw path bytes
/// ("-" is a literal filename, NOT stdin, per POSIX).
/// Returns Ok(ok) on normal completion or Err(TeeFail) for SIGPIPE death.
pub fn tee_files<R: Read, W: Write, E: Write>(
    input: &mut R,
    files: &[Vec<u8>],
    opts: &TeeOpts,
    prog: &[u8],
    stdout: &mut W,
    err: &mut E,
) -> Result<bool, TeeFail> {
    let mode = opts.output_error;
    let fatal_open = mode == OutputError::Exit || mode == OutputError::ExitNopipe;

    let mut outputs: Vec<Out> = Vec::with_capacity(files.len() + 1);
    outputs.push(Out {
        name: b"standard output".to_vec(),
        file: None, // stdout handled separately
        is_stdout: true,
        last_errno: 0,
        last_error: None,
    });
    let mut ok = true;
    let mut n_outputs = 1usize;

    // Open all files up front (GNU opens before reading anything).
    for f in files {
        let path = std::path::Path::new(std::ffi::OsStr::from_bytes(f));
        let res = OpenOptions::new()
            .write(true)
            .create(true)
            .append(opts.append)
            .truncate(!opts.append)
            .open(path);
        match res {
            Ok(h) => {
                outputs.push(Out {
                    name: f.clone(),
                    file: Some(Box::new(h)),
                    is_stdout: false,
                    last_errno: 0,
                    last_error: None,
                });
                n_outputs += 1;
            }
            Err(e) => {
                if fatal_open {
                    open_error(err, prog, f, &e);
                    return Ok(false); // GNU exits(1) here; stdout had no output yet
                }
                open_error(err, prog, f, &e);
                ok = false;
            }
        }
    }

    let mut buf = [0u8; 8192]; // BUFSIZ
    let mut stdin_eof = false;
    while n_outputs > 0 && !stdin_eof {
        let n = match input.read(&mut buf) {
            Ok(0) => {
                stdin_eof = true;
                continue;
            }
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                // "read error" diagnostic
                let mut m = b"read error: ".to_vec();
                m.extend_from_slice(&errno_text(&e));
                diag(err, prog, &m);
                ok = false;
                break;
            }
        };
        let chunk = &buf[..n];
        // stdout first (descriptors[0]), then files in order
        for o in outputs.iter_mut() {
            if o.file.is_none() && !o.is_stdout {
                continue; // dead or never-opened file
            }
            if o.is_stdout {
                match stdout.write_all(chunk).and_then(|_| stdout.flush()) {
                    Ok(()) => {}
                    Err(e) => {
                        let en = e.raw_os_error().unwrap_or(0);
                        if en == 32 && mode == OutputError::Sigpipe {
                            return Err(TeeFail::SigpipeDeath);
                        }
                        o.last_errno = en;
                        o.last_error = Some(e);
                        let (rep, exit_now) = fail_output(o, err, prog, mode);
                        if rep {
                            ok = false;
                        }
                        if exit_now {
                            return Ok(false);
                        }
                        n_outputs -= 1;
                    }
                }
            } else if let Some(mut h) = o.file.take() {
                match h.write_all(chunk) {
                    Ok(()) => o.file = Some(h),
                    Err(e) => {
                        let en = e.raw_os_error().unwrap_or(0);
                        if en == 32 && mode == OutputError::Sigpipe {
                            return Err(TeeFail::SigpipeDeath);
                        }
                        o.last_errno = en;
                        o.last_error = Some(e);
                        let (rep, exit_now) = fail_output(o, err, prog, mode);
                        if rep {
                            ok = false;
                        }
                        if exit_now {
                            return Ok(false);
                        }
                        n_outputs -= 1;
                    }
                }
            }
        }
    }

    // Close files; report fclose errors (stdout is not closed).
    for o in outputs.iter_mut().skip(1) {
        if let Some(mut h) = o.file.take() {
            if let Err(e) = h.flush().and_then(|_| h.flush()) {
                // File writes are unbuffered; flush is a no-op but keep
                // the close path for parity.
                let _ = e;
            }
            // real close happens on drop; Rust File close errors are
            // not observable through Drop, so nothing to report.
        }
    }
    Ok(ok)
}

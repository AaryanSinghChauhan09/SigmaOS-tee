use pretty_assertions::assert_eq;
use sigmaos_tee::{tee_files, TeeOpts};
use std::fs;
use std::io::Cursor;

fn run(input: &[u8], files: &[Vec<u8>], opts: &TeeOpts) -> (Vec<u8>, Vec<u8>, bool) {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let ok = tee_files(
        &mut Cursor::new(input.to_vec()),
        files,
        opts,
        b"printf",
        &mut stdout,
        &mut stderr,
    )
    .unwrap();
    (stdout, stderr, ok)
}

#[test]
fn writes_stdout_and_file() {
    let dir = std::env::temp_dir().join(format!("sigtee-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let f = dir.join("out.txt");
    let (stdout, stderr, ok) = run(
        b"hello\n",
        &[f.to_string_lossy().as_bytes().to_vec()],
        &TeeOpts::default(),
    );
    assert!(ok);
    assert!(stderr.is_empty());
    assert_eq!(String::from_utf8(stdout).unwrap(), "hello\n");
    assert_eq!(fs::read_to_string(&f).unwrap(), "hello\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn append_mode() {
    let dir = std::env::temp_dir().join(format!("sigtee2-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let f = dir.join("out.txt");
    fs::write(&f, b"old\n").unwrap();
    let (stdout, _, ok) = run(
        b"new\n",
        &[f.to_string_lossy().as_bytes().to_vec()],
        &TeeOpts {
            append: true,
            ..TeeOpts::default()
        },
    );
    assert!(ok);
    assert_eq!(String::from_utf8(stdout).unwrap(), "new\n");
    assert_eq!(fs::read_to_string(&f).unwrap(), "old\nnew\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn multiple_files_and_empty_input() {
    let dir = std::env::temp_dir().join(format!("sigtee3-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let f1 = dir.join("a");
    let f2 = dir.join("b");
    let files = vec![
        f1.to_string_lossy().as_bytes().to_vec(),
        f2.to_string_lossy().as_bytes().to_vec(),
    ];
    let (stdout, _, ok) = run(b"x\ny\n", &files, &TeeOpts::default());
    assert!(ok);
    assert_eq!(String::from_utf8(stdout).unwrap(), "x\ny\n");
    assert_eq!(fs::read_to_string(&f1).unwrap(), "x\ny\n");
    assert_eq!(fs::read_to_string(&f2).unwrap(), "x\ny\n");

    // empty input still opens (truncates) the files
    let (stdout, _, ok) = run(b"", &files, &TeeOpts::default());
    assert!(ok);
    assert!(stdout.is_empty());
    assert_eq!(fs::read_to_string(&f1).unwrap(), "");
    let _ = fs::remove_dir_all(&dir);
}

// ---- binary-level differential tests vs GNU tee ----

use std::io::Write;
use std::process::{Command, Stdio};

fn our_bin() -> &'static str {
    env!("CARGO_BIN_EXE_tee")
}

/// Run both binaries through a `tee`-named symlink so argv[0] matches,
/// and compare stdout/stderr/exit code.
fn diff_case(args: &[&str], input: &[u8], cwd: &std::path::Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let run = |prog: &str| -> (Vec<u8>, Vec<u8>, i32) {
        let mut c = Command::new(prog)
            .arg0("tee")
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        c.stdin.as_mut().unwrap().write_all(input).ok();
        let out = c.wait_with_output().unwrap();
        (out.stdout, out.stderr, out.status.code().unwrap_or(-1))
    };
    let g = run("/usr/bin/tee");
    let o = run(our_bin());
    if g != o {
        return Err(format!(
            "args={args:?}\n  gnu: out={:?} err={:?} rc={}\n  our: out={:?} err={:?} rc={}",
            String::from_utf8_lossy(&g.0),
            String::from_utf8_lossy(&g.1),
            g.2,
            String::from_utf8_lossy(&o.0),
            String::from_utf8_lossy(&o.1),
            o.2
        ));
    }
    Ok(())
}

#[test]
fn differential_basic_and_options() {
    let dir = std::env::temp_dir().join(format!("sigteediff-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let mut cases_vec: Vec<(&[&str], &[u8])> = vec![
        (&[], b"hello\nworld\n"),
        (&["-a"], b"x\n"),
        (&["--append"], b"x\n"),
        (&["-i", "--ignore-interrupts"], b"x\n"),
        (&["-p"], b"x\n"),
        (&["--output-error"], b"x\n"),
        (&["--output-error=warn"], b"x\n"),
        (&["--output-error=warn-nopipe"], b"x\n"),
        (&["--output-error=exit"], b"x\n"),
        (&["--output-error=exit-nopipe"], b"x\n"),
        (&["-p", "--output-error=warn"], b"x\n"),
        (&["f1", "f2", "f3"], b"data\n"),
        (&["-"], b"dash\n"),
        (&["a b"], b"sp\n"),
        (&[], b""),
        (&["--help"], b""),
        (&["--version"], b""),
        (&["-z"], b""),
        (&["--bogus"], b""),
        (&["--output-error=bogus"], b""),
        (&["--output-error"], b""),
        (&["nonexistent-dir/f"], b"x\n"),
        (&["-a", "-i", "-p", "f1"], b"y\n"),
        (&["--", "-weird"], b"z\n"),
        (&["f1", "--append", "f2"], b"perm\n"),
        (&["-ip", "f1"], b"c\n"),
        (&["-ai"], b"c\n"),
        (&["--help=x"], b""),
        (&["--version=x"], b""),
        (&["--append=x"], b""),
        (&["-p", "f1"], b"d\n"),
        (&["--output-error", "f1"], b"d\n"),
    ];
    if std::path::Path::new("/dev/full").exists() {
        for extra in [
            (&["/dev/full"][..], &b"e\n"[..]),
            (&["-p", "/dev/full"][..], &b"e\n"[..]),
            (&["--output-error=warn", "/dev/full"][..], &b"e\n"[..]),
            (
                &["--output-error=warn-nopipe", "/dev/full"][..],
                &b"e\n"[..],
            ),
            (&["--output-error=exit", "/dev/full"][..], &b"e\n"[..]),
            (
                &["--output-error=exit-nopipe", "/dev/full"][..],
                &b"e\n"[..],
            ),
        ] {
            cases_vec.push(extra);
        }
    }
    let mut fails = Vec::new();
    for (ci, (args, input)) in cases_vec.iter().enumerate() {
        // fresh cwd per case so file operands don't collide
        let case_dir = dir.join(format!("c{ci}"));
        let _ = fs::remove_dir_all(&case_dir);
        fs::create_dir_all(&case_dir).unwrap();
        if let Err(e) = diff_case(args, input, &case_dir) {
            fails.push(e);
        }
    }
    let _ = fs::remove_dir_all(&dir);
    assert!(
        fails.is_empty(),
        "{} diffs:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

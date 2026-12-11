use pretty_assertions::assert_eq;
use sigmaos_tee::{tee, TeeOpts};
use std::fs;
use std::io::Cursor;

#[test]
fn writes_stdout_and_file() {
    let dir = std::env::temp_dir().join(format!("sigtee-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let f = dir.join("out.txt");
    let mut stdout = Vec::new();
    let done = tee(
        Cursor::new(b"hello\n".to_vec()),
        &[f.to_string_lossy().into()],
        &TeeOpts::default(),
        &mut stdout,
    )
    .unwrap();
    assert_eq!(String::from_utf8(stdout).unwrap(), "hello\n");
    assert_eq!(fs::read_to_string(&f).unwrap(), "hello\n");
    assert_eq!(done.len(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn append_mode() {
    let dir = std::env::temp_dir().join(format!("sigtee2-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let f = dir.join("out.txt");
    fs::write(&f, b"old\n").unwrap();
    let mut stdout = Vec::new();
    tee(
        Cursor::new(b"new\n".to_vec()),
        &[f.to_string_lossy().into()],
        &TeeOpts { append: true },
        &mut stdout,
    )
    .unwrap();
    assert_eq!(fs::read_to_string(&f).unwrap(), "old\nnew\n");
    let _ = fs::remove_dir_all(&dir);
}

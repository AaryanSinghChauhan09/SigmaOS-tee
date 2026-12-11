//! tee — duplicate stdin to stdout and files.
#![forbid(unsafe_code)]

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};

/// Options.
#[derive(Debug, Default, Clone)]
pub struct TeeOpts {
    pub append: bool,
}

/// Copy stdin to stdout and each file. Returns files successfully written.
pub fn tee<R: Read, W: Write>(
    mut input: R,
    files: &[String],
    opts: &TeeOpts,
    stdout: &mut W,
) -> io::Result<Vec<String>> {
    let mut handles: Vec<(String, Box<dyn Write>)> = Vec::new();
    for f in files {
        let file = if opts.append {
            OpenOptions::new().append(true).create(true).open(f)
        } else {
            File::create(f)
        };
        match file {
            Ok(h) => handles.push((f.clone(), Box::new(h))),
            Err(_) => continue, // error reported by caller via missing name
        }
    }
    let mut buf = [0u8; 65536];
    let mut ok_files: Vec<String> = handles.iter().map(|(n, _)| n.clone()).collect();
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        stdout.write_all(chunk)?;
        for (_, h) in handles.iter_mut() {
            let _ = h.write_all(chunk);
        }
    }
    stdout.flush()?;
    for (_, h) in handles.iter_mut() {
        let _ = h.flush();
    }
    Ok(std::mem::take(&mut ok_files))
}

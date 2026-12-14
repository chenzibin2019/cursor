//! Reading the input and writing the output, with errors that name the file.

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::Path;

use crate::Failure;

/// How a path is shown in messages: `-` means standard input or output.
pub fn display_name(path: &Path, stdio: &str) -> String {
    if path == Path::new("-") {
        stdio.to_string()
    } else {
        format!("\"{}\"", path.display())
    }
}

/// Reads the whole input into one string: parsing from a string is faster than from a reader,
/// and a 100,000-update instance is only about 10 MB.
pub fn read_input(path: &Path) -> Result<String, Failure> {
    let mut text = String::new();
    let result = if path == Path::new("-") {
        std::io::stdin().lock().read_to_string(&mut text)
    } else {
        File::open(path).and_then(|mut f| {
            if let Ok(meta) = f.metadata() {
                text.reserve(meta.len() as usize);
            }
            f.read_to_string(&mut text)
        })
    };
    match result {
        Ok(_) => Ok(text),
        Err(e) => Err(Failure::other(format!(
            "cannot read {}: {e}",
            display_name(path, "standard input")
        ))),
    }
}

/// Writes `bytes` to `path`, or to standard output when `path` is `None` or `-`. The file is
/// created only here, after everything else succeeded, so that a failed run leaves no
/// half-written output behind.
pub fn write_output(path: Option<&Path>, bytes: &[u8]) -> Result<(), Failure> {
    let path = path.unwrap_or(Path::new("-"));
    let name = display_name(path, "standard output");
    let fail = |e: std::io::Error| Failure::other(format!("cannot write {name}: {e}"));
    if path == Path::new("-") {
        let mut out = BufWriter::new(std::io::stdout().lock());
        out.write_all(bytes).map_err(fail)?;
        out.flush().map_err(fail)
    } else {
        let mut out = BufWriter::new(File::create(path).map_err(fail)?);
        out.write_all(bytes).map_err(fail)?;
        out.flush().map_err(fail)
    }
}

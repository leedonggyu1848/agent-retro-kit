use std::fs::File;
use std::io::{Seek, Write};

pub fn scripted_stdin(input: &str) -> File {
    let mut stdin = tempfile::tempfile().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    stdin.rewind().unwrap();
    stdin
}

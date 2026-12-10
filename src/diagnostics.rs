use std::fmt::Arguments;
use std::io::{self, Write};
use std::process::ExitCode;

pub fn error(message: Arguments<'_>) {
    write_stderr("", message);
}

pub fn warning(message: Arguments<'_>) {
    write_stderr("warning: ", message);
}

fn write_stderr(level: &str, message: Arguments<'_>) {
    // A closed diagnostic stream must not interrupt recovery or change the exit status.
    let _ = writeln!(io::stderr().lock(), "ark: {level}{message}");
}

pub fn usage(error: clap::Error) -> ExitCode {
    let _ = error.print();
    ExitCode::from(error.exit_code() as u8)
}

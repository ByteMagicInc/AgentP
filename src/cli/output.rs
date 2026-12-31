//! `print!`, `println!` and `eprintln!` for the CLI, which survive a reader that stops early.
//!
//! The standard macros panic when the pipe is closed, as in
//! `agentp config show | head -1`. Modules declared after this one in `cli/mod.rs`
//! get these versions under the same names. They drop the output nobody reads and
//! let the command finish, so a download or a save is never cut short by it.

use std::fmt::Arguments;
use std::io::{self, ErrorKind, Write};

use clap::CommandFactory;

use super::Cli;

macro_rules! print {
    ($($arg:tt)*) => {
        $crate::cli::output::write_text(std::io::stdout(), format_args!($($arg)*))
    };
}

macro_rules! println {
    () => {
        print!("\n")
    };
    ($($arg:tt)*) => {
        print!("{}\n", format_args!($($arg)*))
    };
}

macro_rules! eprintln {
    ($($arg:tt)*) => {
        $crate::cli::output::write_text(
            std::io::stderr(),
            format_args!("{}\n", format_args!($($arg)*)),
        )
    };
}

/// Write `text` to `out`, ignoring a closed pipe.
///
/// # Panics
///
/// Panics on any other write error, such as a full disk behind a redirect, as the
/// standard macros do.
pub fn write_text(mut out: impl Write, text: Arguments) {
    if let Err(error) = out.write_fmt(text)
        && error.kind() != ErrorKind::BrokenPipe
    {
        panic!("failed to print: {error}");
    }
}

/// Print the top-level help, for `default_mode` `cli` without a command.
pub fn print_help() -> io::Result<()> {
    match Cli::command().print_help() {
        Err(error) if error.kind() != ErrorKind::BrokenPipe => Err(error),
        _ => {
            println!();
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Failing(ErrorKind);

    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(self.0.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn text_is_written_as_it_is() {
        let mut out = Vec::new();
        write_text(&mut out, format_args!("{} podcasts\n", 2));
        assert_eq!(out, b"2 podcasts\n");
    }

    #[test]
    fn a_closed_pipe_is_ignored() {
        write_text(Failing(ErrorKind::BrokenPipe), format_args!("unread"));
    }

    #[test]
    #[should_panic(expected = "failed to print")]
    fn any_other_write_error_still_fails() {
        write_text(Failing(ErrorKind::StorageFull), format_args!("lost"));
    }
}

//! Lines for a person on stderr and stdout that never stop the work.
//!
//! `eprintln!` and `println!` panic when the write fails. Std ignores only a
//! stream that is missing: a pipe whose reader left, a full disk or a Windows
//! handle that answers "access denied" is a panic. In a daemon that ended the
//! task that wanted to say something (issue #268). [`say_err!`](crate::say_err) and
//! [`say_out!`](crate::say_out) drop the line instead.
//!
//! The crates of the daemon deny clippy's `print_stdout` and `print_stderr`
//! outside tests, so a plain `eprintln!` there fails the lint run.

use std::fmt::Arguments;
use std::io::Write as _;

/// Write `text` to stderr as it is. A failed write is ignored.
pub fn err(text: Arguments<'_>) {
    let _ = std::io::stderr().lock().write_fmt(text);
}

/// Write `text` to stdout as it is and flush it. A failure is ignored.
pub fn out(text: Arguments<'_>) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_fmt(text);
    let _ = out.flush();
}

/// `eprintln!` that ignores a failed write. See [`crate::say`].
#[macro_export]
macro_rules! say_err {
    () => {
        $crate::say::err(::core::format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::say::err(::core::format_args!("{}\n", ::core::format_args!($($arg)*)))
    };
}

/// `println!` that ignores a failed write. See [`crate::say`].
#[macro_export]
macro_rules! say_out {
    () => {
        $crate::say::out(::core::format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::say::out(::core::format_args!("{}\n", ::core::format_args!($($arg)*)))
    };
}

//! Headless CLI mode.

#[macro_use]
mod output;

pub mod args;
mod handlers;

pub use args::Cli;
pub use handlers::run;
pub use output::print_help;

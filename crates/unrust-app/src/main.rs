//! unrust binary entry point: GUI when invoked without arguments, CLI otherwise.

mod cli;
mod gui;
mod settings;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        std::process::exit(cli::run(&args));
    }
    gui::run();
}

/// Human-readable byte size, e.g. `1.2 MiB` (`0 B` for zero).
pub(crate) fn fmt_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// [`fmt_size`] for optional sizes; unknown sizes render as an em dash.
pub(crate) fn fmt_size_opt(bytes: Option<u64>) -> String {
    match bytes {
        Some(b) => fmt_size(b),
        None => "—".to_string(),
    }
}

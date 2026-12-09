//! Waybar network modules, as one small program with two modes:
//!
//!   waybar-network status              connection type and signal strength
//!   waybar-network speed IFACE...      download and upload speed, summed over IFACEs
//!
//! Each mode runs for the whole session as a Waybar custom module with
//! `"return-type": "json"`, and prints a line only when what it shows changes.

mod speed;
mod status;

use std::io::Write;
use std::process::exit;

const USAGE: &str = "\
usage: waybar-network status
       waybar-network speed INTERFACE...

Waybar custom modules (\"return-type\": \"json\") that run for the whole session.

  status  connection type and signal strength, from NetworkManager and ModemManager
  speed   download over upload speed, summed across the given interfaces

Set WAYBAR_NETWORK_DEBUG=1 to log the D-Bus events `status` receives.";

/// Print one JSON line for Waybar. If Waybar went away, exit quietly.
fn emit(line: &str) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
        exit(0);
    }
}

/// Escape text for Pango markup (Waybar tooltips are markup).
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(c),
        }
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("status") if args.len() == 1 => status::run(),
        Some("speed") if args.len() > 1 => speed::run(&args[1..]),
        Some("-h" | "--help" | "help") => println!("{USAGE}"),
        Some("-V" | "--version") => println!("waybar-network {}", env!("CARGO_PKG_VERSION")),
        _ => {
            eprintln!("{USAGE}");
            exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::escape;

    #[test]
    fn escapes_markup() {
        assert_eq!(
            escape(r#"Tom & "Jerry's" <net>"#),
            "Tom &amp; &quot;Jerry&#x27;s&quot; &lt;net&gt;"
        );
        assert_eq!(escape("plain"), "plain");
    }
}

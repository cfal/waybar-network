//! `speed` mode: download over upload speed, summed across the chosen interfaces.
//!
//! Reads the kernel's per-interface byte counters (`/proc/net/dev`) every 5
//! seconds and shows e.g. "123K▾" over "4K▴". Hover shows a per-interface
//! breakdown. Interfaces that don't exist right now are skipped. Leave out VPN
//! interfaces like tun0: their traffic also passes through the physical ones,
//! so it would count twice.
//!
//! Polling is the cheapest option here: the counters change with every packet,
//! so there's no change event worth waiting for. A line is only printed when
//! the text or tooltip changes (e.g. not every 5 s while idle or offline at 0K).

use std::collections::HashMap;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::{emit, escape};

const UPDATE: Duration = Duration::from_secs(5);
/// Slightly tighter than normal line spacing, so two lines of small text fit in a
/// 30 px bar without making it taller.
const LINE_HEIGHT: &str = "0.9";

/// (interface, received bytes, sent bytes) for the wanted interfaces, in file order.
fn parse_counters(proc_net_dev: &str, wanted: &[String]) -> Vec<(String, u64, u64)> {
    proc_net_dev
        .lines()
        .skip(2) // two header lines
        .filter_map(|line| {
            let (name, data) = line.split_once(':')?;
            let name = name.trim();
            if !wanted.iter().any(|w| w == name) {
                return None;
            }
            let fields: Vec<&str> = data.split_whitespace().collect();
            Some((
                name.to_string(),
                fields.first()?.parse().ok()?,
                fields.get(8)?.parse().ok()?,
            ))
        })
        .collect()
}

fn read_counters(wanted: &[String]) -> Vec<(String, u64, u64)> {
    std::fs::read_to_string("/proc/net/dev")
        .map(|text| parse_counters(&text, wanted))
        .unwrap_or_default()
}

/// At most 3 digits plus a unit, so the module can stay narrow:
/// 0K-999K, then 1.0M-9.9M, then 10M-999M, then 1.0G and up.
/// Kilobytes round down; whole megabytes and gigabytes round halves to even.
// The casts are intended: values are non-negative and capped well below u64::MAX.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn format_speed(bytes_per_second: f64, arrow: char) -> String {
    let mut number = bytes_per_second.max(0.0) / 1024.0;
    if number < 1000.0 {
        return format!("{}K{arrow}", number as u64);
    }
    for unit in ['M', 'G'] {
        number /= 1024.0;
        if number < 999.5 || unit == 'G' {
            let text = if number < 9.95 {
                format!("{number:.1}")
            } else {
                (number.round_ties_even() as u64).min(999).to_string()
            };
            return format!("{text}{unit}{arrow}");
        }
    }
    unreachable!("the G branch always returns")
}

/// The JSON line for Waybar, given per-interface (name, down, up) rates in bytes/s.
fn render(rates: &[(String, f64, f64)]) -> String {
    let total_down: f64 = rates.iter().map(|r| r.1).sum();
    let total_up: f64 = rates.iter().map(|r| r.2).sum();
    let rows: Vec<String> = rates
        .iter()
        .map(|(name, down, up)| {
            format!(
                "{:<16} {:>5} {:>5}",
                escape(name),
                format_speed(*down, '▾'),
                format_speed(*up, '▴')
            )
        })
        .collect();
    let table = if rows.is_empty() {
        "No counted interface is active".to_string()
    } else {
        rows.join("\n")
    };
    json!({
        "text": format!(
            "<span line_height=\"{LINE_HEIGHT}\">{}\n{}</span>",
            format_speed(total_down, '▾'),
            format_speed(total_up, '▴')
        ),
        "tooltip": format!("<b>Network speed</b>\n<tt>{table}</tt>"),
    })
    .to_string()
}

pub fn run(interfaces: &[String]) -> ! {
    let mut previous = read_counters(interfaces);
    let mut previous_time = Instant::now();
    let mut rates: Vec<(String, f64, f64)> = previous
        .iter()
        .map(|(name, _, _)| (name.clone(), 0.0, 0.0))
        .collect();
    let mut last = String::new();
    loop {
        let line = render(&rates);
        if line != last {
            emit(&line);
            last = line;
        }

        thread::sleep(UPDATE);
        let current = read_counters(interfaces);
        let now = Instant::now();
        let elapsed = now.duration_since(previous_time).as_secs_f64().max(0.001);
        let before: HashMap<&str, (u64, u64)> = previous
            .iter()
            .map(|(name, rx, tx)| (name.as_str(), (*rx, *tx)))
            .collect();
        // An interface that reconnects resets its counters, so clamp at zero
        // instead of showing a negative spike; a new interface starts at zero.
        // (Byte deltas over 5 s are far below f64's exact-integer limit.)
        #[allow(clippy::cast_precision_loss)]
        let rate = |now: u64, then: u64| now.saturating_sub(then) as f64 / elapsed;
        rates = current
            .iter()
            .map(|(name, rx, tx)| match before.get(name.as_str()) {
                Some(&(rx0, tx0)) => (name.clone(), rate(*rx, rx0), rate(*tx, tx0)),
                None => (name.clone(), 0.0, 0.0),
            })
            .collect();
        previous = current;
        previous_time = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: f64 = 1024.0;
    const M: f64 = K * K;
    const G: f64 = M * K;

    #[test]
    fn formats_speeds_in_at_most_three_digits() {
        let cases = [
            (-50.0, "0K▾"), // negative clamps to zero
            (0.0, "0K▾"),
            (1023.0, "0K▾"), // kilobytes round down
            (K, "1K▾"),
            (999.99 * K, "999K▾"),
            (1000.0 * K, "1.0M▾"), // 1000K and up switch to M
            (1.04 * M, "1.0M▾"),
            (9.94 * M, "9.9M▾"),
            (9.949 * M, "9.9M▾"), // one decimal below 9.95
            (9.95 * M, "10M▾"),   // whole numbers from 9.95
            (10.5 * M, "10M▾"),   // halves round to even
            (11.5 * M, "12M▾"),
            (12.5 * M, "12M▾"),
            (999.4 * M, "999M▾"),
            (999.5 * M, "1.0G▾"), // would round to 1000M, so switch to G
            (1023.0 * M, "1.0G▾"),
            (1.5 * G, "1.5G▾"),
            (9.97 * G, "10G▾"),
            (12.5 * G, "12G▾"),
            (2000.0 * G, "999G▾"), // capped at 3 digits
        ];
        for (input, expected) in cases {
            assert_eq!(format_speed(input, '▾'), expected, "input {input}");
        }
    }

    #[test]
    fn parses_proc_net_dev() {
        let text = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:    1000      10    0    0    0     0          0         0     1000      10    0    0    0     0       0          0
  ppp0:  123456     100    0    0    0     0          0         0     7890      50    0    0    0     0       0          0
  tun0:       5       1    0    0    0     0          0         0        6       1    0    0    0     0       0          0
";
        let wanted = vec!["ppp0".to_string(), "wlan0".to_string()];
        assert_eq!(
            parse_counters(text, &wanted),
            vec![("ppp0".to_string(), 123_456, 7890)]
        );
    }

    #[test]
    fn renders_text_and_tooltip() {
        assert!(render(&[]).contains("No counted interface is active"));
        let line = render(&[("ppp0".to_string(), 2048.0, 1024.0)]);
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["text"], "<span line_height=\"0.9\">2K▾\n1K▴</span>");
        // Name padded to 16 columns, then each speed right-aligned in 5.
        let row = format!("ppp0{}2K▾{}1K▴", " ".repeat(15), " ".repeat(3));
        assert_eq!(
            value["tooltip"],
            format!("<b>Network speed</b>\n<tt>{row}</tt>")
        );
    }
}

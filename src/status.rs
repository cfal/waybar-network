//! `status` mode: how the computer is connected right now.
//!
//! Wi-Fi:  signal + Wi-Fi icon          (hover: network name, signal, band)
//! Mobile: signal + cell-tower icon     (hover: carrier, signal, network type)
//! Wired:  "Wired" + cable icon         (hover: interface)
//! None:   broken-link icon             (hover: "Offline")
//!
//! Runs for the whole session. It reads `NetworkManager` and `ModemManager` over
//! D-Bus and prints a new JSON line only when the status changes. It wakes when
//! either service reports a change to something it shows (connection switch,
//! signal strength, carrier...), plus a safety refresh every 60 seconds.
//! If the D-Bus connection is lost it exits, and Waybar restarts it.

use std::collections::HashMap;
use std::process::exit;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::{Message, Type as MessageType};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::MatchRule;

use crate::{emit, escape};

const WIFI: &str = "\u{f1eb}";
const TOWER: &str = "\u{e585}";
const WIRED: &str = "\u{f796}";
const OFFLINE: &str = "\u{f127}";

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const NM_WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const NM_AP: &str = "org.freedesktop.NetworkManager.AccessPoint";
const MM: &str = "org.freedesktop.ModemManager1";
const MM_PATH: &str = "/org/freedesktop/ModemManager1";
const MM_MODEM: &str = "org.freedesktop.ModemManager1.Modem";
const MM_3GPP: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp";

// NetworkManager device types and the "activated" device state.
const DEVICE_ETHERNET: u32 = 1;
const DEVICE_WIFI: u32 = 2;
const DEVICE_MODEM: u32 = 8;
const STATE_ACTIVATED: u32 = 100;

const SAFETY_REFRESH: Duration = Duration::from_secs(60);
const QUIET_PERIOD: Duration = Duration::from_millis(200);
const MAX_BATCH: Duration = Duration::from_secs(1);

/// The properties the status is built from, per interface. Other property changes
/// (traffic statistics, access points' last-seen times, bearer details...) are
/// ignored, so they don't cause a refresh.
const WATCHED: &[(&str, &[&str])] = &[
    (
        NM,
        &[
            "PrimaryConnection",
            "PrimaryConnectionType",
            "Devices",
            "State",
        ],
    ),
    (NM_DEVICE, &["DeviceType", "State", "Interface", "Udi"]),
    (NM_WIRELESS, &["ActiveAccessPoint"]),
    (NM_AP, &["Ssid", "Strength", "Frequency"]),
    (MM_MODEM, &["SignalQuality", "AccessTechnologies"]),
    (MM_3GPP, &["OperatorName"]),
];

enum Kind {
    Wifi,
    Mobile,
    Wired,
}

struct Device {
    kind: u32,
    activated: bool,
    interface: String,
    /// For modems, the `ModemManager` object path of the modem.
    udi: String,
    path: OwnedObjectPath,
}

enum Event {
    Changed,
    Lost,
}

/// Read one D-Bus property; `None` if the object, property or type doesn't match.
fn prop<T: TryFrom<OwnedValue>>(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    name: &str,
) -> Option<T> {
    let reply = conn
        .call_method(
            Some(dest),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(iface, name),
        )
        .ok()?;
    let value: OwnedValue = reply.body().deserialize().ok()?;
    T::try_from(value).ok()
}

fn devices(conn: &Connection) -> Vec<Device> {
    let paths: Vec<OwnedObjectPath> = prop(conn, NM, NM_PATH, NM, "Devices").unwrap_or_default();
    paths
        .into_iter()
        .filter_map(|path| {
            let p = path.as_str();
            Some(Device {
                kind: prop(conn, NM, p, NM_DEVICE, "DeviceType")?,
                activated: prop::<u32>(conn, NM, p, NM_DEVICE, "State")? == STATE_ACTIVATED,
                interface: prop(conn, NM, p, NM_DEVICE, "Interface").unwrap_or_default(),
                udi: prop(conn, NM, p, NM_DEVICE, "Udi").unwrap_or_default(),
                path,
            })
        })
        .collect()
}

/// Prefer `NetworkManager`'s primary connection, then any connected device.
fn connection_kind(conn: &Connection, devices: &[Device]) -> Option<Kind> {
    let primary: String = prop(conn, NM, NM_PATH, NM, "PrimaryConnectionType").unwrap_or_default();
    match primary.as_str() {
        "802-11-wireless" => return Some(Kind::Wifi),
        "gsm" | "cdma" => return Some(Kind::Mobile),
        "802-3-ethernet" => return Some(Kind::Wired),
        _ => {}
    }
    let connected = |kind| devices.iter().any(|d| d.activated && d.kind == kind);
    if connected(DEVICE_ETHERNET) {
        Some(Kind::Wired)
    } else if connected(DEVICE_WIFI) {
        Some(Kind::Wifi)
    } else if connected(DEVICE_MODEM) {
        Some(Kind::Mobile)
    } else {
        None
    }
}

fn wifi_status(conn: &Connection, devices: &[Device]) -> serde_json::Value {
    let active_ap = devices
        .iter()
        .filter(|d| d.kind == DEVICE_WIFI)
        .find_map(|d| {
            let ap: OwnedObjectPath =
                prop(conn, NM, d.path.as_str(), NM_WIRELESS, "ActiveAccessPoint")?;
            (ap.as_str() != "/").then_some(ap)
        });
    let Some(ap) = active_ap else {
        return json!({"text": WIFI, "tooltip": "<b>Wi\u{2011}Fi</b>", "class": "wifi"});
    };
    let ap = ap.as_str();
    let ssid: Vec<u8> = prop(conn, NM, ap, NM_AP, "Ssid").unwrap_or_default();
    let signal: u8 = prop(conn, NM, ap, NM_AP, "Strength").unwrap_or(0);
    let band = match prop::<u32>(conn, NM, ap, NM_AP, "Frequency") {
        Some(1..=2999) => "2.4 GHz",
        Some(3000..=5924) => "5 GHz",
        Some(5925..) => "6 GHz",
        _ => "unknown",
    };
    json!({
        "text": format!("{signal} {WIFI}"),
        "tooltip": format!(
            "<b>Wi\u{2011}Fi</b>\n{}\nSignal: {signal}%\nBand: {band}",
            escape(&String::from_utf8_lossy(&ssid))
        ),
        "class": "wifi",
    })
}

/// `ModemManager` access-technology bits, mapped to a generation.
fn mobile_generation(bits: u32) -> &'static str {
    const GSM: u32 = 1 << 1;
    const GSM_COMPACT: u32 = 1 << 2;
    const GPRS: u32 = 1 << 3;
    const EDGE: u32 = 1 << 4;
    const UMTS_TO_HSPA_PLUS: u32 = 0b11111 << 5; // UMTS, HSDPA, HSUPA, HSPA, HSPA+
    const LTE: u32 = 1 << 14;
    const NR5G: u32 = 1 << 15;
    const LTE_CAT_M: u32 = 1 << 16;
    const LTE_NB_IOT: u32 = 1 << 17;
    if bits & NR5G != 0 {
        "5G"
    } else if bits & (LTE | LTE_CAT_M | LTE_NB_IOT) != 0 {
        "LTE"
    } else if bits & UMTS_TO_HSPA_PLUS != 0 {
        "3G"
    } else if bits & (GSM | GSM_COMPACT | GPRS | EDGE) != 0 {
        "2G"
    } else {
        "unknown"
    }
}

type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

fn mobile_status(conn: &Connection, devices: &[Device]) -> serde_json::Value {
    let fallback = json!({"text": TOWER, "tooltip": "<b>Mobile data</b>", "class": "mobile"});
    let Some(objects) = conn
        .call_method(
            Some(MM),
            MM_PATH,
            Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects",
            &(),
        )
        .ok()
        .and_then(|reply| reply.body().deserialize::<ManagedObjects>().ok())
    else {
        return fallback;
    };
    // The modem NetworkManager is connected through; otherwise the lowest-numbered
    // one (comparing length first puts ".../Modem/9" before ".../Modem/10").
    let in_use = devices
        .iter()
        .find(|d| d.activated && d.kind == DEVICE_MODEM)
        .map(|d| d.udi.as_str());
    let Some((_, mut ifaces)) = objects
        .into_iter()
        .filter(|(_, ifaces)| ifaces.contains_key(MM_MODEM))
        .min_by_key(|(path, _)| {
            let path = path.as_str();
            (Some(path) != in_use, path.len(), path.to_owned())
        })
    else {
        return fallback;
    };
    let mut modem = ifaces.remove(MM_MODEM).unwrap_or_default();
    let signal = modem
        .remove("SignalQuality")
        .and_then(|v| <(u32, bool)>::try_from(v).ok())
        .map(|(value, _recent)| value);
    let tech = modem
        .remove("AccessTechnologies")
        .and_then(|v| u32::try_from(v).ok())
        .map_or("unknown", mobile_generation);
    let carrier = ifaces
        .remove(MM_3GPP)
        .and_then(|mut p| p.remove("OperatorName"))
        .and_then(|v| String::try_from(v).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    let signal_text = signal.map_or("unknown".to_string(), |s| s.to_string());
    json!({
        "text": signal.map_or(TOWER.to_string(), |s| format!("{s} {TOWER}")),
        "tooltip": format!(
            "<b>Mobile data</b>\nCarrier: {}\nSignal: {signal_text}%\nNetwork: {tech}",
            escape(&carrier)
        ),
        "class": "mobile",
    })
}

fn wired_status(devices: &[Device]) -> serde_json::Value {
    let interface = devices
        .iter()
        .find(|d| d.activated && d.kind == DEVICE_ETHERNET)
        .map_or("unknown", |d| d.interface.as_str());
    json!({
        "text": format!("Wired {WIRED}"),
        "tooltip": format!("<b>Wired</b>\nInterface: {}", escape(interface)),
        "class": "wired",
    })
}

fn status(conn: &Connection) -> serde_json::Value {
    let devices = devices(conn);
    match connection_kind(conn, &devices) {
        Some(Kind::Wifi) => wifi_status(conn, &devices),
        Some(Kind::Mobile) => mobile_status(conn, &devices),
        Some(Kind::Wired) => wired_status(&devices),
        None => json!({
            "text": OFFLINE,
            "tooltip": "<b>Offline</b>\nNo network connection",
            "class": "offline",
        }),
    }
}

/// Whether a property change on `interface` touches anything the status shows.
fn watched_change<'a>(interface: &str, mut changed: impl Iterator<Item = &'a str>) -> bool {
    WATCHED
        .iter()
        .find(|(watched, _)| *watched == interface)
        .is_some_and(|(_, properties)| changed.any(|name| properties.contains(&name)))
}

/// Property changes count only if they touch a watched property; any other signal
/// (devices or modems appearing, a service restarting...) always counts.
fn is_relevant(message: &Message) -> bool {
    let header = message.header();
    if header
        .member()
        .is_none_or(|m| m.as_str() != "PropertiesChanged")
    {
        return true;
    }
    match message
        .body()
        .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
    {
        Ok((interface, changed, invalidated)) => watched_change(
            &interface,
            changed
                .keys()
                .map(String::as_str)
                .chain(invalidated.iter().map(String::as_str)),
        ),
        Err(_) => true, // an unexpected shape: refresh to be safe
    }
}

/// Forward relevant messages matching `rule` as change events, from their own thread.
fn watch(conn: &Connection, rule: MatchRule<'static>, tx: mpsc::Sender<Event>) {
    let conn = conn.clone();
    let debug = std::env::var_os("WAYBAR_NETWORK_DEBUG").is_some();
    thread::spawn(move || {
        match MessageIterator::for_match_rule(rule, &conn, Some(256)) {
            Ok(messages) => {
                for message in messages {
                    let Ok(message) = message else { break };
                    let relevant = is_relevant(&message);
                    if debug {
                        let header = message.header();
                        eprintln!(
                            "{}: {} {}",
                            if relevant { "event" } else { "ignored" },
                            header.path().map_or("-", |p| p.as_str()),
                            header.member().map_or("-", |m| m.as_str())
                        );
                    }
                    if relevant && tx.send(Event::Changed).is_err() {
                        break;
                    }
                }
            }
            Err(e) => eprintln!("waybar-network: can't watch D-Bus: {e}"),
        }
        let _ = tx.send(Event::Lost);
    });
}

fn rules() -> zbus::Result<Vec<MatchRule<'static>>> {
    let signals_under = |path: &'static str| -> zbus::Result<MatchRule<'static>> {
        Ok(MatchRule::builder()
            .msg_type(MessageType::Signal)
            .path_namespace(path)?
            .build())
    };
    // Also notice either service restarting.
    let owner_changes = |name: &'static str| -> zbus::Result<MatchRule<'static>> {
        Ok(MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender("org.freedesktop.DBus")?
            .interface("org.freedesktop.DBus")?
            .member("NameOwnerChanged")?
            .arg(0, name)?
            .build())
    };
    Ok(vec![
        signals_under(NM_PATH)?,
        signals_under(MM_PATH)?,
        owner_changes(NM)?,
        owner_changes(MM)?,
    ])
}

pub fn run() -> ! {
    let conn = Connection::system().unwrap_or_else(|e| {
        eprintln!("waybar-network: can't reach the system bus: {e}");
        exit(1);
    });
    let (tx, rx) = mpsc::channel();
    for rule in rules().unwrap_or_else(|e| {
        eprintln!("waybar-network: bad match rule: {e}");
        exit(1);
    }) {
        watch(&conn, rule, tx.clone());
    }
    drop(tx);

    let mut last = String::new();
    loop {
        let line = status(&conn).to_string();
        if line != last {
            emit(&line);
            last = line;
        }
        match rx.recv_timeout(SAFETY_REFRESH) {
            Ok(Event::Changed) => {
                // Changes come in bursts; wait until things settle, but not forever.
                let started = Instant::now();
                while started.elapsed() < MAX_BATCH {
                    match rx.recv_timeout(QUIET_PERIOD) {
                        Ok(Event::Changed) => {}
                        Ok(Event::Lost) | Err(RecvTimeoutError::Disconnected) => exit(1),
                        Err(RecvTimeoutError::Timeout) => break,
                    }
                }
            }
            Ok(Event::Lost) | Err(RecvTimeoutError::Disconnected) => exit(1),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_modemmanager_access_technologies() {
        assert_eq!(mobile_generation(1 << 14), "LTE");
        assert_eq!(mobile_generation((1 << 14) | (1 << 15)), "5G");
        assert_eq!(mobile_generation(1 << 9), "3G"); // HSPA+
        assert_eq!(mobile_generation(1 << 4), "2G"); // EDGE
        assert_eq!(mobile_generation(0), "unknown");
    }

    #[test]
    fn ignores_changes_to_unwatched_properties() {
        let changed =
            |interface, names: &[&'static str]| watched_change(interface, names.iter().copied());
        assert!(changed(NM_AP, &["Strength", "LastSeen"]));
        assert!(changed(MM_MODEM, &["SignalQuality"]));
        assert!(changed(NM, &["PrimaryConnectionType"]));
        assert!(!changed(NM_AP, &["LastSeen"]));
        assert!(!changed(
            "org.freedesktop.NetworkManager.Device.Statistics",
            &["RxBytes", "TxBytes"]
        ));
        assert!(!changed("org.freedesktop.ModemManager1.Bearer", &["Stats"]));
    }
}

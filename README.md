# waybar-network

Two network modules for [Waybar](https://github.com/Alexays/Waybar), in one small
Rust binary:

- **`waybar-network status`** shows how you're connected: Wi‑Fi or mobile data with
  signal strength, wired, or offline. Hover for the network name, carrier, band
  and network type.
- **`waybar-network speed IFACE...`** shows download over upload speed, summed
  across the interfaces you list, e.g. `123K▾` over `4K▴`. Hover for a
  per-interface breakdown.

Both run for the whole session as Waybar custom modules and print a new line
only when what they show changes.

## Why

**Status is event-driven.** Polling scripts typically start `nmcli`, `mmcli`
or similar tools every few seconds just to find out that nothing changed.
`status` instead connects once to NetworkManager and ModemManager over the
system D-Bus and sleeps until they announce a change to something it displays
(the primary connection, a device, the active access point, signal quality,
carrier, access technology). Changes it doesn't display, such as traffic
statistics or access points' last-seen times, are ignored. Bursts of changes
are coalesced into a single update, and a refresh every 60 seconds acts as a
safety net. While idle it uses essentially no CPU, and it never starts other
processes.

**Speed is polled.** Byte counters change with every packet, so there's no
change event worth waiting for, and a speed is a rate over an interval anyway.
`speed` reads the kernel's counters from `/proc/net/dev` every 5 seconds,
which is about as cheap as it gets.

**One binary, two modes.** Waybar runs one process per custom module, and the
two modules usually sit in different places on the bar, so they're separate
modules that share one binary.

## Requirements

- Linux with [NetworkManager](https://networkmanager.dev/)
- [ModemManager](https://modemmanager.org/) for mobile-data details (carrier,
  signal, 2G/3G/LTE/5G). Without it, a mobile connection shows just an icon.
- A [Font Awesome](https://fontawesome.com/) 6 font for the icons, such as
  Font Awesome 6 Free
- Rust 1.82 or newer to build

## Install

From a checkout of this repository:

```sh
cargo build --release
install -Dm755 target/release/waybar-network ~/.local/bin/waybar-network
```

After updating the binary, `pkill -x waybar-network` makes Waybar restart both
modules with the new build.

## Waybar config

```jsonc
"modules-right": ["custom/network", "custom/netspeed"],

"custom/network": {
    "exec": "$HOME/.local/bin/waybar-network status",
    "return-type": "json",
    "restart-interval": 5
},
"custom/netspeed": {
    "exec": "$HOME/.local/bin/waybar-network speed wlan0 eth0 wwan0",
    "return-type": "json",
    "restart-interval": 5,
    "min-length": 5,
    "justify": "right",
    "align": 1
}
```

`restart-interval` matters for `status`: if it loses its D-Bus connection (for
example because the system bus restarts), it exits and Waybar starts it again.

For `speed`, list every interface you want counted; `ip link` shows their names.
Interfaces that don't exist at the moment, like an unplugged USB adapter, are
skipped. Leave out VPN interfaces such as `tun0` or `wg0`: their traffic also
goes through a physical interface, so it would be counted twice.

## Output

### `status`

| Connection | Bar | Tooltip | CSS class |
| --- | --- | --- | --- |
| Wi‑Fi | signal % + Wi‑Fi icon | network name, signal, band (2.4/5/6 GHz) | `wifi` |
| Mobile | signal % + cell-tower icon | carrier, signal, network type (2G/3G/LTE/5G) | `mobile` |
| Wired | `Wired` + network icon | interface | `wired` |
| None | broken-link icon | `Offline` | `offline` |

The connection type follows NetworkManager's primary connection. If there is
none, any connected Ethernet, Wi‑Fi or modem device is used, in that order.

Style it per state, for example:

```css
#custom-network.offline {
    color: #f38ba8;
}
```

### `speed`

Each speed uses at most three digits plus a unit, so the module keeps a steady
width: `0K` to `999K`, then `1.0M` to `9.9M`, `10M` to `999M`, and `1.0G` and up.
The units are binary (1K = 1024 bytes per second). The two lines are wrapped in
`<span line_height="0.9">` so they fit a 30 px bar without making it taller.

## Troubleshooting

Run `status` by hand with `WAYBAR_NETWORK_DEBUG=1` to see each D-Bus signal it
receives on stderr, and whether it acted on it or ignored it:

```sh
WAYBAR_NETWORK_DEBUG=1 waybar-network status
```

`waybar-network --help` prints a usage summary.

## License

[MIT](LICENSE)

//! Barkley plugin: `restart bt`, `restart audio`, `restart wifi`, `restart network`.
//!
//! The listing is static. Enter runs this binary again as `barkley-restart --restart <service>`,
//! which does the work and exits non-zero with a one-line reason if it fails (Barkley then shows it).
//! Audio and network need root, so they go through macOS's own password dialog.

use std::process::{Command, ExitCode};
use std::thread::sleep;
use std::time::{Duration, Instant};

use barkley_plugin::Item;

struct Service {
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    symbol: &'static str,
    aliases: &'static [&'static str],
}

static SERVICES: &[Service] = &[
    Service {
        id: "bluetooth",
        title: "Restart Bluetooth",
        subtitle: "Turns Bluetooth off and on again",
        symbol: "antenna.radiowaves.left.and.right",
        aliases: &["bluetooth", "bt"],
    },
    Service {
        id: "audio",
        title: "Restart Audio",
        subtitle: "Restarts Core Audio · asks for your password",
        symbol: "speaker.wave.2",
        aliases: &["audio", "sound", "coreaudio"],
    },
    Service {
        id: "wifi",
        title: "Restart Wi-Fi",
        subtitle: "Turns Wi-Fi off and on again",
        symbol: "wifi",
        aliases: &["wifi", "wi-fi", "wlan", "wireless"],
    },
    Service {
        id: "network",
        title: "Restart Network",
        subtitle: "Wi-Fi and wired connections, plus the DNS cache · asks for your password",
        symbol: "network",
        aliases: &["network", "net", "ethernet", "wired", "lan", "internet", "dns"],
    },
];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    // Barkley always passes exactly one argument (the query), so typing "--restart" can't get here.
    if let [_, flag, service] = args.as_slice()
        && flag == "--restart"
    {
        return match restart(service) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        };
    }
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    barkley_plugin::run(|query| items(query, &exe));
    ExitCode::SUCCESS
}

fn matching(query: &str) -> Vec<&'static Service> {
    let q = query.trim().to_lowercase();
    SERVICES.iter().filter(|s| s.aliases.iter().any(|a| a.starts_with(&q))).collect()
}

fn items(query: &str, exe: &str) -> Vec<Item> {
    let found = matching(query);
    if found.is_empty() {
        return vec![
            Item::new(format!("Nothing called “{}” to restart", query.trim()))
                .subtitle("Try bluetooth, audio, wifi or network")
                .symbol("questionmark.circle"),
        ];
    }
    found
        .into_iter()
        .map(|s| Item::new(s.title).subtitle(s.subtitle).symbol(s.symbol).verb("Restart").run(exe, ["--restart", s.id]))
        .collect()
}

fn restart(service: &str) -> Result<(), String> {
    match service {
        "bluetooth" => restart_bluetooth(),
        "audio" => as_admin("killall coreaudiod", "Barkley needs your password to restart Core Audio."),
        "wifi" => restart_wifi(),
        "network" => restart_network(),
        other => Err(format!("unknown service {other:?}")),
    }
}

// --- Bluetooth -------------------------------------------------------------------------------

// Exported by IOBluetooth but not in its headers; the same calls `blueutil` uses.
#[link(name = "IOBluetooth", kind = "framework")]
unsafe extern "C" {
    fn IOBluetoothPreferenceGetControllerPowerState() -> i32;
    fn IOBluetoothPreferenceSetControllerPowerState(state: i32);
}

fn bluetooth_on() -> bool {
    unsafe { IOBluetoothPreferenceGetControllerPowerState() != 0 }
}

fn set_bluetooth(on: bool) -> Result<(), String> {
    unsafe { IOBluetoothPreferenceSetControllerPowerState(i32::from(on)) };
    // The switch is asynchronous: wait for the controller to report the new state.
    let deadline = Instant::now() + Duration::from_secs(10);
    while bluetooth_on() != on {
        if Instant::now() > deadline {
            return Err(format!("Bluetooth didn't turn {}", if on { "on" } else { "off" }));
        }
        sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn restart_bluetooth() -> Result<(), String> {
    if bluetooth_on() {
        set_bluetooth(false)?;
        sleep(Duration::from_secs(1));
    }
    set_bluetooth(true)
}

// --- Wi-Fi and network -----------------------------------------------------------------------

/// `(hardware port, device)` pairs from `networksetup -listallhardwareports`.
fn parse_hardware_ports(text: &str) -> Vec<(String, String)> {
    let mut ports = Vec::new();
    let mut port = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("Hardware Port: ") {
            port = Some(p.trim().to_string());
        } else if let Some(d) = line.strip_prefix("Device: ")
            && let Some(p) = port.take()
        {
            ports.push((p, d.trim().to_string()));
        }
    }
    ports
}

/// Device names go into a root shell script, so accept only plain ones like `en0`.
fn safe_device(d: &str) -> bool {
    !d.is_empty() && d.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn output(cmd: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(cmd).args(args).output().map_err(|e| format!("can't run {cmd}: {e}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    if out.status.success() { Ok(text) } else { Err(last_line(&text).unwrap_or("failed").to_string()) }
}

fn last_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).rfind(|l| !l.is_empty())
}

fn hardware_ports() -> Result<Vec<(String, String)>, String> {
    Ok(parse_hardware_ports(&output("/usr/sbin/networksetup", &["-listallhardwareports"])?))
}

fn wifi_device(ports: &[(String, String)]) -> Option<&str> {
    ports.iter().find(|(p, d)| (p == "Wi-Fi" || p == "AirPort") && safe_device(d)).map(|(_, d)| d.as_str())
}

fn wifi_on(dev: &str) -> Result<bool, String> {
    // "Wi-Fi Power (en0): On"
    Ok(output("/usr/sbin/networksetup", &["-getairportpower", dev])?.trim_end().ends_with("On"))
}

fn set_wifi(dev: &str, on: bool) -> Result<(), String> {
    // networksetup reports some failures on stdout with exit status 0.
    let out = output("/usr/sbin/networksetup", &["-setairportpower", dev, if on { "on" } else { "off" }])?;
    match last_line(&out) {
        Some(msg) => Err(msg.to_string()),
        None => Ok(()),
    }
}

fn restart_wifi() -> Result<(), String> {
    let ports = hardware_ports()?;
    let dev = wifi_device(&ports).ok_or("this Mac has no Wi-Fi")?;
    if wifi_on(dev)? {
        set_wifi(dev, false)?;
        sleep(Duration::from_secs(1));
    }
    set_wifi(dev, true)
}

fn link_active(dev: &str) -> bool {
    output("/sbin/ifconfig", &[dev]).is_ok_and(|t| t.contains("status: active"))
}

/// The root script for `restart network`: drop the links that are up, bring them back,
/// flush DNS. Wi-Fi that's off stays off.
fn network_script(wifi: Option<&str>, wired: &[&str]) -> String {
    let mut down = Vec::new();
    let mut up = Vec::new();
    if let Some(w) = wifi {
        down.push(format!("networksetup -setairportpower {w} off"));
        up.push(format!("networksetup -setairportpower {w} on"));
    }
    for d in wired {
        down.push(format!("ifconfig {d} down"));
        up.push(format!("ifconfig {d} up"));
    }
    let mut steps = down;
    steps.push("sleep 2".into());
    steps.extend(up);
    steps.push("dscacheutil -flushcache".into());
    steps.push("killall -HUP mDNSResponder".into());
    steps.join("; ")
}

fn restart_network() -> Result<(), String> {
    let ports = hardware_ports()?;
    let wifi = wifi_device(&ports);
    let wifi_up = match wifi {
        Some(dev) => wifi_on(dev)?,
        None => false,
    };
    let wired: Vec<&str> = ports
        .iter()
        .map(|(_, d)| d.as_str())
        .filter(|d| Some(*d) != wifi && d.starts_with("en") && safe_device(d) && link_active(d))
        .collect();
    let script = network_script(wifi.filter(|_| wifi_up), &wired);
    as_admin(&script, "Barkley needs your password to restart the network.")
}

// --- Root via the system password dialog ------------------------------------------------------

/// Runs `script` as root through `do shell script … with administrator privileges`.
/// `script` and `prompt` must not contain `"` or `\` (they're spliced into an AppleScript string).
fn as_admin(script: &str, prompt: &str) -> Result<(), String> {
    debug_assert!(!script.contains(['"', '\\']) && !prompt.contains(['"', '\\']));
    let source = format!("do shell script \"{script}\" with prompt \"{prompt}\" with administrator privileges");
    let out = Command::new("/usr/bin/osascript")
        .args(["-e", &source])
        .output()
        .map_err(|e| format!("can't run osascript: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    if err.contains("(-128)") {
        return Ok(()); // Cancel in the password dialog: not an error worth reporting.
    }
    Err(osascript_error(&err))
}

/// `0:120: execution error: Not authorized. (-60007)` → `Not authorized.`
fn osascript_error(stderr: &str) -> String {
    let line = last_line(stderr).unwrap_or("failed");
    let msg = line.split_once("execution error: ").map_or(line, |(_, m)| m);
    let msg = match msg.rsplit_once(" (") {
        Some((m, code)) if code.ends_with(')') && code[..code.len() - 1].parse::<i32>().is_ok() => m,
        _ => msg,
    };
    msg.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(query: &str) -> Vec<&'static str> {
        matching(query).iter().map(|s| s.id).collect()
    }

    #[test]
    fn empty_query_lists_everything() {
        assert_eq!(ids(""), ["bluetooth", "audio", "wifi", "network"]);
        assert_eq!(ids("  "), ["bluetooth", "audio", "wifi", "network"]);
    }

    #[test]
    fn aliases_and_prefixes_match() {
        assert_eq!(ids("bt"), ["bluetooth"]);
        assert_eq!(ids("Blue"), ["bluetooth"]);
        assert_eq!(ids("sound"), ["audio"]);
        assert_eq!(ids("wi-fi"), ["wifi"]);
        assert_eq!(ids("wired"), ["network"]);
        assert_eq!(ids("ethernet"), ["network"]);
        assert_eq!(ids("w"), ["wifi", "network"]);
        assert!(ids("printer").is_empty());
    }

    #[test]
    fn unknown_service_gets_a_hint_without_action() {
        let items = items("printer", "/x");
        assert_eq!(items.len(), 1);
        assert!(items[0].action.is_none());
    }

    #[test]
    fn parses_hardware_ports() {
        let text = "\nHardware Port: Ethernet\nDevice: en5\nEthernet Address: aa:bb\n\n\
                    Hardware Port: Wi-Fi\nDevice: en0\nEthernet Address: cc:dd\n\n\
                    Hardware Port: Thunderbolt Bridge\nDevice: bridge0\nEthernet Address: N/A\n\n\
                    VLAN Configurations\n===================\n";
        let ports = parse_hardware_ports(text);
        assert_eq!(
            ports,
            [
                ("Ethernet".into(), "en5".into()),
                ("Wi-Fi".into(), "en0".into()),
                ("Thunderbolt Bridge".into(), "bridge0".into())
            ]
        );
        assert_eq!(wifi_device(&ports), Some("en0"));
    }

    #[test]
    fn rejects_unsafe_device_names() {
        assert!(safe_device("en0"));
        assert!(!safe_device("en0; rm"));
        assert!(!safe_device(""));
    }

    #[test]
    fn network_script_cycles_links_then_flushes_dns() {
        assert_eq!(
            network_script(Some("en0"), &["en5"]),
            "networksetup -setairportpower en0 off; ifconfig en5 down; sleep 2; \
             networksetup -setairportpower en0 on; ifconfig en5 up; \
             dscacheutil -flushcache; killall -HUP mDNSResponder"
        );
        assert_eq!(network_script(None, &[]), "sleep 2; dscacheutil -flushcache; killall -HUP mDNSResponder");
    }

    #[test]
    fn osascript_errors_are_trimmed() {
        assert_eq!(osascript_error("0:120: execution error: Not authorized. (-60007)\n"), "Not authorized.");
        assert_eq!(osascript_error("weird"), "weird");
    }
}

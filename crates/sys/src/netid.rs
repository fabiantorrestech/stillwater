//! Which network the computer is on (for "Where" rules).
//!
//! - **Wi-Fi:** NetworkManager's view, read with `nmcli -t` (terse output,
//!   C locale, 3 s timeout, `--rescan no` so polling never triggers a scan):
//!   the SSID and BSSID (access point MAC) of the active connection, and
//!   the access points in range.
//! - **Wired:** the kernel's tables: the default route's gateway from
//!   `/proc/net/route`, its MAC from `/proc/net/arp`, and the on-link
//!   subnet from the same route table.
//!
//! Nothing here reads or stores passwords or connection secrets.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// An IPv4 subnet, e.g. `192.168.1.0/24`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Subnet {
    pub addr: Ipv4Addr,
    pub prefix: u8,
}

impl Subnet {
    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        let mask = if self.prefix == 0 {
            0
        } else {
            u32::MAX << (32 - u32::from(self.prefix.min(32)))
        };
        u32::from(ip) & mask == u32::from(self.addr) & mask
    }
}

impl std::fmt::Display for Subnet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

impl std::str::FromStr for Subnet {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let (a, p) = s.split_once('/').ok_or("expected ADDRESS/PREFIX")?;
        let addr: Ipv4Addr = a.parse().map_err(|_| "bad address")?;
        let prefix: u8 = p.parse().map_err(|_| "bad prefix")?;
        if prefix > 32 {
            return Err("bad prefix".into());
        }
        Ok(Self { addr, prefix })
    }
}

/// One active connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Wifi {
        device: String,
        ssid: String,
        /// Lowercase `aa:bb:cc:dd:ee:ff`.
        bssid: String,
    },
    Wired {
        device: String,
        gateway: Ipv4Addr,
        /// Lowercase; `None` when the gateway is not in the ARP table yet.
        gateway_mac: Option<String>,
        subnet: Option<Subnet>,
    },
    /// Connected, but not identifiable right now (e.g. Wi-Fi up while
    /// NetworkManager does not say which access point).
    Unidentified { device: String },
}

/// A Wi-Fi access point in range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiAp {
    pub ssid: String,
    pub bssid: String,
    /// 0–100.
    pub signal: u8,
    /// The computer is connected through it.
    pub active: bool,
    pub device: String,
}

pub trait NetworkProbe: Send {
    /// The active connections. An error means "could not tell".
    fn links(&mut self) -> io::Result<Vec<Link>>;
    /// Access points in range (NetworkManager's last scan).
    fn nearby(&mut self) -> io::Result<Vec<WifiAp>>;
    /// Ask NetworkManager for a new scan (results come a few seconds later).
    fn rescan(&mut self) -> io::Result<()>;
    /// Cheap value that changes when the connections probably did (read
    /// every tick; the full check runs when it changes).
    fn fingerprint(&mut self) -> u64;
}

/// Normalise a MAC address to lowercase with colons.
pub fn normalize_mac(s: &str) -> Option<String> {
    let parts: Vec<&str> = s.trim().split([':', '-']).collect();
    if parts.len() != 6
        || parts
            .iter()
            .any(|p| p.len() != 2 || !p.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return None;
    }
    let mac = parts.join(":").to_ascii_lowercase();
    (mac != "00:00:00:00:00:00").then_some(mac)
}

/// Split one line of `nmcli -t` output: fields are separated by `:`, and
/// `\:` and `\\` stand for a literal colon and backslash.
pub fn split_terse(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(n) = chars.next()
                    && let Some(last) = out.last_mut()
                {
                    last.push(n);
                }
            }
            ':' => out.push(String::new()),
            c => {
                if let Some(last) = out.last_mut() {
                    last.push(c);
                }
            }
        }
    }
    out
}

/// Parse `nmcli -t -f ACTIVE,SIGNAL,DEVICE,BSSID,SSID dev wifi list`.
pub fn parse_wifi_list(text: &str) -> Vec<WifiAp> {
    text.lines()
        .filter_map(|line| {
            let f = split_terse(line);
            if f.len() < 5 {
                return None;
            }
            // An SSID may itself contain colons: everything after BSSID.
            let ssid = f[4..].join(":");
            Some(WifiAp {
                active: f[0] == "yes",
                signal: f[1].parse().unwrap_or(0),
                device: f[2].clone(),
                bssid: normalize_mac(&f[3])?,
                ssid,
            })
        })
        .collect()
}

/// A row of `/proc/net/route`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub iface: String,
    pub dest: Ipv4Addr,
    pub gateway: Ipv4Addr,
    pub mask: Ipv4Addr,
    pub metric: u32,
}

fn hex_ip(s: &str) -> Option<Ipv4Addr> {
    // Little-endian hex, as the kernel prints it.
    u32::from_str_radix(s, 16)
        .ok()
        .map(|v| Ipv4Addr::from(v.swap_bytes()))
}

pub fn parse_routes(text: &str) -> Vec<Route> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let c: Vec<&str> = line.split_whitespace().collect();
            if c.len() < 8 {
                return None;
            }
            let flags = u16::from_str_radix(c[3], 16).ok()?;
            // RTF_UP
            if flags & 0x1 == 0 {
                return None;
            }
            Some(Route {
                iface: c[0].to_owned(),
                dest: hex_ip(c[1])?,
                gateway: hex_ip(c[2])?,
                metric: c[6].parse().unwrap_or(0),
                mask: hex_ip(c[7])?,
            })
        })
        .collect()
}

/// `/proc/net/arp`: (IP, device) → MAC, complete entries only.
pub fn parse_arp(text: &str) -> BTreeMap<(Ipv4Addr, String), String> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let c: Vec<&str> = line.split_whitespace().collect();
            if c.len() < 6 {
                return None;
            }
            let flags = u16::from_str_radix(c[2].trim_start_matches("0x"), 16).ok()?;
            // ATF_COM
            if flags & 0x2 == 0 {
                return None;
            }
            Some(((c[0].parse().ok()?, c[5].to_owned()), normalize_mac(c[3])?))
        })
        .collect()
}

/// Default routes' gateways with the on-link subnet each one is in.
pub fn wired_links(
    routes: &[Route],
    arp: &BTreeMap<(Ipv4Addr, String), String>,
    is_wired: impl Fn(&str) -> bool,
) -> Vec<Link> {
    let mut defaults: Vec<&Route> = routes
        .iter()
        .filter(|r| {
            r.dest.is_unspecified() && r.mask.is_unspecified() && !r.gateway.is_unspecified()
        })
        .filter(|r| is_wired(&r.iface))
        .collect();
    defaults.sort_by_key(|r| r.metric);
    let mut seen = std::collections::BTreeSet::new();
    defaults
        .into_iter()
        .filter(|r| seen.insert(r.iface.clone()))
        .map(|r| {
            let subnet = routes
                .iter()
                .filter(|s| {
                    s.iface == r.iface && s.gateway.is_unspecified() && !s.mask.is_unspecified()
                })
                .map(|s| Subnet {
                    addr: s.dest,
                    prefix: u32::from(s.mask).count_ones() as u8,
                })
                .filter(|s| s.contains(r.gateway))
                .max_by_key(|s| s.prefix);
            Link::Wired {
                device: r.iface.clone(),
                gateway: r.gateway,
                gateway_mac: arp.get(&(r.gateway, r.iface.clone())).cloned(),
                subnet,
            }
        })
        .collect()
}

/// Run a program with a time limit; stdout on success.
pub fn run_with_timeout(program: &str, args: &[&str], limit: Duration) -> io::Result<String> {
    let mut child = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("no stdout"))?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let out = reader.join().unwrap_or_default();
            return if status.success() {
                Ok(out)
            } else {
                Err(io::Error::other(format!("{program} failed ({status})")))
            };
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{program} did not answer in time"),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The real probe: NetworkManager for Wi-Fi, the kernel tables for wired.
#[derive(Debug)]
pub struct NmProbe {
    pub sys_net: PathBuf,
    pub proc_net: PathBuf,
    pub timeout: Duration,
}

impl Default for NmProbe {
    fn default() -> Self {
        Self {
            sys_net: "/sys/class/net".into(),
            proc_net: "/proc/net".into(),
            timeout: Duration::from_secs(3),
        }
    }
}

impl NmProbe {
    fn is_wireless(&self, iface: &str) -> bool {
        self.sys_net.join(iface).join("wireless").exists()
            || self.sys_net.join(iface).join("phy80211").exists()
    }

    /// A physical, non-wireless interface (not a VPN, bridge or loopback).
    fn is_wired(&self, iface: &str) -> bool {
        !self.is_wireless(iface) && self.sys_net.join(iface).join("device").exists()
    }

    /// Wireless interfaces that are associated (`operstate` up).
    fn wifi_up(&self) -> Vec<String> {
        let Ok(dir) = std::fs::read_dir(&self.sys_net) else {
            return Vec::new();
        };
        dir.flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| self.is_wireless(n))
            .filter(|n| read(&self.sys_net.join(n).join("operstate")).trim() == "up")
            .collect()
    }

    fn wifi_list(&self) -> io::Result<Vec<WifiAp>> {
        run_with_timeout(
            "nmcli",
            &[
                "-t",
                "-f",
                "ACTIVE,SIGNAL,DEVICE,BSSID,SSID",
                "dev",
                "wifi",
                "list",
                "--rescan",
                "no",
            ],
            self.timeout,
        )
        .map(|t| parse_wifi_list(&t))
    }
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

impl NetworkProbe for NmProbe {
    fn links(&mut self) -> io::Result<Vec<Link>> {
        let routes = parse_routes(&std::fs::read_to_string(self.proc_net.join("route"))?);
        let arp = parse_arp(&read(&self.proc_net.join("arp")));
        let mut links = wired_links(&routes, &arp, |i| self.is_wired(i));
        let up = self.wifi_up();
        if !up.is_empty() {
            // Only ask NetworkManager when some Wi-Fi is connected.
            let aps = self.wifi_list()?;
            for dev in up {
                match aps.iter().find(|a| a.active && a.device == dev) {
                    Some(a) if !a.ssid.is_empty() => links.push(Link::Wifi {
                        device: dev,
                        ssid: a.ssid.clone(),
                        bssid: a.bssid.clone(),
                    }),
                    _ => links.push(Link::Unidentified { device: dev }),
                }
            }
        }
        Ok(links)
    }

    fn nearby(&mut self) -> io::Result<Vec<WifiAp>> {
        if self.wifi_up().is_empty()
            && !std::fs::read_dir(&self.sys_net)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| e.file_name().to_str().is_some_and(|n| self.is_wireless(n)))
        {
            return Ok(Vec::new());
        }
        self.wifi_list()
    }

    fn rescan(&mut self) -> io::Result<()> {
        run_with_timeout("nmcli", &["dev", "wifi", "rescan"], self.timeout).map(|_| ())
    }

    fn fingerprint(&mut self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        read(&self.proc_net.join("route")).hash(&mut h);
        self.wifi_up().hash(&mut h);
        h.finish()
    }
}

/// What a [`FakeNetwork`] reports.
#[derive(Debug, Default, Clone)]
pub struct FakeNet {
    /// `None`: detection fails.
    pub links: Option<Vec<Link>>,
    pub aps: Vec<WifiAp>,
    /// How often `links` was asked.
    pub calls: u32,
}

/// In-memory probe for tests; clones share the same [`FakeNet`].
#[derive(Debug, Default, Clone)]
pub struct FakeNetwork(pub std::sync::Arc<std::sync::Mutex<FakeNet>>);

impl FakeNetwork {
    pub fn set(&self, f: impl FnOnce(&mut FakeNet)) {
        if let Ok(mut n) = self.0.lock() {
            f(&mut n);
        }
    }

    pub fn calls(&self) -> u32 {
        self.0.lock().map_or(0, |n| n.calls)
    }
}

impl NetworkProbe for FakeNetwork {
    fn links(&mut self) -> io::Result<Vec<Link>> {
        let mut n = self.0.lock().map_err(|_| io::Error::other("poisoned"))?;
        n.calls += 1;
        n.links
            .clone()
            .ok_or_else(|| io::Error::other("detection failed"))
    }
    fn nearby(&mut self) -> io::Result<Vec<WifiAp>> {
        Ok(self.0.lock().map(|n| n.aps.clone()).unwrap_or_default())
    }
    fn rescan(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn fingerprint(&mut self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        format!("{:?}", self.0.lock().map(|n| n.links.clone()).ok()).hash(&mut h);
        h.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terse_fields_and_escapes() {
        assert_eq!(
            split_terse(r"yes:70:wlan0:AA\:BB\:CC\:DD\:EE\:FF:My\:Net\\x"),
            vec!["yes", "70", "wlan0", "AA:BB:CC:DD:EE:FF", r"My:Net\x"]
        );
        let aps = parse_wifi_list(
            "yes:70:wlan0:AA\\:BB\\:CC\\:DD\\:EE\\:FF:Home\nno:40:wlan0:11\\:22\\:33\\:44\\:55\\:66:Cafe\\:Free\nno:10:wlan0:bad:X\n",
        );
        assert_eq!(aps.len(), 2);
        assert!(aps[0].active);
        assert_eq!(aps[0].bssid, "aa:bb:cc:dd:ee:ff");
        assert_eq!(aps[1].ssid, "Cafe:Free");
        assert_eq!(aps[1].signal, 40);
    }

    #[test]
    fn wired_gateway_mac_and_subnet() {
        let routes = parse_routes(
            "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
             eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
             eth0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n\
             tun0\t00000000\t00000000\t0001\t0\t0\t50\t00000000\t0\t0\t0\n",
        );
        assert_eq!(routes.len(), 3);
        let arp = parse_arp(
            "IP address       HW type     Flags       HW address            Mask     Device\n\
             192.168.1.1      0x1         0x2         AA:bb:cc:00:11:22     *        eth0\n\
             192.168.1.9      0x1         0x0         00:00:00:00:00:00     *        eth0\n",
        );
        let links = wired_links(&routes, &arp, |i| i == "eth0");
        assert_eq!(
            links,
            vec![Link::Wired {
                device: "eth0".into(),
                gateway: Ipv4Addr::new(192, 168, 1, 1),
                gateway_mac: Some("aa:bb:cc:00:11:22".into()),
                subnet: Some(Subnet {
                    addr: Ipv4Addr::new(192, 168, 1, 0),
                    prefix: 24
                }),
            }]
        );
        assert_eq!(
            "192.168.1.0/24".parse::<Subnet>().map(|s| s.to_string()),
            Ok("192.168.1.0/24".into())
        );
    }

    #[test]
    fn mac_normalisation() {
        assert_eq!(
            normalize_mac("AA-BB-CC-DD-EE-0F").as_deref(),
            Some("aa:bb:cc:dd:ee:0f")
        );
        assert_eq!(normalize_mac("00:00:00:00:00:00"), None);
        assert_eq!(normalize_mac("nope"), None);
    }

    /// Against this computer's NetworkManager (`cargo test -p
    /// stillwater-sys -- --ignored`). Prints kinds and counts only.
    #[test]
    #[ignore = "reads the real network state"]
    fn real_probe_smoke() -> io::Result<()> {
        let mut p = NmProbe::default();
        let links = p.links()?;
        let kinds: Vec<&str> = links
            .iter()
            .map(|l| match l {
                Link::Wifi { .. } => "wifi",
                Link::Wired {
                    gateway_mac: Some(_),
                    subnet: Some(_),
                    ..
                } => "wired",
                Link::Wired { .. } => "wired (incomplete)",
                Link::Unidentified { .. } => "unidentified",
            })
            .collect();
        println!("links: {kinds:?}; in range: {}", p.nearby()?.len());
        Ok(())
    }

    #[test]
    fn probe_reads_kernel_tables() -> io::Result<()> {
        let d = tempfile::tempdir()?;
        let sys = d.path().join("sys");
        let proc_net = d.path().join("proc");
        std::fs::create_dir_all(sys.join("eth0/device"))?;
        std::fs::create_dir_all(&proc_net)?;
        std::fs::write(
            proc_net.join("route"),
            "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n\
             eth0\t00000000\t0100000A\t0003\t0\t0\t100\t00000000\n\
             eth0\t0000000A\t00000000\t0001\t0\t0\t100\t0000FFFF\n",
        )?;
        std::fs::write(
            proc_net.join("arp"),
            "IP address HW type Flags HW address Mask Device\n10.0.0.1 0x1 0x2 02:00:00:00:00:01 * eth0\n",
        )?;
        let mut p = NmProbe {
            sys_net: sys,
            proc_net,
            timeout: Duration::from_secs(1),
        };
        // No Wi-Fi interface: nmcli is never run.
        let links = p.links()?;
        assert!(
            matches!(&links[..], [Link::Wired { gateway_mac: Some(m), subnet: Some(s), .. }] if m == "02:00:00:00:00:01" && s.to_string() == "10.0.0.0/16")
        );
        assert_eq!(p.nearby()?, Vec::new());
        Ok(())
    }
}

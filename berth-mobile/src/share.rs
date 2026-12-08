//! Phones plugged into another box, set up with switches in Shipyard.
//!
//! On the box with the phones, a switch per tailnet box ("share:<box>")
//! lets that box in. While one is on, a LaunchAgent runs `share-serve`: it
//! listens on this box's tailnet address only, asks Tailscale who connects
//! (`tailscale whois`) and, for a box that is let in, runs this box's own
//! mobile plugin (`berthd plugin-mcp mobile mobile`, so what was allowed
//! here is what runs) with the connection as its stdio.
//!
//! On the box that borrows, a switch per box that shares with it
//! ("use:<box>"); while one is on, `berth-mobile mcp` is that connection.
//! Every phone action, lock, helper and proxy stays where the phones are.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::util::{Error, Result, log};

pub const PORT: u16 = 7390;
const LABEL: &str = "vn.berthmobile.share";
/// Set for the plugin a shared connection runs, so it never relays onward.
pub const SHARED_ENV: &str = "BERTH_MOBILE_SHARED";
const SHARE: &str = "share:";
const USE: &str = "use:";

// ---- Tailscale ----------------------------------------------------------

fn tailscale() -> Option<PathBuf> {
    [
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/usr/bin/tailscale",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.exists())
}

fn tailscale_json(args: &[&str]) -> Option<Value> {
    let out = Command::new(tailscale()?)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| serde_json::from_slice(&out.stdout).ok())
        .flatten()
}

/// "mac-m4-02" from "mac-m4-02.tail1234.ts.net."
fn short(dns: &str) -> String {
    dns.split('.').next().unwrap_or("").to_lowercase()
}

pub struct Peer {
    pub name: String,
    pub ip: IpAddr,
    pub online: bool,
}

struct Tailnet {
    me: String,
    my_ip: Option<IpAddr>,
    peers: Vec<Peer>,
}

fn tailnet() -> Option<Tailnet> {
    let v = tailscale_json(&["status", "--json"])?;
    let ip = |n: &Value| {
        n["TailscaleIPs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| i.as_str()?.parse::<IpAddr>().ok())
            .find(IpAddr::is_ipv4)
    };
    let mut peers: Vec<Peer> = v["Peer"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        // boxes only: phones and tablets don't run berth
        .filter(|p| matches!(p["OS"].as_str(), Some("macOS" | "linux" | "windows")))
        .filter_map(|p| {
            Some(Peer {
                name: short(p["DNSName"].as_str()?),
                ip: ip(p)?,
                online: p["Online"].as_bool().unwrap_or(false),
            })
        })
        .filter(|p| !p.name.is_empty())
        .collect();
    peers.sort_by(|a, b| a.name.cmp(&b.name));
    Some(Tailnet {
        me: short(v["Self"]["DNSName"].as_str().unwrap_or("")),
        my_ip: ip(&v["Self"]),
        peers,
    })
}

/// The tailnet box at `ip`, as Tailscale knows it (not what it claims).
fn whois(ip: IpAddr) -> Option<String> {
    let v = tailscale_json(&["whois", "--json", &ip.to_string()])?;
    Some(short(v["Node"]["Name"].as_str()?)).filter(|n| !n.is_empty())
}

// ---- switches -------------------------------------------------------------

fn on_with(prefix: &str) -> Vec<String> {
    crate::settings::stored_true()
        .into_iter()
        .filter_map(|k| k.strip_prefix(prefix).map(str::to_string))
        .collect()
}

/// Boxes this box lets use its phones.
pub fn sharing_with() -> Vec<String> {
    on_with(SHARE)
}

/// The box whose phones this box uses (switch "use:<box>"), unless this
/// process serves a shared connection itself.
pub fn using() -> Option<String> {
    if std::env::var_os(SHARED_ENV).is_some() {
        return None;
    }
    on_with(USE).into_iter().next()
}

/// The switches for other boxes, after the plugin's own.
pub fn settings_items() -> Vec<Value> {
    let Some(net) = tailnet() else {
        return vec![];
    };
    let stored = crate::settings::stored_true();
    let mut items = Vec::new();
    for p in &net.peers {
        let key = format!("{SHARE}{}", p.name);
        let on = stored.contains(&key);
        if p.online || on {
            items.push(json!({
                "key": key,
                "label": format!("Cho box {} dùng điện thoại cắm ở máy này", p.name),
                "description": format!("Agent trên {} điều khiển được điện thoại và iPhone cắm vào {} (qua tailnet, chỉ box này). Tắt là thu hồi ngay.", p.name, net.me),
                "value": on,
                "warning": "Agent của box kia thấy và thao tác được mọi thứ trên điện thoại cắm ở máy này, như agent tại chỗ.",
            }));
        }
    }
    // boxes that share with this one (asked in parallel, briefly)
    let asks: Vec<_> = net
        .peers
        .iter()
        .filter(|p| p.online)
        .map(|p| {
            let (name, ip) = (p.name.clone(), p.ip);
            std::thread::spawn(move || (name, hello(ip, true, Duration::from_millis(800))))
        })
        .collect();
    for a in asks {
        let Ok((name, answer)) = a.join() else {
            continue;
        };
        let key = format!("{USE}{name}");
        let on = stored.contains(&key);
        if answer.as_ref().is_ok_and(|v| v["ok"] == true) || on {
            items.push(json!({
                "key": key,
                "label": format!("Dùng điện thoại cắm ở box {name}"),
                "description": format!("Agent trên máy này dùng điện thoại và iPhone cắm vào {name} thay cho điện thoại cắm ở đây. Bật một box thôi."),
                "value": on,
            }));
        }
    }
    items
}

// ---- the connection ---------------------------------------------------------

/// Opens a connection to `ip` and says hello; the answer tells whether that
/// box lets this one in. `probe` only asks.
fn hello(ip: IpAddr, probe: bool, timeout: Duration) -> Result<Value> {
    let (stream, answer) = connect(ip, probe, timeout)?;
    drop(stream);
    Ok(answer)
}

fn connect(ip: IpAddr, probe: bool, timeout: Duration) -> Result<(TcpStream, Value)> {
    let addr = SocketAddr::new(ip, PORT);
    let mut s = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| Error::other(format!("{addr}: {e}")))?;
    s.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let hi = json!({"berth-mobile": env!("CARGO_PKG_VERSION"), "probe": probe});
    writeln!(s, "{hi}").map_err(|e| Error::other(e.to_string()))?;
    let mut line = String::new();
    BufReader::new(s.try_clone().map_err(|e| Error::other(e.to_string()))?)
        .read_line(&mut line)
        .map_err(|e| Error::other(format!("{addr}: {e}")))?;
    s.set_read_timeout(None).ok();
    let v: Value = serde_json::from_str(&line)
        .map_err(|_| Error::other(format!("{addr} isn't berth-mobile sharing")))?;
    Ok((s, v))
}

fn peer_ip(name: &str) -> Result<IpAddr> {
    let net = tailnet().ok_or_else(|| Error::other("Tailscale isn't running on this box"))?;
    if name == net.me {
        // never listed as a switch; reachable for a check on the box itself
        return net
            .my_ip
            .ok_or_else(|| Error::other("this box has no tailnet address"));
    }
    net.peers
        .iter()
        .find(|p| p.name == name)
        .map(|p| p.ip)
        .ok_or_else(|| Error::other(format!("box {name} isn't in this tailnet")))
}

/// For `status` on a borrowing box: None when `name` lets this box in.
pub fn check(name: &str) -> Option<String> {
    let r = peer_ip(name).and_then(|ip| hello(ip, true, Duration::from_secs(3)));
    match r {
        Ok(v) if v["ok"] == true => None,
        Ok(_) => Some(format!(
            "Box {name} chưa cho máy này dùng điện thoại: trên {name} bật “Cho box … dùng điện thoại cắm ở máy này” (Settings → Plugins → Mobile)"
        )),
        Err(e) => Some(format!(
            "Không kết nối được tới box {name} (nơi cắm điện thoại): {}. Box đó cần bật, có plugin Mobile ≥ 0.6 và bật chia sẻ cho máy này",
            e.message
        )),
    }
}

/// `berth-mobile mcp` on a borrowing box: the other box's plugin over the
/// tailnet, stdio passed straight through.
pub fn relay(name: &str) -> ! {
    let fail = |m: String| -> ! {
        log(&format!("berth-mobile: {m}"));
        std::process::exit(1)
    };
    let ip = peer_ip(name).unwrap_or_else(|e| fail(e.message));
    let (stream, answer) =
        connect(ip, false, Duration::from_secs(5)).unwrap_or_else(|e| fail(e.message));
    if answer["ok"] != true {
        fail(format!(
            "box {name} doesn't share its phones with this box: turn it on there (Settings → Plugins → Mobile)"
        ));
    }
    log(&format!(
        "berth-mobile {}: using the phones of {name} (berth-mobile {})",
        env!("CARGO_PKG_VERSION"),
        answer["version"].as_str().unwrap_or("?")
    ));
    let mut down = stream.try_clone().unwrap_or_else(|e| fail(e.to_string()));
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut down);
        let _ = down.shutdown(std::net::Shutdown::Write);
    });
    let mut from = stream;
    let _ = std::io::copy(&mut from, &mut std::io::stdout().lock());
    drop(up);
    std::process::exit(0)
}

// ---- the server (box with the phones) ----------------------------------------

fn berthd() -> PathBuf {
    let local = crate::util::home().join(".local/bin/berthd");
    if local.exists() {
        local
    } else {
        PathBuf::from("berthd")
    }
}

fn serve_one(mut s: TcpStream, me: &str) {
    let Ok(peer) = s.peer_addr() else { return };
    s.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut line = String::new();
    {
        let Ok(c) = s.try_clone() else { return };
        // a short line only: anything else isn't a berth-mobile client
        if BufReader::new(c.take(4096)).read_line(&mut line).is_err() {
            return;
        }
    }
    let hi: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
    if hi["berth-mobile"].as_str().is_none() {
        return;
    }
    let who = whois(peer.ip());
    let allowed = who
        .as_ref()
        .is_some_and(|w| crate::settings::get(&format!("{SHARE}{w}")));
    let answer = json!({
        "ok": allowed,
        "box": me,
        "version": env!("CARGO_PKG_VERSION"),
        "error": if allowed { Value::Null } else { json!(format!("{me} doesn't share its phones with {}", who.as_deref().unwrap_or("this address"))) },
    });
    if writeln!(s, "{answer}").is_err() || !allowed || hi["probe"] == true {
        return;
    }
    let who = who.unwrap_or_default();
    log(&format!("share: {who} ({peer}) connected"));
    s.set_read_timeout(None).ok();
    let child = Command::new(berthd())
        .args(["plugin-mcp", "mobile", "mobile"])
        .env(SHARED_ENV, &who)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            log(&format!("share: couldn't start the plugin: {e}"));
            return;
        }
    };
    let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return;
    };
    let Ok(mut from) = s.try_clone() else { return };
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut from, &mut stdin);
    });
    let _ = std::io::copy(&mut stdout, &mut s);
    let _ = s.shutdown(std::net::Shutdown::Both);
    // the client went away: stop the plugin (it cleans up on SIGTERM)
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let _ = child.wait();
    let _ = up.join();
    log(&format!("share: {who} disconnected"));
}

fn modified(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// `share-serve`: what the LaunchAgent runs while this box shares.
pub fn serve() -> ! {
    let _ = crate::paths::ensure_private(&crate::paths::state_dir());
    if std::env::var_os("LOG_FILE").is_none() {
        unsafe { std::env::set_var("LOG_FILE", crate::paths::state_dir().join("share.log")) };
    }
    let exe = std::env::current_exe().ok();
    let built = exe.as_deref().and_then(modified);
    // housekeeping: stop when sharing is off, restart (KeepAlive) on update
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(20));
            if sharing_with().is_empty() {
                log("share: turned off, stopping");
                let _ = std::fs::remove_file(plist());
                std::process::exit(0);
            }
            if exe.as_deref().and_then(modified) != built {
                log("share: plugin updated, restarting");
                std::process::exit(75);
            }
        }
    });
    loop {
        let net = tailnet();
        let (me, ip) = match &net {
            Some(Tailnet {
                me,
                my_ip: Some(ip),
                ..
            }) => (me.clone(), *ip),
            _ => {
                log("share: Tailscale isn't up, retrying in 30 s");
                std::thread::sleep(Duration::from_secs(30));
                continue;
            }
        };
        let listener = match TcpListener::bind(SocketAddr::new(ip, PORT)) {
            Ok(l) => l,
            Err(e) => {
                log(&format!(
                    "share: can't listen on {ip}:{PORT}: {e}; retrying in 30 s"
                ));
                std::thread::sleep(Duration::from_secs(30));
                continue;
            }
        };
        log(&format!(
            "share: berth-mobile {} on {ip}:{PORT}, sharing with {:?}",
            env!("CARGO_PKG_VERSION"),
            sharing_with()
        ));
        for conn in listener.incoming() {
            match conn {
                Ok(s) => {
                    let me = me.clone();
                    std::thread::spawn(move || serve_one(s, &me));
                }
                Err(e) => log(&format!("share: accept: {e}")),
            }
        }
    }
}

// ---- the LaunchAgent --------------------------------------------------------

fn plist() -> PathBuf {
    crate::util::home().join(format!("Library/LaunchAgents/{LABEL}.plist"))
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn plist_text(exe: &Path, settings: &Path, log: &Path) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array><string>{}</string><string>share-serve</string></array>
  <key>EnvironmentVariables</key>
  <dict><key>BERTH_PLUGIN_SETTINGS</key><string>{}</string><key>HOME</key><string>{}</string></dict>
  <key>StandardErrorPath</key><string>{}</string>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ProcessType</key><string>Background</string>
</dict>
</plist>
"#,
        xml(&exe.display().to_string()),
        xml(&settings.display().to_string()),
        xml(&crate::util::home().display().to_string()),
        xml(&log.display().to_string())
    )
}

fn launchctl(args: &[&str]) -> bool {
    Command::new("/bin/launchctl")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Starts or stops the sharing LaunchAgent to match the switches. Run when
/// Shipyard lists settings or asks for status, and by `setup`.
pub fn reconcile() {
    if std::env::var_os(SHARED_ENV).is_some() {
        return;
    }
    let Some(settings) = std::env::var_os("BERTH_PLUGIN_SETTINGS").map(PathBuf::from) else {
        return;
    };
    let target = format!("gui/{}/{LABEL}", unsafe { libc::getuid() });
    let domain = format!("gui/{}", unsafe { libc::getuid() });
    let path = plist();
    if sharing_with().is_empty() {
        if path.exists() {
            launchctl(&["bootout", &target]);
            let _ = std::fs::remove_file(&path);
        }
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let _ = crate::paths::ensure_private(&crate::paths::state_dir());
    let want = plist_text(
        &exe,
        &settings,
        &crate::paths::state_dir().join("share.log"),
    );
    if std::fs::read_to_string(&path).ok().as_deref() != Some(want.as_str()) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        launchctl(&["bootout", &target]);
        if std::fs::write(&path, &want).is_ok() {
            launchctl(&["bootstrap", &domain, &path.to_string_lossy()]);
        }
    } else if !launchctl(&["print", &target]) {
        launchctl(&["bootstrap", &domain, &path.to_string_lossy()]);
    } else if !serving() {
        launchctl(&["kickstart", &target]);
    }
}

/// Whether this box's share server answers (it says no to itself).
pub fn serving() -> bool {
    tailnet()
        .and_then(|n| n.my_ip)
        .is_some_and(|ip| hello(ip, true, Duration::from_secs(2)).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names_and_plist() {
        assert_eq!(short("Mac-M4-02.tail1234.ts.net."), "mac-m4-02");
        let p = plist_text(
            Path::new("/a b/berth-mobile"),
            Path::new("/x&y/mobile.json"),
            Path::new("/l/share.log"),
        );
        assert!(p.contains("<string>/a b/berth-mobile</string><string>share-serve</string>"));
        assert!(p.contains("/x&amp;y/mobile.json"));
    }
}

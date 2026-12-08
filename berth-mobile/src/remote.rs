//! Using the phones plugged into another box. This box's `berth-mobile mcp`
//! hands its stdio to `ssh`; on the other box the key may only run that
//! box's own mobile plugin (`berthd plugin-mcp mobile mobile`, forced in
//! authorized_keys), so everything (adb, WebDriverAgent, iPhone Mirroring,
//! the net proxy, device locks) runs where the phones are.
//!
//!   box that borrows:        berth-mobile remote user@host   (makes a key, prints it)
//!                            berth-mobile remote --off
//!   box with the phones:     berth-mobile allow-remote '<the printed key>'

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use crate::util::{Error, Result, home};

fn dir() -> PathBuf {
    crate::paths::state_dir().join("remote")
}

fn config() -> PathBuf {
    dir().join("remote.json")
}

fn key() -> PathBuf {
    dir().join("id_ed25519")
}

/// `user@host` when this box uses another box's phones
/// ($BERTH_MOBILE_REMOTE overrides the file; "off" turns it off).
pub fn target() -> Option<String> {
    if let Some(t) = std::env::var_os("BERTH_MOBILE_REMOTE") {
        let t = t.to_string_lossy().trim().to_string();
        return (!t.is_empty() && t != "off").then_some(t);
    }
    let v: Value = serde_json::from_slice(&std::fs::read(config()).ok()?).ok()?;
    v["host"]
        .as_str()
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

fn ssh(target: &str) -> Command {
    let mut c = Command::new("/usr/bin/ssh");
    c.args(["-T", "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes"])
        .args(["-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15"])
        .args(["-o", "ServerAliveCountMax=3"])
        // first use trusts the host (inside the tailnet), later ones check it
        .args(["-o", "StrictHostKeyChecking=accept-new", "-o"])
        .arg(format!(
            "UserKnownHostsFile={}",
            dir().join("known_hosts").display()
        ))
        .arg("-i")
        .arg(key())
        .arg("--")
        .arg(target);
    c
}

/// Becomes ssh to the other box's MCP server (stdio passes straight through).
pub fn exec_mcp(target: &str) -> ! {
    use std::os::unix::process::CommandExt;
    crate::util::log(&format!(
        "berth-mobile {}: using the phones of {target} over ssh",
        env!("CARGO_PKG_VERSION")
    ));
    let err = ssh(target).exec();
    eprintln!("berth-mobile: couldn't start ssh: {err}");
    std::process::exit(1)
}

/// The other box's berth-mobile version, or why it can't be reached.
pub fn check(target: &str) -> std::result::Result<String, String> {
    let mut child = ssh(target)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't start ssh: {e}"))?;
    let mut stdin = child.stdin.take().expect("piped");
    let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "berth-mobile-status", "version": env!("CARGO_PKG_VERSION")}}});
    let _ = writeln!(stdin, "{hello}");
    let stdout = child.stdout.take().expect("piped");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    let line = rx.recv_timeout(Duration::from_secs(20)).unwrap_or_default();
    drop(stdin);
    let _ = child.kill();
    let mut err = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    let _ = child.wait();
    let v: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
    match v["result"]["serverInfo"]["version"].as_str() {
        Some(version) => Ok(version.to_string()),
        None => Err(err
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .unwrap_or("no answer")
            .trim()
            .to_string()),
    }
}

/// `remote user@host`: makes this box's key (once), saves the target and
/// prints what to run on the other box.
pub fn setup(target: &str) -> Result<()> {
    if target == "--off" || target == "off" {
        let _ = std::fs::remove_file(config());
        println!("This box uses its own phones again.");
        return Ok(());
    }
    if target.starts_with('-') || target.contains(char::is_whitespace) {
        return Err(Error::other("usage: berth-mobile remote user@host | --off"));
    }
    crate::paths::ensure_private(&dir()).map_err(|e| Error::other(e.to_string()))?;
    if !key().exists() {
        let host = crate::util::hostname();
        let ok = Command::new("/usr/bin/ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C"])
            .arg(format!("berth-mobile@{host}"))
            .arg("-f")
            .arg(key())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return Err(Error::other("ssh-keygen failed"));
        }
    }
    std::fs::write(config(), json!({"host": target}).to_string())
        .map_err(|e| Error::other(e.to_string()))?;
    let public = std::fs::read_to_string(key().with_extension("pub"))
        .map_err(|e| Error::other(e.to_string()))?;
    println!(
        "This box now uses the phones of {target}.\n\
         On {target}, with the mobile plugin installed, run once:\n\n  \
         berth-mobile allow-remote '{}'\n\n\
         (the plugin's binary is ~/.berth/plugins/mobile/bin/berth-mobile). Then check here with: berth-mobile status",
        public.trim()
    );
    Ok(())
}

fn berthd() -> PathBuf {
    let local = home().join(".local/bin/berthd");
    if local.exists() {
        return local;
    }
    PathBuf::from("berthd")
}

/// The authorized_keys line for `public`: only the mobile plugin's MCP
/// server, no shell, no forwarding.
fn authorized_line(public: &str, berthd: &Path) -> Result<String> {
    let parts: Vec<&str> = public.split_whitespace().collect();
    let ok = parts.len() >= 2
        && parts[0] == "ssh-ed25519"
        && parts[1]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c));
    if !ok || public.contains(['"', '\n']) {
        return Err(Error::other(
            "give the key line `berth-mobile remote` printed (ssh-ed25519 AAAA… berth-mobile@…)",
        ));
    }
    Ok(format!(
        "command=\"{} plugin-mcp mobile mobile\",restrict {} {}",
        berthd.display(),
        parts[0],
        parts[1..].join(" ")
    ))
}

/// `allow-remote '<key>'`: lets that key run this box's mobile plugin.
pub fn allow(public: &str) -> Result<()> {
    let line = authorized_line(public.trim(), &berthd())?;
    let blob = public.split_whitespace().nth(1).unwrap_or_default();
    let ssh_dir = home().join(".ssh");
    crate::paths::ensure_private(&ssh_dir).map_err(|e| Error::other(e.to_string()))?;
    let file = ssh_dir.join("authorized_keys");
    let current = std::fs::read_to_string(&file).unwrap_or_default();
    if current
        .lines()
        .any(|l| l.split_whitespace().any(|w| w == blob))
    {
        println!("That key is already in {}.", file.display());
    } else {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&file)
            .map_err(|e| Error::other(e.to_string()))?;
        let sep = if current.is_empty() || current.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        writeln!(f, "{sep}{line}").map_err(|e| Error::other(e.to_string()))?;
        println!("Added to {}: {line}", file.display());
    }
    if std::net::TcpStream::connect_timeout(
        &"127.0.0.1:22".parse().unwrap(),
        Duration::from_secs(2),
    )
    .is_err()
    {
        println!(
            "Remote Login looks off: turn it on in System Settings → General → Sharing → Remote Login."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorized_line_forces_the_plugin_and_rejects_odd_keys() {
        let b = Path::new("/Users/x/.local/bin/berthd");
        assert_eq!(
            authorized_line("ssh-ed25519 AAAAC3Nz+/= berth-mobile@mac-m4", b).unwrap(),
            "command=\"/Users/x/.local/bin/berthd plugin-mcp mobile mobile\",restrict ssh-ed25519 AAAAC3Nz+/= berth-mobile@mac-m4"
        );
        assert!(authorized_line("ssh-rsa AAAA x", b).is_err());
        assert!(authorized_line("command=\"sh\" ssh-ed25519 AAAA", b).is_err());
        assert!(authorized_line("ssh-ed25519 AA\"AA", b).is_err());
    }
}

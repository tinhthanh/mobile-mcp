//! "Berth Mobile Mirroring.app": the helper that drives iPhone Mirroring for
//! processes macOS won't let control the computer.
//!
//! macOS grants Accessibility and Screen Recording to the app responsible
//! for a process, not to the process. Agents run under berthd (a LaunchAgent,
//! ad-hoc signed, replaced on every update), so a grant there never sticks.
//! The plugin ships this small app instead: the berth-mobile binary in an app
//! bundle signed with the team's Apple Development certificate, so a grant
//! survives updates. `open` starts it as its own responsible app; it serves
//! mirroring requests on a Unix socket in the state folder (this user only)
//! and quits after a while unused.
//!
//! The release signs it (`sign-mirroring-helper`) and ships it as
//! mirroring-helper.zip beside `bin/`, its SHA-256 compiled into the binary.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::util::{Error, Result, log, run, sleep_ms, unix_secs};

pub const APP: &str = "Berth Mobile Mirroring.app";
pub const BUNDLE_ID: &str = "vn.berthmobile.mirroring";
const ZIP: &str = "mirroring-helper.zip";
/// The helper quits after this long without a request.
const IDLE_SECS: u64 = 15 * 60;

/// The SHA-256 of the helper this build ships with, if any.
const BUNDLED_SHA256: Option<&str> = option_env!("BERTH_MOBILE_MIRROR_SHA256");

static IN_HELPER: AtomicBool = AtomicBool::new(false);
/// A request is being handled (a PIN dialog may be open for minutes).
static BUSY: AtomicBool = AtomicBool::new(false);
/// The helper's socket, removed when it quits.
static SOCK: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Whether this process is the helper app.
pub fn in_helper() -> bool {
    IN_HELPER.load(Ordering::Relaxed)
}

/// The plugin's helper, when this build ships one and the file beside
/// `bin/` is it.
fn bundled_zip() -> Option<PathBuf> {
    let want = BUNDLED_SHA256.filter(|s| !s.is_empty())?;
    let dir = std::env::var_os("BERTH_PLUGIN_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()?
                .parent()?
                .parent()
                .map(Path::to_path_buf)
        })?;
    let zip = dir.join(ZIP);
    (crate::fetch::file_sha256(&zip).ok()? == want).then_some(zip)
}

/// Whether this plugin build ships the helper.
pub fn available() -> bool {
    bundled_zip().is_some()
}

/// The unpacked helper app (unpacked once per build).
fn app() -> Result<PathBuf> {
    let zip = bundled_zip()
        .ok_or_else(|| Error::actionable("this plugin build ships no iPhone Mirroring helper"))?;
    let sha = BUNDLED_SHA256.unwrap_or_default();
    let out = crate::paths::state_dir()
        .join("mirroring-helper")
        .join(&sha[..16]);
    let app = out.join(APP);
    if !app.join("Contents/MacOS/berth-mobile").is_file() {
        let _ = std::fs::remove_dir_all(&out);
        crate::paths::ensure_private(&out)?;
        let mut unzip = Command::new("/usr/bin/ditto");
        unzip.arg("-x").arg("-k").arg(&zip).arg(&out);
        run(unzip, Duration::from_secs(60), false)?;
    }
    Ok(app)
}

/// One socket per helper build: after an update the plugin must not talk to
/// the previous helper, still running until it idles out.
fn sock() -> PathBuf {
    let name = match BUNDLED_SHA256.filter(|s| s.len() >= 16) {
        Some(sha) => format!("helper-{}.sock", &sha[..16]),
        None => "mirroring.sock".to_string(),
    };
    crate::paths::run_dir().join(name)
}

/// Where the helper leaves a screenshot for the caller (who deletes it).
pub fn shot_path() -> PathBuf {
    crate::paths::run_dir().join(format!("mirroring-{}.png", unix_secs()))
}

fn connect() -> Option<UnixStream> {
    UnixStream::connect(sock()).ok()
}

/// Starts the helper and waits for its socket. `quiet`: a request that isn't
/// about iPhone Mirroring, so no permission window for it.
fn start(quiet: bool) -> Result<UnixStream> {
    let app = app()?;
    crate::paths::ensure_private(&crate::paths::run_dir())?;
    let mut open = Command::new("/usr/bin/open");
    // -g: don't bring it forward; -j: launch hidden
    open.args(["-g", "-j", "-a"])
        .arg(&app)
        .arg("--args")
        .arg("mirror-serve")
        .arg(sock());
    if quiet {
        open.arg("--quiet");
    }
    run(open, Duration::from_secs(15), false)?;
    for _ in 0..40 {
        if let Some(s) = connect() {
            return Ok(s);
        }
        sleep_ms(200);
    }
    Err(Error::other(
        "the iPhone Mirroring helper didn't start (see mirroring-helper.log in berth-mobile's state folder)",
    ))
}

/// Sends one request to the helper (starting it when needed).
pub fn call(req: &Value) -> Result<Value> {
    send(req, false)
}

/// A request that isn't about iPhone Mirroring (the PIN): starting the
/// helper for it doesn't show the Mirroring permission window, and the person
/// may take a while to type a PIN.
pub fn call_quiet(req: &Value) -> Result<Value> {
    send(req, true)
}

fn send(req: &Value, quiet: bool) -> Result<Value> {
    let stream = match connect() {
        Some(s) => s,
        None => start(quiet)?,
    };
    stream.set_read_timeout(Some(Duration::from_secs(if quiet { 330 } else { 90 })))?;
    let mut w = stream.try_clone()?;
    w.write_all(format!("{req}\n").as_bytes())?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let v: Value = serde_json::from_str(line.trim())
        .map_err(|_| Error::other("the iPhone Mirroring helper gave no answer"))?;
    match v.get("error").and_then(Value::as_str) {
        Some(e) => Err(Error {
            actionable: v["actionable"].as_bool().unwrap_or(false),
            message: e.to_string(),
        }),
        None => Ok(v),
    }
}

/// The uid of the process on the other end of `s`.
fn peer_uid(s: &UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let (mut uid, mut gid) = (0, 0);
    (unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) } == 0).then_some(uid)
}

/// `mirror-serve <socket>`: the helper app's main loop.
pub fn serve(sock: &Path, quiet: bool) -> ! {
    IN_HELPER.store(true, Ordering::Relaxed);
    let _ = SOCK.set(sock.to_path_buf());
    let log_file = crate::paths::state_dir().join("mirroring-helper.log");
    // SAFETY: set before any thread starts
    unsafe { std::env::set_var("LOG_FILE", &log_file) };
    if let Some(dir) = sock.parent() {
        let _ = crate::paths::ensure_private(dir);
    }
    if UnixStream::connect(sock).is_ok() {
        log("iPhone Mirroring helper: another one is serving");
        std::process::exit(0);
    }
    let _ = std::fs::remove_file(sock);
    let listener = match UnixListener::bind(sock) {
        Ok(l) => l,
        Err(e) => {
            log(&format!(
                "iPhone Mirroring helper: can't listen on {}: {e}",
                sock.display()
            ));
            std::process::exit(1);
        }
    };
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(sock, std::fs::Permissions::from_mode(0o600));
    }
    log(&format!(
        "iPhone Mirroring helper {} serving",
        env!("CARGO_PKG_VERSION")
    ));
    // missing permissions: show the window that walks the person through them
    if !quiet && crate::mirroring::permission_problem().is_some() {
        permissions_window(false);
    }

    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.store(unix_secs(), Ordering::Relaxed);
    let owned = sock.to_path_buf();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(30));
            if unix_secs().saturating_sub(LAST.load(Ordering::Relaxed)) > IDLE_SECS {
                let _ = std::fs::remove_file(&owned);
                log("iPhone Mirroring helper: idle, quitting");
                std::process::exit(0);
            }
        }
    });

    let me = unsafe { libc::getuid() };
    for stream in listener.incoming().flatten() {
        LAST.store(unix_secs(), Ordering::Relaxed);
        if peer_uid(&stream) != Some(me) {
            continue;
        }
        let Ok(mut w) = stream.try_clone() else {
            continue;
        };
        let mut line = String::new();
        if BufReader::new(stream).read_line(&mut line).is_err() {
            continue;
        }
        let mut quit = false;
        BUSY.store(true, Ordering::SeqCst);
        let answer = match serde_json::from_str::<Value>(line.trim()) {
            Ok(req)
                if matches!(
                    req["op"].as_str(),
                    Some("pin-window" | "pin-forget" | "unlock")
                ) =>
            {
                match crate::pin::handle(&req) {
                    Ok(v) => v,
                    Err(e) => json!({"error": e.message, "actionable": e.actionable}),
                }
            }
            Ok(req) if req["op"] == "permissions" => {
                permissions_window(true);
                json!({"problem": crate::mirroring::permission_problem()})
            }
            Ok(req) => match crate::mirroring::handle(&req) {
                Ok(v) => {
                    // macOS applies a new grant (Screen Recording) only to a
                    // fresh process: quit, the next call starts one
                    quit = v["problem"]
                        .as_str()
                        .is_some_and(|p| p.starts_with("macOS hasn't allowed"));
                    v
                }
                Err(e) => json!({"error": e.message, "actionable": e.actionable}),
            },
            Err(_) => json!({"error": "bad request"}),
        };
        let _ = w.write_all(format!("{answer}\n").as_bytes());
        BUSY.store(false, Ordering::SeqCst);
        LAST.store(unix_secs(), Ordering::Relaxed);
        if quit {
            let _ = std::fs::remove_file(sock);
            log("iPhone Mirroring helper: missing permissions, quitting until the next call");
            std::process::exit(0);
        }
    }
    std::process::exit(0)
}

fn permissions_file() -> PathBuf {
    crate::paths::state_dir().join("mirroring-helper.permissions")
}

/// The helper writes what macOS lets it do ("ax sc", 0/1 each).
pub fn record_permissions(ax: bool, sc: bool) {
    let _ = std::fs::write(permissions_file(), format!("{} {}", ax as u8, sc as u8));
}

/// For `status`: what to tell the person when the helper last found a
/// permission missing. Starts nothing; None before the helper's first run
/// (it shows its window itself then, and grants from 0.4.6 carry over).
pub fn permissions_problem() -> Option<&'static str> {
    let s = std::fs::read_to_string(permissions_file()).ok()?;
    (s.trim() != "1 1").then_some(
        "Chế độ iPhone Mirroring cần quyền Accessibility và Screen Recording cho app \u{201c}Berth Mobile Mirroring\u{201d}: bấm Set up… rồi làm theo cửa sổ hiện ra",
    )
}

/// Whether the helper last found both permissions granted (no window then).
pub fn permissions_ok() -> bool {
    std::fs::read_to_string(permissions_file()).is_ok_and(|s| s.trim() == "1 1")
}

/// For `setup`: has the helper show its permission window.
pub fn open_permissions_window() -> Result<()> {
    call(&json!({"op": "permissions"})).map(drop)
}

/// The permission window's program and the app it belongs to, when this
/// process runs from the helper app.
fn window_program() -> Option<(PathBuf, PathBuf)> {
    let exe = std::env::current_exe().ok()?;
    let macos = exe.parent()?;
    let app = macos.parent()?.parent()?.to_path_buf();
    let program = macos.join(PERMISSIONS);
    program.is_file().then_some((program, app))
}

/// Shows the permission window (one at a time). Unasked, at most every ten
/// minutes, so agents retrying don't keep throwing it at the person.
fn permissions_window(force: bool) {
    let run_dir = crate::paths::run_dir();
    let pid_file = run_dir.join("permissions-window.pid");
    let open = std::fs::read_to_string(&pid_file)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .is_some_and(crate::util::alive);
    if open {
        return;
    }
    let shown = run_dir.join("permissions-window.shown");
    let recent = std::fs::metadata(&shown)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(600));
    if recent && !force {
        return;
    }
    let _ = std::fs::write(&shown, b"");
    let Some((program, app)) = window_program() else {
        // an older helper without the window: macOS's own prompts
        crate::mirroring::ask_permissions();
        return;
    };
    match Command::new(program).arg(app).spawn() {
        Ok(mut child) => {
            let _ = std::fs::write(&pid_file, child.id().to_string());
            log("iPhone Mirroring helper: showing the permission window");
            // both granted (it exits 0): a grant made just now isn't visible
            // to this process (Screen Recording), so quit and let the next
            // call start anew; not while a request (a PIN dialog) is open
            std::thread::spawn(move || {
                if child.wait().is_ok_and(|s| s.success())
                    && crate::mirroring::permission_problem().is_some()
                {
                    if let Some(sock) = SOCK.get() {
                        let _ = std::fs::remove_file(sock);
                    }
                    while BUSY.load(Ordering::SeqCst) {
                        sleep_ms(200);
                    }
                    log(
                        "iPhone Mirroring helper: permissions granted, restarting on the next call",
                    );
                    std::process::exit(0);
                }
            });
        }
        Err(e) => log(&format!("iPhone Mirroring helper: permission window: {e}")),
    }
}

/// The permission window inside the helper app (native/permissions.swift).
const PERMISSIONS: &str = "berth-permissions";
const PERMISSIONS_SWIFT: &str = include_str!("../../native/permissions.swift");

/// `sign-mirroring-helper <binary> <out.zip>`: wraps `binary` (a build of
/// berth-mobile) in the helper app, signs it with this Mac's Apple
/// Development identity and zips it for a plugin build to ship.
pub fn make(binary: &Path, out: &Path) -> Result<()> {
    let work = std::env::temp_dir().join(format!("berth-mobile-helper-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    let app = work.join(APP);
    let macos = app.join("Contents/MacOS");
    std::fs::create_dir_all(&macos)?;
    std::fs::copy(binary, macos.join("berth-mobile"))?;
    // the permission and PIN windows, for both kinds of Mac
    for (name, swift) in [
        (PERMISSIONS, PERMISSIONS_SWIFT),
        (crate::pin::WINDOW, crate::pin::WINDOW_SWIFT),
    ] {
        let src = work.join(format!("{name}.swift"));
        std::fs::write(&src, swift)?;
        let mut slices = Vec::new();
        for arch in ["arm64", "x86_64"] {
            let out = work.join(format!("{name}-{arch}"));
            let mut c = Command::new("/usr/bin/xcrun");
            c.args(["swiftc", "-O", "-target", &format!("{arch}-apple-macos13")])
                .arg(&src)
                .arg("-o")
                .arg(&out);
            run(c, Duration::from_secs(300), false)?;
            slices.push(out);
        }
        let mut lipo = Command::new("/usr/bin/lipo");
        lipo.arg("-create")
            .args(&slices)
            .arg("-output")
            .arg(macos.join(name));
        run(lipo, Duration::from_secs(60), false)?;
    }
    std::fs::write(
        app.join("Contents/Info.plist"),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{BUNDLE_ID}</string>
<key>CFBundleName</key><string>Berth Mobile Mirroring</string>
<key>CFBundleDisplayName</key><string>Berth Mobile Mirroring</string>
<key>CFBundleExecutable</key><string>berth-mobile</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>{v}</string>
<key>CFBundleVersion</key><string>{v}</string>
<key>LSMinimumSystemVersion</key><string>13.0</string>
<key>LSUIElement</key><true/>
</dict></plist>
"#,
            v = env!("CARGO_PKG_VERSION")
        ),
    )?;
    crate::signing::sign_mac_app(&app)?;
    let _ = std::fs::remove_file(out);
    let mut zip = Command::new("/usr/bin/ditto");
    zip.args(["-c", "-k", "--keepParent"]).arg(&app).arg(out);
    run(zip, Duration::from_secs(60), false)?;
    let _ = std::fs::remove_dir_all(&work);
    log(&format!("wrote {}", out.display()));
    Ok(())
}

//! Unlocking an Android phone with its PIN (`key UNLOCK`), when the person
//! turned on the `unlock` switch and typed the PIN in the plugin's window.
//!
//! The PIN never reaches an agent: the person types it into a dialog the
//! helper app shows ("Berth Mobile Mirroring.app", signed with the team's
//! certificate), the helper keeps it in the login keychain (an item only that
//! app reads without macOS asking the person) and types it on the phone
//! itself through `adb shell`'s stdin (never a command line). Agents only ask
//! the helper to unlock, and get back "unlocked" or why not.
//!
//! One try per PIN: a wrong PIN (or a lock screen it didn't reach) marks the
//! phone failed until the person enters the PIN again, so an agent can never
//! run the phone into its wrong-PIN lockout. Turning the switch off forgets
//! every PIN. Markers in state/unlock/<serial> ("set" or "failed") say which
//! phones have one, without the PIN.

use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::process::Command;

use serde_json::json;

use crate::actionable;
use crate::adb::Device;
use crate::util::{Error, Result, log, sleep_ms};

const SERVICE: &str = "vn.berthmobile.unlock";

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecKeychainAddGenericPassword(
        keychain: *const c_void,
        service_len: u32,
        service: *const c_char,
        account_len: u32,
        account: *const c_char,
        password_len: u32,
        password: *const c_void,
        item: *mut *const c_void,
    ) -> i32;
    fn SecKeychainFindGenericPassword(
        keychains: *const c_void,
        service_len: u32,
        service: *const c_char,
        account_len: u32,
        account: *const c_char,
        password_len: *mut u32,
        password: *mut *mut c_void,
        item: *mut *const c_void,
    ) -> i32;
    fn SecKeychainItemFreeContent(attributes: *const c_void, data: *mut c_void) -> i32;
    fn SecKeychainItemDelete(item: *const c_void) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

const NOT_FOUND: i32 = -25300;

fn keychain_get(serial: &str) -> Option<String> {
    let (mut len, mut data) = (0u32, std::ptr::null_mut());
    let status = unsafe {
        SecKeychainFindGenericPassword(
            std::ptr::null(),
            SERVICE.len() as u32,
            SERVICE.as_ptr().cast(),
            serial.len() as u32,
            serial.as_ptr().cast(),
            &mut len,
            &mut data,
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        if status != NOT_FOUND {
            log(&format!("unlock: keychain read failed ({status})"));
        }
        return None;
    }
    let pin = unsafe { std::slice::from_raw_parts(data as *const u8, len as usize) };
    let pin = String::from_utf8(pin.to_vec()).ok();
    unsafe { SecKeychainItemFreeContent(std::ptr::null(), data) };
    pin
}

fn keychain_delete(serial: &str) {
    let mut item = std::ptr::null();
    let status = unsafe {
        SecKeychainFindGenericPassword(
            std::ptr::null(),
            SERVICE.len() as u32,
            SERVICE.as_ptr().cast(),
            serial.len() as u32,
            serial.as_ptr().cast(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut item,
        )
    };
    if status == 0 && !item.is_null() {
        unsafe {
            SecKeychainItemDelete(item);
            CFRelease(item);
        }
    }
}

fn keychain_set(serial: &str, pin: &str) -> Result<()> {
    keychain_delete(serial);
    let status = unsafe {
        SecKeychainAddGenericPassword(
            std::ptr::null(),
            SERVICE.len() as u32,
            SERVICE.as_ptr().cast(),
            serial.len() as u32,
            serial.as_ptr().cast(),
            pin.len() as u32,
            pin.as_ptr().cast(),
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err(Error::other(format!(
            "couldn't save the PIN in the keychain ({status})"
        )));
    }
    Ok(())
}

fn marker_dir() -> PathBuf {
    crate::paths::state_dir().join("unlock")
}

fn safe_serial(serial: &str) -> Result<()> {
    if serial.is_empty()
        || serial.starts_with('.')
        || !serial
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        actionable!("bad serial");
    }
    Ok(())
}

/// "set", "failed", or None when the phone has no PIN here.
pub fn state(serial: &str) -> Option<String> {
    std::fs::read_to_string(marker_dir().join(serial))
        .ok()
        .map(|s| s.trim().to_string())
}

fn mark(serial: &str, state: Option<&str>) {
    let path = marker_dir().join(serial);
    match state {
        Some(s) => {
            let _ = crate::paths::ensure_private(&marker_dir());
            let _ = std::fs::write(path, s);
        }
        None => {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn marked() -> Vec<String> {
    std::fs::read_dir(marker_dir())
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| !n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default()
}

pub fn enabled() -> bool {
    crate::settings::get(crate::settings::UNLOCK)
}

/// For `status`: the phones the person still has to enter a PIN for.
pub fn missing(serials: &[String]) -> Vec<String> {
    if !enabled() {
        return vec![];
    }
    serials
        .iter()
        .filter(|s| state(s).as_deref() != Some("set"))
        .cloned()
        .collect()
}

/// Brings the switch and the PINs in line. Off: forget every PIN (through
/// the helper, whose items they are). On, when `ask` (Shipyard listing the
/// settings or the status, which it does right after a switch moves): open
/// the PIN window when the switch was just turned on, or a phone without a
/// PIN shows up that the window hasn't asked about yet.
pub fn reconcile(ask: bool) {
    if std::env::var_os(crate::share::SHARED_ENV).is_some()
        || std::env::var_os("BERTH_PLUGIN_SETTINGS").is_none()
    {
        return;
    }
    let on_marker = marker_dir().join(".on");
    if !enabled() {
        let _ = std::fs::remove_file(&on_marker);
        for serial in marked() {
            match crate::helper::call_quiet(&json!({"op": "pin-forget", "serial": serial})) {
                Ok(_) => log(&format!("unlock: switched off, forgot the PIN of {serial}")),
                Err(e) => log(&format!("unlock: couldn't forget the PIN of {serial}: {e}")),
            }
        }
        if let Ok(d) = std::fs::read_dir(marker_dir()) {
            for e in d.flatten() {
                let _ = std::fs::remove_file(e.path());
            }
        }
        return;
    }
    if !ask || !crate::helper::available() {
        return;
    }
    let _ = crate::paths::ensure_private(&marker_dir());
    let just_on = !on_marker.exists();
    let _ = std::fs::write(&on_marker, b"");
    let phones = crate::adb::ready_devices().unwrap_or_default();
    let new: Vec<String> = missing(&phones)
        .into_iter()
        .filter(|s| !marker_dir().join(format!(".asked-{s}")).exists())
        .collect();
    if just_on || !new.is_empty() {
        for s in &new {
            let _ = std::fs::write(marker_dir().join(format!(".asked-{s}")), b"");
        }
        if let Err(e) = open_window() {
            log(&format!("unlock: PIN window: {e}"));
        }
    }
}

/// Shows the PIN window (Set up…, or the switch just turned on).
pub fn open_window() -> Result<()> {
    if !crate::helper::available() {
        actionable!("this plugin build ships no helper app, which keeps the PIN");
    }
    crate::helper::call_quiet(&json!({"op": "pin-window", "serial": "-"})).map(drop)
}

/// `key UNLOCK` from a tool call.
pub fn unlock(serial: &str) -> Result<()> {
    if let Ok(who) = std::env::var(crate::share::SHARED_ENV) {
        actionable!(
            "UNLOCK isn't available to {who}, which borrows this phone: ask the person to unlock it"
        );
    }
    if !enabled() {
        actionable!(
            "Unlocking with the PIN is off. Ask the person to unlock the phone (or to turn on \"unlock\" for the mobile plugin in Shipyard → Settings → Plugins)"
        );
    }
    match state(serial).as_deref() {
        Some("set") => {}
        Some(_) => actionable!(
            "The last unlock with the saved PIN didn't work, so it won't be tried again: ask the person to unlock the phone and to enter the PIN again (Set up… for the mobile plugin in Shipyard)"
        ),
        None => actionable!(
            "No PIN saved for this phone: ask the person to unlock it, or to save its PIN (Set up… for the mobile plugin in Shipyard)"
        ),
    }
    if !Device::new(serial).locked() {
        return Ok(());
    }
    if !crate::helper::available() {
        actionable!("this plugin build ships no helper app, which keeps the PIN");
    }
    crate::helper::call_quiet(&json!({"op": "unlock", "serial": serial})).map(drop)
}

/// The helper's side of a request ("pin-window", "pin-forget", "unlock").
pub fn handle(req: &serde_json::Value) -> Result<serde_json::Value> {
    let serial = req["serial"].as_str().unwrap_or("");
    match req["op"].as_str().unwrap_or("") {
        "pin-window" => {
            window();
            Ok(json!({"shown": true}))
        }
        "pin-forget" => {
            safe_serial(serial)?;
            keychain_delete(serial);
            mark(serial, None);
            let _ = std::fs::remove_file(marker_dir().join(format!(".asked-{serial}")));
            Ok(json!({}))
        }
        "unlock" => {
            safe_serial(serial)?;
            helper_unlock(serial).map(|_| json!({"unlocked": true}))
        }
        _ => Err(Error::other("bad request")),
    }
}

/// Whether the PIN went in (false: the phone opened without it).
fn helper_unlock(serial: &str) -> Result<bool> {
    if state(serial).as_deref() != Some("set") {
        actionable!("No usable PIN saved for this phone: ask the person");
    }
    let Some(pin) = keychain_get(serial) else {
        mark(serial, None);
        actionable!("The saved PIN is gone from the keychain: ask the person to save it again");
    };
    let dev = Device::new(serial);
    // wake it, bring up the PIN pad (dismiss-keyguard, else a swipe up)
    dev.shell(&["input", "keyevent", "KEYCODE_WAKEUP"])?;
    sleep_ms(500);
    let _ = dev.shell(&["wm", "dismiss-keyguard"]);
    sleep_ms(700);
    if !dev.locked() {
        log(&format!("unlock: {serial} unlocked without the PIN"));
        return Ok(false);
    }
    if let Ok((w, h)) = dev.screen_size() {
        let _ = dev.shell(&[
            "input",
            "swipe",
            &(w / 2).to_string(),
            &(h * 4 / 5).to_string(),
            &(w / 2).to_string(),
            &(h / 5).to_string(),
            "250",
        ]);
        sleep_ms(700);
    }
    dev.shell_stdin(&format!("input text {pin}\ninput keyevent KEYCODE_ENTER\n"))?;
    drop(pin);
    for _ in 0..10 {
        sleep_ms(400);
        if !dev.locked() {
            log(&format!("unlock: {serial} unlocked with its PIN"));
            return Ok(true);
        }
    }
    mark(serial, Some("failed"));
    log(&format!(
        "unlock: {serial} still locked after one try with the PIN; not trying again until it is entered again"
    ));
    actionable!(
        "The phone is still locked after one try with the saved PIN, so it won't be tried again: ask the person to unlock it and to save the PIN again (Set up… for the mobile plugin in Shipyard)"
    )
}

/// The PIN window inside the helper app (native/pin.swift).
pub const WINDOW: &str = "berth-pin";
pub const WINDOW_SWIFT: &str = include_str!("../../native/pin.swift");

static WINDOW_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The Android phones on the cable, as the window lists them.
fn phones(names: &mut std::collections::HashMap<String, String>) -> serde_json::Value {
    let list: Vec<serde_json::Value> = crate::adb::ready_devices()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| safe_serial(s).is_ok())
        .map(|s| {
            let dev = Device::new(&s);
            let model = names.entry(s.clone()).or_insert_with(|| dev.name()).clone();
            json!({
                "serial": s,
                "model": model,
                "state": state(&s).unwrap_or_else(|| "none".into()),
                "locked": dev.locked(),
            })
        })
        .collect();
    json!(list)
}

/// Opens the window (one at a time) and serves it from a thread of the helper.
fn window() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    use std::sync::atomic::Ordering;
    if WINDOW_OPEN.swap(true, Ordering::SeqCst) {
        return;
    }
    let program = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join(WINDOW)))
        .filter(|p| p.is_file());
    let Some(program) = program else {
        log("unlock: this helper has no PIN window");
        WINDOW_OPEN.store(false, Ordering::SeqCst);
        return;
    };
    let child = Command::new(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            log(&format!("unlock: PIN window: {e}"));
            WINDOW_OPEN.store(false, Ordering::SeqCst);
            return;
        }
    };
    log("unlock: showing the PIN window");
    std::thread::spawn(move || {
        let mut to = child.stdin.take().expect("piped");
        let from = BufReader::new(child.stdout.take().expect("piped"));
        let mut names = std::collections::HashMap::new();
        let mut say = |v: serde_json::Value| {
            let _ = writeln!(to, "{v}");
        };
        say(json!({"phones": phones(&mut names)}));
        for line in from.lines() {
            let Ok(line) = line else { break };
            let Ok(req) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let serial = req["serial"].as_str().unwrap_or("").to_string();
            let message = match req["op"].as_str().unwrap_or("") {
                "save" if safe_serial(&serial).is_ok() => {
                    let pin = req["pin"].as_str().unwrap_or("");
                    if !valid(pin) {
                        Some(
                            json!({"serial": serial, "ok": false, "text": "PIN cần 4–16 chữ số hoặc chữ cái, không dấu cách."}),
                        )
                    } else {
                        match keychain_set(&serial, pin) {
                            Ok(()) => {
                                mark(&serial, Some("set"));
                                log(&format!("unlock: PIN saved for {serial}"));
                                Some(
                                    json!({"serial": serial, "ok": true, "text": "Đã lưu PIN. Bấm \"Thử mở khoá\" để kiểm tra (khoá màn hình rồi mở lại)."}),
                                )
                            }
                            Err(e) => {
                                Some(json!({"serial": serial, "ok": false, "text": e.message}))
                            }
                        }
                    }
                }
                "test" if safe_serial(&serial).is_ok() => {
                    let dev = Device::new(&serial);
                    if !dev.locked() {
                        let _ = dev.shell(&["input", "keyevent", "KEYCODE_SLEEP"]);
                        sleep_ms(1500);
                    }
                    Some(match helper_unlock(&serial) {
                        Ok(true) => {
                            json!({"serial": serial, "ok": true, "text": "Mở khoá bằng PIN thành công."})
                        }
                        Ok(false) => {
                            json!({"serial": serial, "ok": true, "text": "Điện thoại mở mà không cần PIN (chưa kịp khoá), nên chưa kiểm được PIN. Đợi màn hình tắt hẳn rồi thử lại."})
                        }
                        Err(_) => {
                            json!({"serial": serial, "ok": false, "text": "Vẫn khoá sau một lần thử PIN: kiểm tra PIN, lưu lại rồi thử lại."})
                        }
                    })
                }
                _ => None,
            };
            let mut update = json!({"phones": phones(&mut names)});
            if let Some(m) = message {
                update["message"] = m;
            }
            say(update);
        }
        let _ = child.wait();
        WINDOW_OPEN.store(false, Ordering::SeqCst);
        log("unlock: PIN window closed");
    });
}

/// What `input text` can type as is: 4 to 16 letters or digits.
fn valid(pin: &str) -> bool {
    (4..=16).contains(&pin.len()) && pin.chars().all(|c| c.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_are_plain() {
        assert!(valid("1234"));
        assert!(valid("abc123"));
        assert!(!valid("12"));
        assert!(!valid("12 34"));
        assert!(!valid("12;rm"));
        assert!(safe_serial("NBA54VNAC3000822").is_ok());
        assert!(safe_serial("192.168.1.2:5555").is_ok());
        assert!(safe_serial("../x").is_err());
    }
}

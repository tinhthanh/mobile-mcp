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
use std::time::Duration;

use serde_json::json;

use crate::actionable;
use crate::adb::Device;
use crate::util::{Error, Result, log, run, sleep_ms};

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

/// Switch off: forget every PIN (through the helper, whose items they are).
pub fn reconcile() {
    if std::env::var_os(crate::share::SHARED_ENV).is_some()
        || std::env::var_os("BERTH_PLUGIN_SETTINGS").is_none()
        || enabled()
    {
        return;
    }
    for serial in marked() {
        match crate::helper::call_quiet(&json!({"op": "pin-forget", "serial": serial})) {
            Ok(_) => log(&format!("unlock: switched off, forgot the PIN of {serial}")),
            Err(e) => log(&format!("unlock: couldn't forget the PIN of {serial}: {e}")),
        }
    }
}

/// `setup`: asks the person for the PIN of each phone that has none.
pub fn ask_missing(serials: &[String]) -> bool {
    let mut ok = true;
    for serial in missing(serials) {
        let model = Device::new(&serial).name();
        match crate::helper::call_quiet(&json!({"op": "pin-ask", "serial": serial, "model": model}))
        {
            Ok(v) if v["saved"] == true => log(&format!("setup: {serial}: PIN saved")),
            Ok(_) => {
                log(&format!("setup: {serial}: no PIN entered"));
                ok = false;
            }
            Err(e) => {
                log(&format!("setup: {serial}: PIN: {e}"));
                ok = false;
            }
        }
    }
    ok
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
            "The last unlock with the saved PIN didn't work, so it won't be tried again: ask the person to unlock the phone, and to enter the PIN again with Set up… in Shipyard → Settings → Plugins → Mobile"
        ),
        None => actionable!(
            "No PIN saved for this phone: ask the person to click Set up… for the mobile plugin in Shipyard and enter it, or to unlock the phone"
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

/// The helper's side of a request ("pin-ask", "pin-forget", "unlock").
pub fn handle(req: &serde_json::Value) -> Result<serde_json::Value> {
    let serial = req["serial"].as_str().unwrap_or("");
    safe_serial(serial)?;
    match req["op"].as_str().unwrap_or("") {
        "pin-ask" => {
            let model = req["model"].as_str().unwrap_or("");
            let Some(pin) = dialog(serial, model) else {
                return Ok(json!({"saved": false}));
            };
            keychain_set(serial, &pin)?;
            mark(serial, Some("set"));
            log(&format!("unlock: PIN saved for {serial}"));
            Ok(json!({"saved": true}))
        }
        "pin-forget" => {
            keychain_delete(serial);
            mark(serial, None);
            Ok(json!({}))
        }
        "unlock" => helper_unlock(serial).map(|_| json!({"unlocked": true})),
        _ => Err(Error::other("bad request")),
    }
}

fn helper_unlock(serial: &str) -> Result<()> {
    if state(serial).as_deref() != Some("set") {
        actionable!("No usable PIN saved for this phone: ask the person");
    }
    let Some(pin) = keychain_get(serial) else {
        mark(serial, None);
        actionable!(
            "The saved PIN is gone from the keychain: ask the person to enter it again with Set up…"
        );
    };
    let dev = Device::new(serial);
    // wake it, bring up the PIN pad (dismiss-keyguard, else a swipe up)
    dev.shell(&["input", "keyevent", "KEYCODE_WAKEUP"])?;
    sleep_ms(500);
    let _ = dev.shell(&["wm", "dismiss-keyguard"]);
    sleep_ms(700);
    if !dev.locked() {
        log(&format!("unlock: {serial} unlocked without the PIN"));
        return Ok(());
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
            return Ok(());
        }
    }
    mark(serial, Some("failed"));
    log(&format!(
        "unlock: {serial} still locked after one try with the PIN; not trying again until it is entered again"
    ));
    actionable!(
        "The phone is still locked after one try with the saved PIN, so it won't be tried again: ask the person to unlock it (and to check the PIN with Set up… in Shipyard → Settings → Plugins → Mobile)"
    )
}

/// A PIN the person types into a dialog with hidden input, or None when
/// they cancel. A PIN the phone can't be sent as is asks again, saying why.
fn dialog(serial: &str, model: &str) -> Option<String> {
    let mut note = String::new();
    for _ in 0..3 {
        let text = format!(
            "{note}Nhập mã PIN mở khoá của điện thoại {model} ({serial}).\n\nPIN được lưu trong Keychain của Mac này. Agent chỉ ra lệnh mở khoá (key UNLOCK) chứ không thấy PIN; plugin thử PIN một lần, sai thì dừng chờ anh nhập lại."
        );
        let script = format!(
            "display dialog \"{}\" default answer \"\" with hidden answer with title \"Berth Mobile\" buttons {{\"Huỷ\", \"Lưu\"}} default button \"Lưu\" cancel button \"Huỷ\" with icon note\ntext returned of result",
            text.replace('\\', "\\\\").replace('"', "\\\"")
        );
        let mut cmd = Command::new("/usr/bin/osascript");
        cmd.arg("-e").arg(script);
        let out = match run(cmd, Duration::from_secs(300), false) {
            Ok(out) => out,
            Err(e) => {
                // -128: Huỷ; anything else is worth a line in the log
                if !e.message.contains("-128") {
                    log(&format!("unlock: PIN dialog failed: {}", e.message));
                } else {
                    log("unlock: PIN dialog cancelled");
                }
                return None;
            }
        };
        let typed = String::from_utf8_lossy(&out);
        let pin = typed.trim_end_matches(['\n', '\r']);
        if valid(pin) {
            return Some(pin.to_string());
        }
        log("unlock: the PIN typed isn't 4 to 16 letters or digits; asking again");
        note = "PIN vừa nhập không hợp lệ: cần 4–16 chữ số hoặc chữ cái, không dấu cách.\n\n"
            .to_string();
    }
    None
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

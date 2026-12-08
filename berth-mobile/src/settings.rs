//! Switches the person sets in Shipyard (Settings → Plugins). Shipyard keeps
//! the values in the file named by $BERTH_PLUGIN_SETTINGS; this binary
//! enforces them.

use serde_json::{Value, json};

pub struct Setting {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub default: bool,
    pub warning: Option<&'static str>,
}

pub const NET: &str = "net";
pub const AUTO_UIA2: &str = "auto-uia2";
pub const AUTO_WDA: &str = "auto-wda";
pub const MIRRORING: &str = "ios-mirroring";
pub const UNLOCK: &str = "unlock";

// risky ones first; the two auto-installs are rarely changed
pub const SETTINGS: [Setting; 5] = [
    Setting {
        key: MIRRORING,
        label: "iPhone qua iPhone Mirroring",
        description: "Agent điều khiển iPhone qua cửa sổ iPhone Mirroring trên Mac (đọc bằng OCR), khi không dùng được cáp.",
        default: false,
        warning: Some(
            "Khi agent thao tác, nó dùng chuột và bàn phím thật của Mac (trả con trỏ về chỗ cũ): đừng dùng Mac cùng lúc. Agent thấy mọi thứ trên iPhone. Lần đầu, macOS hỏi quyền Accessibility và Screen Recording cho “Berth Mobile Mirroring”.",
        ),
    },
    Setting {
        key: UNLOCK,
        label: "Mở khoá Android bằng PIN",
        description: "Bật lên là hiện cửa sổ lưu PIN từng điện thoại (vào Keychain). Agent chỉ ra lệnh key UNLOCK, không thấy PIN.",
        default: false,
        warning: Some(
            "Agent nào dùng plugin trên máy này cũng mở khoá được điện thoại rồi thấy và thao tác mọi thứ trong đó. Chỉ bật cho điện thoại dùng để test. Máy mượn qua tailnet không được mở khoá.",
        ),
    },
    Setting {
        key: NET,
        label: "Bắt lưu lượng mạng (net)",
        description: "Agent đặt proxy HTTP của điện thoại Android qua mitmproxy, hoặc cài PCAPdroid để ghi kết nối của một app.",
        default: false,
        warning: Some(
            "Agent sẽ thấy địa chỉ, header và nội dung request của các app trên điện thoại (header bí mật được che), và có thể cài PCAPdroid. Chỉ bật trên máy test.",
        ),
    },
    Setting {
        key: AUTO_UIA2,
        label: "Tự cài UiAutomator2 (Android)",
        description: "APK chính thức của Appium, đã ghim SHA-256: đọc màn hình nhanh hơn, gõ được tiếng Việt.",
        default: true,
        warning: None,
    },
    Setting {
        key: AUTO_WDA,
        label: "Tự cài WebDriverAgent (iPhone)",
        description: "Bản chính thức của Appium, ký bằng chứng chỉ Apple Development của anh; chỉ nghe trên iPhone, tự tắt khi không dùng.",
        default: true,
        warning: None,
    },
];

fn stored() -> Value {
    std::env::var_os("BERTH_PLUGIN_SETTINGS")
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("values").cloned())
        .unwrap_or(Value::Null)
}

/// The value of a switch: the stored one, else its default.
pub fn get(key: &str) -> bool {
    let def = SETTINGS
        .iter()
        .find(|s| s.key == key)
        .map(|s| s.default)
        .unwrap_or(false);
    stored().get(key).and_then(Value::as_bool).unwrap_or(def)
}

/// Keys of the switches that are on (including the per-box ones of
/// `share`, which aren't in SETTINGS).
pub fn stored_true() -> Vec<String> {
    stored()
        .as_object()
        .map(|m| {
            m.iter()
                .filter(|(_, v)| v.as_bool() == Some(true))
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// `settings`: what Shipyard shows, with a switch per tailnet box.
pub fn list_full_json() -> Value {
    let mut v = list_json();
    if let Some(list) = v["settings"].as_array_mut() {
        list.extend(crate::share::settings_items());
    }
    v
}

/// The plugin's own switches.
pub fn list_json() -> Value {
    let list: Vec<Value> = SETTINGS
        .iter()
        .map(|s| {
            let mut v = json!({"key": s.key, "label": s.label, "description": s.description, "value": get(s.key)});
            if let Some(w) = s.warning {
                v["warning"] = json!(w);
            }
            v
        })
        .collect();
    json!({ "settings": list })
}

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

pub const SETTINGS: [Setting; 5] = [
    Setting {
        key: AUTO_UIA2,
        label: "Tự cài UiAutomator2 lên điện thoại",
        description: "Cài APK chính thức của Appium (đã ghim SHA-256) khi gặp điện thoại chưa có: đọc màn hình nhanh hơn và gõ được tiếng Việt.",
        default: true,
        warning: None,
    },
    Setting {
        key: AUTO_WDA,
        label: "Tự cài WebDriverAgent lên iPhone",
        description: "Ký lại WebDriverAgent chính thức của Appium (đã ghim SHA-256) bằng chứng chỉ Apple Development của anh và cài lên iPhone có trong provisioning profile. Chỉ nghe trên loopback của iPhone, tự tắt khi không dùng.",
        default: true,
        warning: None,
    },
    Setting {
        key: NET,
        label: "Cho agent bắt lưu lượng mạng (net)",
        description: "Agent được đặt proxy HTTP của điện thoại qua mitmproxy trên máy này, hoặc cài PCAPdroid để ghi kết nối của một app.",
        default: false,
        warning: Some(
            "Agent sẽ thấy địa chỉ, header và nội dung request của các app trên điện thoại (header bí mật được che), và có thể cài PCAPdroid. Chỉ bật trên máy test.",
        ),
    },
    Setting {
        key: MIRRORING,
        label: "Dự phòng iPhone qua iPhone Mirroring",
        description: "Agent điều khiển iPhone qua cửa sổ iPhone Mirroring trên Mac (đọc bằng OCR), cho iPhone không có trong provisioning profile hoặc không cắm cáp. Lần đầu dùng, macOS hỏi quyền Accessibility và Screen Recording cho app “Berth Mobile Mirroring” đi kèm plugin: cấp một lần, giữ qua các bản cập nhật.",
        default: false,
        warning: Some(
            "Khi agent thao tác, nó điều khiển chuột và bàn phím thật của Mac (trả con trỏ về chỗ cũ sau mỗi thao tác): đừng dùng Mac cùng lúc. Agent thấy mọi thứ trên màn hình iPhone.",
        ),
    },
    Setting {
        key: UNLOCK,
        label: "Cho agent mở khoá điện thoại Android bằng PIN",
        description: "Bấm Set up… để nhập PIN của từng điện thoại vào cửa sổ của plugin; PIN nằm trong Keychain của Mac. Agent chỉ ra lệnh key UNLOCK, không thấy PIN. Mỗi PIN chỉ được thử một lần: sai thì dừng chờ anh nhập lại. Tắt công tắc thì quên hết PIN.",
        default: false,
        warning: Some(
            "Agent nào dùng plugin trên máy này cũng mở khoá được điện thoại rồi thấy và thao tác mọi thứ trong đó. Chỉ bật cho điện thoại dùng để test. Máy khác mượn điện thoại qua tailnet thì không được mở khoá.",
        ),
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

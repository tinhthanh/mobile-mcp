//! The compact screen: one line per element an agent can read or tap.
//!
//! `<mark><label>|<x>,<y>[ flags]`, x,y is the tap point (center). Marks: `*`
//! tappable, `#` text input, `~` scrollable, ` ` plain text.

use unicode_normalization::UnicodeNormalization;

use crate::util::{Error, Result, truncate};

pub const SCREEN_LEGEND: &str = "Lines are \"<mark><label>|x,y [flags]\" where x,y is the center to tap. \
Marks: * tappable, # text input, ~ scrollable, space = plain text. Flags: on (checked), sel (selected), off (disabled), focus.";

const MAX_LABEL: usize = 60;

/// A "tappable" view covering this much of the screen is a container (a
/// clickable root FrameLayout in Zalo); merging its texts would collapse the
/// whole screen into one line.
const CONTAINER_AREA: f64 = 0.4;

#[derive(Clone, Copy)]
struct Rect {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
}

impl Rect {
    fn area(&self) -> i64 {
        (self.right - self.left) * (self.bottom - self.top)
    }
}

type Node<'a, 'i> = roxmltree::Node<'a, 'i>;

fn parse_bounds(b: Option<&str>) -> Option<Rect> {
    // "[l,t][r,b]"
    let s = b?.strip_prefix('[')?.strip_suffix(']')?;
    let (a, c) = s.split_once("][")?;
    let (l, t) = a.split_once(',')?;
    let (r, bo) = c.split_once(',')?;
    Some(Rect {
        left: l.parse().ok()?,
        top: t.parse().ok()?,
        right: r.parse().ok()?,
        bottom: bo.parse().ok()?,
    })
}

fn attr<'a>(n: &Node<'a, '_>, name: &str) -> Option<&'a str> {
    n.attribute(name)
}

fn is_true(n: &Node, name: &str) -> bool {
    attr(n, name) == Some("true")
}

fn clean(v: Option<&str>) -> String {
    v.unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn own_label(n: &Node) -> String {
    for key in ["text", "content-desc", "hint"] {
        let s = clean(attr(n, key));
        if !s.is_empty() {
            return s;
        }
    }
    String::new()
}

fn short_id(n: &Node) -> String {
    let id = attr(n, "resource-id").unwrap_or("");
    id.rsplit('/').next().unwrap_or("").to_string()
}

fn short_class(n: &Node) -> String {
    // appium names the element after its class; uiautomator dump has class=
    let cls = attr(n, "class")
        .filter(|c| !c.is_empty() && *c != "hierarchy")
        .unwrap_or_else(|| {
            let tag = n.tag_name().name();
            if tag == "node" { "View" } else { tag }
        });
    cls.rsplit('.').next().unwrap_or("View").to_string()
}

fn class_of<'a>(n: &Node<'a, '_>) -> &'a str {
    attr(n, "class").unwrap_or("")
}

fn is_input(n: &Node) -> bool {
    let c = class_of(n);
    let c = if c.is_empty() { n.tag_name().name() } else { c };
    c.contains("EditText") || c.contains("AutoCompleteTextView")
}

fn is_tappable(n: &Node) -> bool {
    is_true(n, "clickable") || is_true(n, "long-clickable") || is_true(n, "checkable")
}

fn children<'a, 'i>(n: &Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    n.children().filter(|c| c.is_element())
}

/// Texts of non-interactive descendants, which belong to the tappable ancestor.
fn collect_texts(n: &Node, out: &mut Vec<String>) {
    for c in children(n) {
        if is_tappable(&c) || is_input(&c) {
            continue;
        }
        let label = own_label(&c);
        if !label.is_empty() && !out.contains(&label) {
            out.push(label);
        }
        collect_texts(&c, out);
    }
}

pub struct CompactScreen {
    pub app: String,
    pub lines: Vec<String>,
}

struct Entry {
    line: String,
    point: String,
    /// The label is a resource id or class name, not something a person reads.
    fallback: bool,
}

struct Walker {
    screen: Option<Rect>,
    entries: Vec<Entry>,
}

impl Walker {
    fn visible(&self, r: &Rect) -> bool {
        if r.right <= r.left || r.bottom <= r.top {
            return false;
        }
        let Some(s) = self.screen else { return true };
        let cx = (r.left + r.right) as f64 / 2.0;
        let cy = (r.top + r.bottom) as f64 / 2.0;
        cx >= s.left as f64 && cx <= s.right as f64 && cy >= s.top as f64 && cy <= s.bottom as f64
    }

    fn actionable(&self, n: &Node) -> bool {
        if is_input(n) {
            return true;
        }
        if !is_tappable(n) {
            return false;
        }
        let screen_area = self.screen.map(|s| s.area()).unwrap_or(0);
        match parse_bounds(attr(n, "bounds")) {
            Some(r) if screen_area > 0 => (r.area() as f64) < screen_area as f64 * CONTAINER_AREA,
            _ => true,
        }
    }

    fn emit(&mut self, mark: char, label: &str, fallback: bool, r: &Rect, n: &Node) {
        let mut flags = Vec::new();
        if is_true(n, "checked") {
            flags.push("on");
        }
        if is_true(n, "selected") {
            flags.push("sel");
        }
        if attr(n, "enabled").is_some() && !is_true(n, "enabled") {
            flags.push("off");
        }
        if is_input(n) && is_true(n, "focused") {
            flags.push("focus");
        }
        let point = format!("{},{}", (r.left + r.right) >> 1, (r.top + r.bottom) >> 1);
        let mut line = format!("{mark}{}|{point}", truncate(label, MAX_LABEL));
        if !flags.is_empty() {
            line.push(' ');
            line.push_str(&flags.join(" "));
        }
        if !self.entries.iter().any(|e| e.line == line) {
            self.entries.push(Entry {
                line,
                point,
                fallback,
            });
        }
    }

    fn walk(&mut self, n: &Node, under_tappable: bool) {
        let actionable = self.actionable(n);
        if let Some(r) = parse_bounds(attr(n, "bounds"))
            && self.visible(&r)
            && attr(n, "displayed") != Some("false")
        {
            let own = own_label(n);
            if actionable {
                let mut texts = Vec::new();
                if !own.is_empty() {
                    texts.push(own.clone());
                }
                collect_texts(n, &mut texts);
                let label = texts.join(" · ");
                let shown = if !label.is_empty() {
                    label.clone()
                } else if !short_id(n).is_empty() {
                    short_id(n)
                } else {
                    short_class(n)
                };
                self.emit(
                    if is_input(n) { '#' } else { '*' },
                    &shown,
                    label.is_empty(),
                    &r,
                    n,
                );
            } else if is_true(n, "scrollable") {
                let shown = if !own.is_empty() {
                    own.clone()
                } else if !short_id(n).is_empty() {
                    short_id(n)
                } else {
                    short_class(n)
                };
                self.emit('~', &shown, own.is_empty(), &r, n);
            } else if !own.is_empty() && !under_tappable {
                self.emit(' ', &own, false, &r, n);
            }
        }
        for c in children(n) {
            self.walk(&c, actionable || under_tappable);
        }
    }
}

/// Turns a uiautomator dump or appium page source into the compact screen.
pub fn compact_screen(dump: &str) -> Result<CompactScreen> {
    let xml = &dump[dump.find("<?xml").unwrap_or(0)..];
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| Error::other(format!("couldn't read the screen: {e}")))?;
    let root = doc.root_element();
    let roots: Vec<Node> = if root.tag_name().name() == "hierarchy" {
        children(&root).collect()
    } else {
        vec![root]
    };
    let screen = roots.iter().find_map(|r| parse_bounds(attr(r, "bounds")));
    let mut w = Walker {
        screen,
        entries: Vec::new(),
    };
    for r in &roots {
        w.walk(r, false);
    }

    // widgets often stack an id-only view on the labelled one ("search_widget_ghost_lens" over
    // "Camera search"): keep the readable line for that tap point
    let labelled: Vec<&str> = w
        .entries
        .iter()
        .filter(|e| !e.fallback)
        .map(|e| e.point.as_str())
        .collect();
    let mut seen: Vec<&str> = Vec::new();
    let mut lines = Vec::new();
    for e in &w.entries {
        if e.fallback {
            // several unlabelled views on one point need only one line
            let keep = !labelled.contains(&e.point.as_str()) && !seen.contains(&e.point.as_str());
            seen.push(&e.point);
            if !keep {
                continue;
            }
        }
        lines.push(e.line.clone());
    }
    let app = roots
        .iter()
        .find_map(|r| attr(r, "package"))
        .unwrap_or("unknown")
        .to_string();
    Ok(CompactScreen { app, lines })
}

/// Typographic quotes and dashes ("Don’t allow") match what an agent types.
fn normalize(s: &str) -> String {
    let nfc: String = s.nfc().collect();
    let mapped: String = nfc
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{2032}' | '\u{00B4}' | '`' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{2033}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            c => c,
        })
        .collect();
    mapped
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, PartialEq)]
pub struct Found {
    pub line: String,
    pub x: i64,
    pub y: i64,
    pub matches: usize,
}

/// `normalize` without accents: OCR gets Vietnamese marks wrong ("Đồng hồ"
/// read as "Đồng hó", "Cài đặt" as "Cải đặt"), the letters right.
fn fold(s: &str) -> String {
    normalize(s)
        .nfd()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .map(|c| if c == 'đ' { 'd' } else { c })
        .collect()
}

/// The line to tap for `text`: an exact label part on a tappable line wins,
/// then exact on any line, then a substring.
pub fn find_line(screen: &str, text: &str) -> Option<Found> {
    find_with(screen, text, normalize)
}

/// `find_line` for a screen read by OCR: when nothing matches, matches again
/// ignoring accents.
pub fn find_line_ocr(screen: &str, text: &str) -> Option<Found> {
    find_line(screen, text).or_else(|| find_with(screen, text, fold))
}

fn find_with(screen: &str, text: &str, normalize: fn(&str) -> String) -> Option<Found> {
    let wanted = normalize(text);
    let mut rows: Vec<(u8, String, i64, i64)> = Vec::new();
    for line in screen.lines().skip(1) {
        let Some(bar) = line.rfind('|') else { continue };
        let point = line[bar + 1..].split(' ').next().unwrap_or("");
        let mut xy = point.split(',').map(|n| n.parse::<i64>());
        let (Some(Ok(x)), Some(Ok(y))) = (xy.next(), xy.next()) else {
            continue;
        };
        let mark = line.chars().next().unwrap_or(' ');
        let label = &line[mark.len_utf8().min(bar)..bar];
        let parts: Vec<String> = label.split(" · ").map(normalize).collect();
        let tappable = mark == '*' || mark == '#';
        let exact = parts.contains(&wanted);
        let partial = parts.iter().any(|p| p.contains(&wanted));
        let rank = match (exact, partial, tappable) {
            (true, _, true) => 0,
            (true, _, false) => 1,
            (_, true, true) => 2,
            (_, true, false) => 3,
            _ => continue,
        };
        rows.push((rank, line.to_string(), x, y));
    }
    let best = rows.iter().map(|r| r.0).min()?;
    let top: Vec<_> = rows.into_iter().filter(|r| r.0 == best).collect();
    let matches = top.len();
    let (_, line, x, y) = top.into_iter().next()?;
    Some(Found {
        line,
        x,
        y,
        matches,
    })
}

/// Spotlight's "Top Hit" for `name` read through iPhone Mirroring (OCR): the
/// point of the first result under the heading when it is exactly that name
/// (accents aside), else None (then the agent picks from the results).
pub fn top_hit(screen: &str, name: &str) -> Option<(i64, i64)> {
    let rows: Vec<(String, i64, i64)> = screen
        .lines()
        .skip(1)
        .filter_map(|line| {
            let bar = line.rfind('|')?;
            let point = line[bar + 1..].split(' ').next().unwrap_or("");
            let (x, y) = point.split_once(',')?;
            let mark = line.chars().next().unwrap_or(' ');
            Some((
                fold(&line[mark.len_utf8().min(bar)..bar]),
                x.parse().ok()?,
                y.parse().ok()?,
            ))
        })
        .collect();
    let head = rows
        .iter()
        .find(|r| r.0.contains("ket qua phu hop nhat") || r.0.contains("top hit"))?;
    let wanted = fold(name);
    // the top hit is the icon and its name right under the heading; OCR
    // reads bits of the icon as text ("= 9,", "simlır"), so look for the
    // name itself there rather than take the first line
    rows.iter()
        .filter(|r| r.2 > head.2 && r.2 < head.2 + 110)
        .filter(|r| r.0 == wanted)
        .min_by_key(|r| r.2)
        .map(|r| (r.1, r.2))
}

/// Whether Spotlight is up, empty or not (Siri suggestions, recent
/// searches, results), read through iPhone Mirroring.
pub fn spotlight_up(lines: &[String]) -> bool {
    lines.iter().any(|l| {
        let label = fold(l.rsplit_once('|').map_or(l.as_str(), |(t, _)| t));
        [
            "goi y cua siri",
            "siri suggestions",
            "tim kiem gan day",
            "recent searches",
            "ket qua phu hop nhat",
            "top hit",
        ]
        .iter()
        .any(|k| label.contains(k))
    })
}

/// Whether Spotlight shows results for `name` (its heading, or the name
/// typed in the search field), read through iPhone Mirroring.
pub fn spotlight_open(screen: &str, name: &str) -> bool {
    let wanted = fold(name);
    screen.lines().skip(1).any(|l| {
        let text = l.rsplit_once('|').map_or(l, |(t, _)| t);
        let label = fold(text.trim_start_matches(['*', '#', '~', ' ']));
        label.contains("ket qua phu hop nhat")
            || label.contains("top hit")
            || (!wanted.is_empty() && label.contains(&wanted) && label.len() > wanted.len())
    })
}

/// The labels of a screen, for telling whether it stopped changing: OCR
/// coordinates jitter by a pixel and the status bar is noise.
pub fn labels(screen: &str) -> std::collections::BTreeSet<String> {
    screen
        .lines()
        .skip(1)
        .filter_map(|l| {
            let bar = l.rfind('|')?;
            let mark = l.chars().next().unwrap_or(' ');
            let label = fold(&l[mark.len_utf8().min(bar)..bar]);
            // clock, signal and battery glyphs
            (label.chars().filter(|c| c.is_alphabetic()).count() >= 3).then_some(label)
        })
        .collect()
}

/// On an iPhone Home Screen read through iPhone Mirroring (OCR), how far
/// above an app's name its icon sits: tapping the name there does nothing.
/// The Home Screen is told by its search pill ("Tìm kiếm" / "Search") as the
/// bottom line, centred under the icon grid; the distance scales with the
/// window, whose width is twice the pill's x. None on any other screen, and
/// for a line at `y` that has no icon above it (the pill, the status bar).
pub fn home_icon_offset(screen: &str, y: i64) -> Option<i64> {
    let mut points: Vec<(String, i64, i64)> = Vec::new();
    for line in screen.lines().skip(1) {
        let Some(bar) = line.rfind('|') else { continue };
        let point = line[bar + 1..].split(' ').next().unwrap_or("");
        let mut xy = point.split(',').map(|n| n.parse::<i64>());
        let (Some(Ok(x)), Some(Ok(y))) = (xy.next(), xy.next()) else {
            continue;
        };
        let mark = line.chars().next().unwrap_or(' ');
        points.push((normalize(&line[mark.len_utf8().min(bar)..bar]), x, y));
    }
    let min_x = points.iter().map(|p| p.1).min()?;
    let max_x = points.iter().map(|p| p.1).max()?;
    let bottom = points.iter().max_by_key(|p| p.2)?;
    let top = points.iter().map(|p| p.2).min()?;
    let search = ["tìm kiếm", "search"].iter().any(|w| bottom.0.contains(w));
    let centre = (min_x + max_x) / 2;
    let dy = (bottom.1 as f64 * 0.19).round() as i64;
    (search && points.len() >= 6 && (bottom.1 - centre).abs() <= 12)
        .then_some(dy)
        .filter(|&dy| y < bottom.2 - dy / 2 && y - dy > top + dy / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "app=iPhone Mirroring (ocr)\n*10:29|49,60\n*Hồ Chí Minh|68,104\n*FaceTime|49,286\n*Lịch|113,286\n*Camera|243,285\n*Sức khỏe|50,497\n*Cài đặt|179,498\n*Google Maps|243,498\n*Q Tìm kiếm|146,542";

    #[test]
    fn top_hit_only_when_it_is_the_app() {
        let spot = "app=iPhone Mirroring (ocr)\n*Kết quả phù hợp nhất|69,91\n*•ll -|229,61\n*Cải đặt|56,171\n*Gợi ý|31,210\n*Cài đặt chung|80,240";
        assert_eq!(top_hit(spot, "Cài đặt"), Some((56, 171)));
        assert_eq!(top_hit(spot, "Cài đặt chung"), None, "not the first result");
        assert_eq!(
            top_hit("app=x\n*Cài đặt|56,171", "Cài đặt"),
            None,
            "no heading"
        );
        let clock = "app=x\n*Kết quả phù hợp nhất|69,91\n*simlır|50,155\n*Đồng hồ|55,170\n*Gợi ý|31,210\n*Đồng hồ|70,242";
        assert_eq!(
            top_hit(clock, "Đồng hồ"),
            Some((55, 170)),
            "icon noise above"
        );
    }

    #[test]
    fn spotlight_up_or_not() {
        let home: Vec<String> = HOME.lines().skip(1).map(String::from).collect();
        assert!(!spotlight_up(&home));
        let siri = vec![
            "*Gợi ý của Siri|50,91".to_string(),
            "*Cài đặt|238,171".to_string(),
        ];
        assert!(spotlight_up(&siri));
    }

    #[test]
    fn spotlight_seen_or_not() {
        let spot = "app=x\n*Kết quả phù hợp nhất|69,91\n*Đồng hồ|55,170";
        assert!(spotlight_open(spot, "Đồng hồ"));
        assert!(
            !spotlight_open(HOME, "Cài đặt"),
            "the home screen has the app's name only"
        );
        let siri =
            "app=x\n*Gợi ý của Siri|50,91\n*RustDesk|54,171\n*Cài đặt|238,171\n*Tìm kiếm|73,211";
        assert!(
            !spotlight_open(siri, "Cài đặt"),
            "Spotlight open, nothing typed"
        );
    }

    #[test]
    fn labels_ignore_jitter_and_glyphs() {
        let a = "app=x\n*17:11|49,61\n*•ll -|229,61\n*Cài đặt|147,92\n*Wi-Fi|73,306";
        let b = "app=x\n*17:12|48,60\n*•Il ?|230,60\n*Cài đặt|148,93\n*Wi-Fi|74,305";
        assert_eq!(labels(a), labels(b));
        assert_eq!(labels(a).len(), 2);
    }

    #[test]
    fn ocr_matches_ignore_accents_only_as_a_fallback() {
        let home = "app=iPhone Mirroring (ocr)\n*Đồng hó|244,356\n*Cải đặt|245,496\n*Cài|10,10";
        assert_eq!(find_line(home, "Đồng hồ"), None);
        assert_eq!(find_line_ocr(home, "Đồng hồ").map(|f| f.y), Some(356));
        assert_eq!(find_line_ocr(home, "cài đặt").map(|f| f.y), Some(496));
        // an exact match wins over a folded one
        assert_eq!(find_line_ocr(home, "Cài").map(|f| f.y), Some(10));
    }

    #[test]
    fn home_icon_offset_only_on_the_home_screen() {
        assert_eq!(home_icon_offset(HOME, 498), Some(28));
        assert_eq!(home_icon_offset(HOME, 542), None, "the search pill");
        assert_eq!(home_icon_offset(HOME, 60), None, "the status bar");
        let settings = "app=iPhone Mirroring (ocr)\n*10:29|50,60\n*Cài đặt|60,138\n*Wi-Fi|74,345\n*Bluetooth|83,385\n*Pin|67,499\n*VPN|71,538\n*Galaxy|200,347\n*Bật|245,384\n*Tìm kiếm|86,601";
        assert_eq!(home_icon_offset(settings, 499), None);
        let android = "app=com.android.launcher3\n*Phone|100,2000\n*Search|360,2200";
        assert_eq!(home_icon_offset(android, 2000), None);
    }

    fn node(attrs: &str, inner: &str) -> String {
        format!("<node {attrs}>{inner}</node>")
    }

    fn dump(inner: &str) -> String {
        format!(
            "junk<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation=\"0\">{}</hierarchy>",
            node("package=\"com.example\" bounds=\"[0,0][720,1600]\"", inner)
        )
    }

    fn lines(xml: &str) -> Vec<String> {
        compact_screen(xml).unwrap().lines
    }

    #[test]
    fn merges_child_texts_and_drops_layout_noise() {
        let xml = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../test/fixtures/settings.xml"
        ))
        .unwrap();
        let s = compact_screen(&xml).unwrap();
        assert_eq!(s.app, "com.android.settings");
        for want in [
            "*Wi‑Fi · Example WiFi|360,375",
            "*Bluetooth · Off|360,495",
            "*Display|360,1159",
            "#Search settings|371,267",
        ] {
            assert!(
                s.lines.iter().any(|l| l == want),
                "missing {want}: {:#?}",
                s.lines
            );
        }
        assert!(!s.lines.iter().any(|l| l.contains("dashboard_tile")));
        assert!(!s.lines.iter().any(|l| l.starts_with(" Display")));
        // the raw dump is ~9k tokens, mobile-mcp's element list ~2.3k
        assert!(s.lines.join("\n").chars().count() / 4 < 150);
    }

    #[test]
    fn keeps_nested_tappables_separate() {
        let subtitle = node("text=\"subtitle\" bounds=\"[0,50][300,100]\"", "");
        let toggle = node(
            "clickable=\"true\" checkable=\"true\" checked=\"true\" resource-id=\"a:id/switch\" bounds=\"[600,0][720,100]\"",
            "",
        );
        let xml = dump(&node(
            "clickable=\"true\" text=\"Row\" bounds=\"[0,0][720,100]\"",
            &(subtitle + &toggle),
        ));
        assert_eq!(lines(&xml), ["*Row · subtitle|360,50", "*switch|660,50 on"]);
    }

    #[test]
    fn reads_appium_page_source() {
        let xml = "<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy index=\"0\" class=\"hierarchy\" rotation=\"0\" width=\"720\" height=\"1522\">\
            <android.widget.FrameLayout package=\"com.example\" bounds=\"[0,0][720,1600]\" displayed=\"true\">\
            <android.widget.LinearLayout clickable=\"true\" bounds=\"[0,0][720,100]\" displayed=\"true\">\
            <android.widget.TextView text=\"Hiển thị\" bounds=\"[0,0][300,100]\" displayed=\"true\"/>\
            </android.widget.LinearLayout>\
            <android.widget.TextView text=\"hidden\" bounds=\"[0,100][300,200]\" displayed=\"false\"/>\
            </android.widget.FrameLayout></hierarchy>";
        let s = compact_screen(xml).unwrap();
        assert_eq!(s.app, "com.example");
        assert_eq!(s.lines, ["*Hiển thị|360,50"]);
    }

    #[test]
    fn skips_zero_size_and_offscreen() {
        let xml = dump(
            &(node("text=\"gone\" bounds=\"[0,0][0,0]\"", "")
                + &node("text=\"below\" bounds=\"[0,1700][720,1800]\"", "")
                + &node("text=\"here\" bounds=\"[0,0][100,100]\"", "")),
        );
        assert_eq!(lines(&xml), [" here|50,50"]);
    }

    #[test]
    fn flags_disabled_and_focused() {
        let xml = dump(
            &(node(
                "clickable=\"true\" enabled=\"false\" text=\"Next\" bounds=\"[0,0][100,100]\"",
                "",
            ) + &node(
                "class=\"android.widget.EditText\" focused=\"true\" text=\"\" hint=\"Email\" bounds=\"[0,100][720,200]\"",
                "",
            )),
        );
        assert_eq!(lines(&xml), ["*Next|50,50 off", "#Email|360,150 focus"]);
    }

    #[test]
    fn no_merge_into_screen_sized_tappable() {
        let texts = node("text=\"Messages\" bounds=\"[0,300][200,350]\"", "")
            + &node("text=\"Links&#10;Files\" bounds=\"[0,400][720,450]\"", "");
        let xml = dump(&node(
            "clickable=\"true\" bounds=\"[0,0][720,1500]\"",
            &texts,
        ));
        assert_eq!(lines(&xml), [" Messages|100,325", " Links Files|360,425"]);
    }

    #[test]
    fn drops_id_only_line_stacked_on_labelled() {
        let xml = dump(
            &(node(
                "clickable=\"true\" resource-id=\"g:id/search_widget_ghost_lens\" bounds=\"[600,400][660,500]\"",
                "",
            ) + &node(
                "clickable=\"true\" content-desc=\"Camera search\" bounds=\"[600,400][660,500]\"",
                "",
            ) + &node(
                "clickable=\"true\" resource-id=\"g:id/only_id\" bounds=\"[0,400][100,500]\"",
                "",
            )),
        );
        assert_eq!(lines(&xml), ["*Camera search|630,450", "*only_id|50,450"]);
    }

    const SCREEN: &str = "app=com.android.settings\n Display|412,159\n*Display size · Default|360,1170\n*Display|360,1159\n*Hiển thị|360,200";

    #[test]
    fn prefers_exact_tappable() {
        let f = find_line(SCREEN, "display").unwrap();
        assert_eq!((f.x, f.y, f.matches), (360, 1159, 1));
    }

    #[test]
    fn matches_merged_part_and_unicode() {
        assert_eq!(
            find_line(SCREEN, "Default").map(|f| (f.x, f.y)),
            Some((360, 1170))
        );
        assert_eq!(
            find_line(SCREEN, "hiển thị").map(|f| (f.x, f.y)),
            Some((360, 200))
        );
    }

    #[test]
    fn typographic_quotes_and_dashes() {
        let dialog = "app=com.google.android.permissioncontroller\n*Don’t allow|360,1036\n*Wi‑Fi – settings|360,400";
        assert_eq!(find_line(dialog, "Don't allow").map(|f| f.y), Some(1036));
        assert_eq!(
            find_line(dialog, "wi-fi - settings").map(|f| f.y),
            Some(400)
        );
    }

    #[test]
    fn null_when_nothing_matches() {
        assert!(find_line(SCREEN, "Bluetooth").is_none());
    }
}

// berth-permissions: the window that walks the person through the two macOS
// permissions iPhone Mirroring needs, for "Berth Mobile Mirroring.app".
//
//   berth-permissions <app path>   show the window (exits 0 once both are on)
//   berth-permissions --check      print "ax sc" as 0/1 (a fresh process sees
//                                  a new Screen Recording grant; we don't)
//
// It ships inside the helper app (Contents/MacOS), started by it, so macOS
// asks about and lists the app. Kept small: a status row per permission with
// a button that opens its page in System Settings, and the app as a tile to
// drag into the list when it isn't there.
import AppKit
import ApplicationServices
import CoreGraphics

if CommandLine.arguments.dropFirst().first == "--check" {
    print("\(AXIsProcessTrusted() ? 1 : 0) \(CGPreflightScreenCaptureAccess() ? 1 : 0)")
    exit(0)
}
guard CommandLine.arguments.count > 1 else {
    FileHandle.standardError.write("usage: berth-permissions <app path> | --check\n".data(using: .utf8)!)
    exit(2)
}
let appURL = URL(fileURLWithPath: CommandLine.arguments[1])
let appName = "Berth Mobile Mirroring"

/// Both permissions as a fresh process sees them.
func granted() -> (ax: Bool, sc: Bool) {
    // BERTH_PERMISSIONS_PREVIEW=1: the window as a person without them sees it
    if ProcessInfo.processInfo.environment["BERTH_PERMISSIONS_PREVIEW"] != nil { return (false, false) }
    let p = Process()
    p.executableURL = URL(fileURLWithPath: CommandLine.arguments[0])
    p.arguments = ["--check"]
    let out = Pipe()
    p.standardOutput = out
    guard (try? p.run()) != nil else { return (AXIsProcessTrusted(), false) }
    p.waitUntilExit()
    let s = String(data: out.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
    let v = s.split(separator: " ").map { $0.hasPrefix("1") }
    return (v.first ?? false, v.count > 1 && v[1])
}

/// The app as a tile: drag it into the list in System Settings.
final class Tile: NSView, NSDraggingSource {
    override func draw(_ dirtyRect: NSRect) {
        NSColor.quaternaryLabelColor.setFill()
        NSBezierPath(roundedRect: bounds, xRadius: 10, yRadius: 10).fill()
        NSWorkspace.shared.icon(forFile: appURL.path).draw(in: NSRect(x: 10, y: 8, width: 32, height: 32))
        (appName as NSString).draw(
            at: NSPoint(x: 52, y: 15),
            withAttributes: [.font: NSFont.systemFont(ofSize: 13, weight: .semibold), .foregroundColor: NSColor.labelColor])
    }
    override func mouseDragged(with event: NSEvent) {
        let item = NSDraggingItem(pasteboardWriter: appURL as NSURL)
        let image = NSWorkspace.shared.icon(forFile: appURL.path)
        item.setDraggingFrame(NSRect(x: 10, y: 8, width: 32, height: 32), contents: image)
        beginDraggingSession(with: [item], event: event, source: self)
    }
    func draggingSession(_ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation { .copy }
}

final class Row {
    let status = NSTextField(labelWithString: "")
    let button: NSButton
    init(open: @escaping () -> Void) {
        button = NSButton(title: "Mở Cài đặt", target: nil, action: nil)
        button.bezelStyle = .rounded
        handler = open
        button.target = self
        button.action = #selector(click)
    }
    private let handler: () -> Void
    @objc func click() { handler() }
    func set(_ on: Bool) {
        status.stringValue = on ? "✓ Đã cho phép" : "Chưa cho phép"
        status.textColor = on ? .systemGreen : .secondaryLabelColor
        button.isHidden = on
    }
}

func openSettings(_ pane: String) {
    NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?\(pane)")!)
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)

let ax = Row {
    // adds the app to the list (switched off), then shows the page
    let opts = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: false] as CFDictionary
    _ = AXIsProcessTrustedWithOptions(opts)
    openSettings("Privacy_Accessibility")
}
let sc = Row {
    _ = CGRequestScreenCaptureAccess()
    openSettings("Privacy_ScreenCapture")
}

func label(_ s: String, size: CGFloat = 13, bold: Bool = false, secondary: Bool = false) -> NSTextField {
    let l = NSTextField(wrappingLabelWithString: s)
    l.font = .systemFont(ofSize: size, weight: bold ? .semibold : .regular)
    if secondary { l.textColor = .secondaryLabelColor }
    l.preferredMaxLayoutWidth = 380
    return l
}

func row(_ title: String, _ detail: String, _ r: Row) -> NSView {
    let text = NSStackView(views: [label(title, bold: true), label(detail, size: 11, secondary: true)])
    text.orientation = .vertical
    text.alignment = .leading
    text.spacing = 2
    let line = NSStackView(views: [text, NSView(), r.status, r.button])
    line.distribution = .fill
    line.spacing = 10
    return line
}

let tile = Tile()
tile.translatesAutoresizingMaskIntoConstraints = false
tile.widthAnchor.constraint(equalToConstant: 230).isActive = true
tile.heightAnchor.constraint(equalToConstant: 48).isActive = true
let done = label("Xong. Agent dùng được iPhone qua iPhone Mirroring.", bold: true)
done.textColor = .systemGreen
done.isHidden = true

let stack = NSStackView(views: [
    label("Cho phép \(appName)", size: 17, bold: true),
    label("Để agent điều khiển iPhone qua cửa sổ iPhone Mirroring, macOS cần bạn bật hai quyền cho app này. Quyền chỉ dùng khi agent thao tác với iPhone.", secondary: true),
    row("Accessibility", "Bấm, gõ phím và vuốt trong cửa sổ iPhone Mirroring", ax),
    row("Screen Recording", "Chụp cửa sổ iPhone Mirroring để đọc màn hình", sc),
    label("Không thấy app trong danh sách? Kéo ô này thả vào danh sách:", size: 11, secondary: true),
    tile,
    done,
])
stack.orientation = .vertical
stack.alignment = .leading
stack.spacing = 14
stack.edgeInsets = NSEdgeInsets(top: 20, left: 20, bottom: 20, right: 20)
for v in stack.arrangedSubviews where v is NSStackView {
    v.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -40).isActive = true
}

let window = NSWindow(
    contentRect: NSRect(x: 0, y: 0, width: 460, height: 340),
    styleMask: [.titled, .closable], backing: .buffered, defer: false)
window.title = appName
window.contentView = stack
window.center()
window.level = .floating
window.isReleasedWhenClosed = false

final class Delegate: NSObject, NSWindowDelegate, NSApplicationDelegate {
    func windowWillClose(_ notification: Notification) { exit(1) }
}
let delegate = Delegate()
window.delegate = delegate
app.delegate = delegate

func refresh() {
    let g = granted()
    ax.set(g.ax)
    sc.set(g.sc)
    if g.ax && g.sc {
        done.isHidden = false
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { exit(0) }
    }
}
refresh()
Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { _ in refresh() }

window.makeKeyAndOrderFront(nil)
app.activate(ignoringOtherApps: true)
app.run()

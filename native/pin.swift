// berth-pin: the window where the person saves the PIN of each Android phone,
// for "Berth Mobile Mirroring.app" (which keeps them in the keychain).
//
//   berth-pin    started by the helper with pipes; speaks JSON lines:
//     in:  {"phones":[{"serial","model","state":"set|failed|none","locked"}],
//           "message":{"serial","text","ok"}}
//     out: {"op":"save","serial","pin"} | {"op":"test","serial"} | {"op":"refresh"}
//
// The PIN only goes down the pipe to the helper; nothing here stores it.
import AppKit

struct Phone: Decodable {
    let serial: String
    let model: String
    let state: String
    let locked: Bool
}
struct Message: Decodable {
    let serial: String?
    let text: String
    let ok: Bool
}
struct Update: Decodable {
    let phones: [Phone]?
    let message: Message?
}

func send(_ obj: [String: String]) {
    guard let data = try? JSONSerialization.data(withJSONObject: obj) else { return }
    FileHandle.standardOutput.write(data)
    FileHandle.standardOutput.write("\n".data(using: .utf8)!)
}

func label(_ s: String, size: CGFloat = 13, bold: Bool = false, secondary: Bool = false) -> NSTextField {
    let l = NSTextField(wrappingLabelWithString: s)
    l.font = .systemFont(ofSize: size, weight: bold ? .semibold : .regular)
    if secondary { l.textColor = .secondaryLabelColor }
    l.preferredMaxLayoutWidth = 520
    return l
}

final class Row: NSObject, NSTextFieldDelegate {
    let serial: String
    let view: NSStackView
    let status = NSTextField(labelWithString: "")
    let field = NSSecureTextField()
    let save = NSButton(title: "Lưu", target: nil, action: nil)
    let test = NSButton(title: "Thử mở khoá", target: nil, action: nil)

    init(_ p: Phone) {
        serial = p.serial
        let text = NSStackView(views: [label(p.model, bold: true), label(p.serial, size: 11, secondary: true)])
        text.orientation = .vertical
        text.alignment = .leading
        text.spacing = 2
        field.placeholderString = "PIN"
        field.translatesAutoresizingMaskIntoConstraints = false
        field.widthAnchor.constraint(equalToConstant: 110).isActive = true
        status.font = .systemFont(ofSize: 12)
        view = NSStackView(views: [text, NSView(), status, field, save, test])
        view.spacing = 8
        super.init()
        field.delegate = self
        save.bezelStyle = .rounded
        test.bezelStyle = .rounded
        save.target = self
        save.action = #selector(doSave)
        test.target = self
        test.action = #selector(doTest)
        update(p)
    }

    func update(_ p: Phone) {
        switch p.state {
        case "set":
            status.stringValue = "✓ Đã lưu PIN"
            status.textColor = .systemGreen
            field.placeholderString = "PIN mới"
        case "failed":
            status.stringValue = "⚠ Mở khoá chưa được: nhập lại PIN"
            status.textColor = .systemOrange
            field.placeholderString = "PIN"
        default:
            status.stringValue = "Chưa có PIN"
            status.textColor = .secondaryLabelColor
            field.placeholderString = "PIN"
        }
        test.isEnabled = p.state == "set"
        test.toolTip = p.locked ? "Mở khoá điện thoại bằng PIN đã lưu" : "Khoá màn hình điện thoại rồi mở lại bằng PIN đã lưu"
        save.isEnabled = !field.stringValue.isEmpty
    }

    func controlTextDidChange(_ obj: Notification) { save.isEnabled = !field.stringValue.isEmpty }

    // Return in the field saves
    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        if selector == #selector(NSResponder.insertNewline(_:)) {
            doSave()
            return true
        }
        return false
    }

    @objc func doSave() {
        let pin = field.stringValue
        guard !pin.isEmpty else { return }
        field.stringValue = ""
        save.isEnabled = false
        status.stringValue = "Đang lưu…"
        status.textColor = .secondaryLabelColor
        send(["op": "save", "serial": serial, "pin": pin])
    }

    @objc func doTest() {
        test.isEnabled = false
        status.stringValue = "Đang mở khoá…"
        status.textColor = .secondaryLabelColor
        send(["op": "test", "serial": serial])
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)

let list = NSStackView()
list.orientation = .vertical
list.alignment = .leading
list.spacing = 12
let empty = label("Chưa thấy điện thoại Android nào cắm vào máy này (đã bật USB debugging và cho phép máy tính này).", secondary: true)
let message = label("")
message.isHidden = true

let stack = NSStackView(views: [
    label("Mở khoá điện thoại bằng PIN", size: 17, bold: true),
    label("Agent ra lệnh key UNLOCK, plugin tự gõ PIN; agent không thấy PIN. PIN nằm trong Keychain của Mac này. Mỗi PIN chỉ được thử một lần: sai thì dừng, chờ anh nhập lại ở đây.", secondary: true),
    list,
    empty,
    message,
])
stack.orientation = .vertical
stack.alignment = .leading
stack.spacing = 14
stack.edgeInsets = NSEdgeInsets(top: 20, left: 20, bottom: 20, right: 20)
list.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -40).isActive = true

let window = NSWindow(
    contentRect: NSRect(x: 0, y: 0, width: 640, height: 240),
    styleMask: [.titled, .closable], backing: .buffered, defer: false)
window.title = "Berth Mobile"
window.contentView = stack
window.center()
window.level = .floating
window.isReleasedWhenClosed = false

final class Delegate: NSObject, NSWindowDelegate, NSApplicationDelegate {
    func windowWillClose(_ notification: Notification) { exit(0) }
}
let delegate = Delegate()
window.delegate = delegate
app.delegate = delegate

var rows: [String: Row] = [:]

func apply(_ u: Update) {
    if let phones = u.phones {
        let serials = phones.map { $0.serial }
        if serials != list.arrangedSubviews.compactMap({ v in rows.first { $0.value.view === v }?.key }) {
            for v in list.arrangedSubviews { list.removeArrangedSubview(v); v.removeFromSuperview() }
            var kept: [String: Row] = [:]
            for p in phones {
                let r = rows[p.serial] ?? Row(p)
                kept[p.serial] = r
                list.addArrangedSubview(r.view)
                r.view.widthAnchor.constraint(equalTo: list.widthAnchor).isActive = true
            }
            rows = kept
        }
        for p in phones { rows[p.serial]?.update(p) }
        empty.isHidden = !phones.isEmpty
    }
    if let m = u.message {
        message.stringValue = m.text
        message.textColor = m.ok ? .systemGreen : .systemRed
        message.isHidden = false
    }
    window.layoutIfNeeded()
    window.setContentSize(stack.fittingSize)
}

var buffer = Data()
FileHandle.standardInput.readabilityHandler = { h in
    let chunk = h.availableData
    if chunk.isEmpty { DispatchQueue.main.async { exit(0) } ; return }
    buffer.append(chunk)
    while let nl = buffer.firstIndex(of: 10) {
        let line = buffer.subdata(in: buffer.startIndex..<nl)
        buffer.removeSubrange(buffer.startIndex...nl)
        if let u = try? JSONDecoder().decode(Update.self, from: line) {
            DispatchQueue.main.async { apply(u) }
        }
    }
}
Timer.scheduledTimer(withTimeInterval: 4, repeats: true) { _ in send(["op": "refresh"]) }

window.makeKeyAndOrderFront(nil)
app.activate(ignoringOtherApps: true)
app.run()

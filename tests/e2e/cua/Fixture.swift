// A GUI fixture with independent feedback. No user documents or pasteboard access.
import AppKit

let app = NSApplication.shared
let out = URL(fileURLWithPath: CommandLine.arguments[1])

final class Probe: NSObject {
  let field = NSTextField(frame: NSRect(x: 25, y: 96, width: 320, height: 26))
  let toggle = NSButton(checkboxWithTitle: "CUA check", target: nil, action: nil)
  var presses = 0
  var phase = ""

  @objc func apply() {
    presses += 1
    publish()
  }

  func publish() {
    let state: [String: Any] = [
      "presses": presses, "text": field.stringValue, "phase": phase,
      "checked": toggle.state == .on, "pid": getpid(),
    ]
    try? JSONSerialization.data(withJSONObject: state).write(to: out, options: .atomic)
  }
}
let probe = Probe()
let window = NSWindow(
  contentRect: NSRect(x: 80, y: 100, width: 380, height: 180),
  styleMask: [.titled, .closable, .miniaturizable], backing: .buffered, defer: false)
window.title = "AGI CUA Test"
let apply = NSButton(title: "CUA Apply", target: probe, action: #selector(Probe.apply))
apply.frame = NSRect(x: 210, y: 30, width: 140, height: 34)
probe.field.setAccessibilityLabel("CUA Input")
probe.field.stringValue = "initial"
probe.toggle.frame = NSRect(x: 25, y: 30, width: 170, height: 34)
let secret = NSSecureTextField(frame: NSRect(x: 25, y: 135, width: 320, height: 26))
secret.stringValue = "private-fixture-sentinel"
for view in [apply, probe.toggle, probe.field, secret] {
  window.contentView?.addSubview(view)
}
window.initialFirstResponder = probe.field
app.setActivationPolicy(.regular)
window.orderFrontRegardless()
var other: NSWindow?
Timer.scheduledTimer(withTimeInterval: 0.1, repeats: true) { _ in
  if let phase = try? String(contentsOf: out.appendingPathExtension("phase"), encoding: .utf8),
    phase != probe.phase
  {
    switch phase {
    case "renamed": apply.title = "Different Action"
    case "overlap":
      let sibling = NSWindow(
        contentRect: window.contentRect(forFrameRect: window.frame),
        styleMask: window.styleMask, backing: .buffered, defer: false)
      sibling.title = "CUA Other Window"
      sibling.setFrame(window.frame, display: true)
      sibling.orderFrontRegardless()
      other = sibling
    case "minimized": window.miniaturize(nil)
    default: break
    }
    probe.phase = phase
  }
  probe.publish()
}
app.run()

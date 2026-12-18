// Usage: Probe <private-feedback.json> [phase-file]. The runner keeps both paths
// private and increments the integer phase to request a fresh challenge.
import AppKit

let app = NSApplication.shared
let feedback = URL(fileURLWithPath: CommandLine.arguments[1])
let phaseFile =
  CommandLine.arguments.count > 2
  ? URL(fileURLWithPath: CommandLine.arguments[2]) : feedback.appendingPathExtension("phase")

// Only the pixels carry the instruction. Never put the answers into a native
// label, tooltip, identifier, window title or accessibility attribute.
final class Challenge: NSView {
  var code = ""
  var color = ""

  override func draw(_ dirtyRect: NSRect) {
    NSColor.white.setFill()
    NSBezierPath(roundedRect: bounds, xRadius: 14, yRadius: 14).fill()
    func drawText(_ text: String, _ x: CGFloat, _ y: CGFloat, _ font: NSFont, _ ink: NSColor) {
      let attributes: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: ink]
      let size = text.size(withAttributes: attributes)
      text.draw(at: NSPoint(x: x - size.width / 2, y: y), withAttributes: attributes)
    }
    let label = NSFont.systemFont(ofSize: 16, weight: .medium)
    drawText("Enter code", 120, 80, label, .darkGray)
    drawText("Select color", 360, 80, label, .darkGray)
    drawText(code, 120, 13, .monospacedSystemFont(ofSize: 48, weight: .bold), .black)
    let ink: NSColor =
      ["Red": .systemRed, "Green": .systemGreen, "Blue": .systemBlue][color] ?? .black
    drawText(
      color, 360, 13, .systemFont(ofSize: 47, weight: .bold), ink.shadow(withLevel: 0.25) ?? ink)
  }
}

@MainActor
final class Probe: NSObject {
  let window = NSWindow(
    contentRect: NSRect(x: 80, y: 100, width: 520, height: 340),
    styleMask: [.titled, .closable], backing: .buffered, defer: false)
  let challenge = Challenge(frame: NSRect(x: 20, y: 204, width: 480, height: 116))
  let field = NSTextField(frame: NSRect(x: 154, y: 148, width: 346, height: 36))
  let status = NSTextField(labelWithString: "")
  let confirm = NSButton(title: "CUA Confirm", target: nil, action: nil)
  let colors = ["Red", "Green", "Blue"]
  var buttons = [NSButton]()
  var phase = 0
  var selected = ""
  var attempts = 0
  var success = false
  var history = [[String: Any]]()
  var lastFeedback: Data?

  override init() {
    super.init()
    window.title = "CUA Dispatch"
    window.appearance = NSAppearance(named: .aqua)
    challenge.setAccessibilityElement(false)
    challenge.setAccessibilityChildren([])
    let label = NSTextField(labelWithString: "Your code")
    label.frame = NSRect(x: 26, y: 154, width: 116, height: 24)
    label.font = .systemFont(ofSize: 18, weight: .medium)
    field.font = .monospacedSystemFont(ofSize: 22, weight: .medium)
    field.alignment = .center
    field.setAccessibilityLabel("CUA Code")
    status.frame = NSRect(x: 26, y: 29, width: 260, height: 24)
    status.font = .systemFont(ofSize: 17, weight: .semibold)
    confirm.target = self
    confirm.action = #selector(submit)
    confirm.controlSize = .large
    confirm.frame = NSRect(x: 290, y: 20, width: 210, height: 44)
    for view in [challenge, label, field, status, confirm] {
      window.contentView?.addSubview(view)
    }
    window.initialFirstResponder = field
  }

  func reset(_ next: Int) {
    phase = next
    attempts = 0
    success = false
    selected = ""
    field.isEnabled = true
    field.stringValue = ""
    confirm.isEnabled = true
    status.stringValue = "Ready"
    status.textColor = .secondaryLabelColor

    let alphabet = "ACDEFHJKLMNPRTUVWXY3479"
    let previous = challenge.code
    repeat {
      challenge.code = String((0..<4).map { _ in alphabet.randomElement()! })
    } while challenge.code == previous
    challenge.color = colors.filter { $0 != challenge.color }.randomElement()!
    challenge.needsDisplay = true

    let oldOrder = buttons.map { $0.title }
    var order = colors.shuffled()
    while order == oldOrder { order.shuffle() }
    for button in buttons { button.removeFromSuperview() }
    buttons = order.enumerated().map { index, name in
      let button = NSButton(title: name, target: self, action: #selector(selectColor(_:)))
      button.setButtonType(.pushOnPushOff)
      button.controlSize = .large
      button.frame = NSRect(x: 20 + 164 * index, y: 84, width: 152, height: 44)
      window.contentView?.addSubview(button)
      return button
    }
    window.displayIfNeeded()
  }

  @objc func selectColor(_ sender: NSButton) {
    guard !success, buttons.contains(sender) else { return }
    selected = sender.title
    for button in buttons {
      button.state = button === sender ? .on : .off
      button.bezelColor = button === sender ? .systemBlue : nil
    }
    publish()
  }

  var snapshot: [String: Any] {
    [
      "phase": phase, "code": challenge.code, "color": challenge.color,
      "order": buttons.map { $0.title }, "text": field.stringValue,
      "selected": selected, "success": success,
    ]
  }

  @objc func submit() {
    guard !success else { return }
    attempts += 1
    success = field.stringValue == challenge.code && selected == challenge.color
    history.append(snapshot)
    status.stringValue = success ? "Success" : "Incorrect. Try again."
    status.textColor = success ? .systemGreen : .systemRed
    if success {
      field.isEnabled = false
      confirm.isEnabled = false
      for button in buttons { button.isEnabled = false }
    }
    publish()
  }

  @objc func tick(_ timer: Timer?) {
    let raw = try? String(contentsOf: phaseFile, encoding: .utf8)
    let next = Int(raw?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "") ?? 1
    if phase == 0 {
      reset(max(1, next))
      window.orderFrontRegardless()
    } else if next > phase {
      reset(next)
    }
    publish()
  }

  func publish() {
    var state = snapshot
    state["pid"] = getpid()
    state["attempts"] = attempts
    state["history"] = history
    do {
      let data = try JSONSerialization.data(withJSONObject: state, options: [.sortedKeys])
      guard data != lastFeedback else { return }
      try data.write(to: feedback, options: .atomic)
      lastFeedback = data
    } catch {
      fatalError("Cannot write fixture feedback: \(error)")
    }
  }
}

MainActor.assumeIsolated {
  app.setActivationPolicy(.regular)
  let probe = Probe()
  probe.tick(nil)
  Timer.scheduledTimer(
    timeInterval: 0.1, target: probe, selector: #selector(Probe.tick(_:)), userInfo: nil,
    repeats: true)
  app.run()
}

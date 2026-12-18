import AppKit
import ApplicationServices

func attribute(_ el: AXUIElement, _ key: String) -> CFTypeRef? {
  var result: CFTypeRef?
  guard AXUIElementCopyAttributeValue(el, key as CFString, &result) == .success else { return nil }
  return result
}

func element(_ el: AXUIElement, _ key: String) -> AXUIElement? {
  guard let v = attribute(el, key), CFGetTypeID(v) == AXUIElementGetTypeID() else { return nil }
  return (v as! AXUIElement)
}

private func set(_ el: AXUIElement, _ key: String, _ value: CFTypeRef) throws {
  guard AXUIElementSetAttributeValue(el, key as CFString, value) == .success else {
    throw Failure("ax_write_failed", "control rejected the requested change")
  }
}

func belongs(_ el: AXUIElement, _ pid: pid_t) -> Bool {
  var actual: pid_t = 0
  return AXUIElementGetPid(el, &actual) == .success && actual == pid
}

func bounds(_ el: AXUIElement) -> CGRect? {
  var origin = CGPoint.zero
  var size = CGSize.zero
  guard let pos = attribute(el, kAXPositionAttribute), CFGetTypeID(pos) == AXValueGetTypeID(),
    let dim = attribute(el, kAXSizeAttribute), CFGetTypeID(dim) == AXValueGetTypeID(),
    AXValueGetValue(pos as! AXValue, .cgPoint, &origin),
    AXValueGetValue(dim as! AXValue, .cgSize, &size),
    [origin.x, origin.y, size.width, size.height].allSatisfy({ $0.isFinite && abs($0) <= 1_000_000 }
    )
  else { return nil }
  return CGRect(origin: origin, size: size)
}

func secure(_ el: AXUIElement) -> Bool {
  attribute(el, kAXSubroleAttribute) as? String == kAXSecureTextFieldSubrole
}

func uniquelyVisible(_ window: AXUIElement, _ frame: CGRect, _ pid: pid_t) -> Bool {
  guard attribute(window, kAXMinimizedAttribute) as? Bool == false, bounds(window) == frame,
    let all = attribute(AXUIElementCreateApplication(pid), kAXWindowsAttribute) as? [AXUIElement],
    all.count <= 128, all.contains(where: { CFEqual($0, window) })
  else { return false }
  // ScreenCaptureKit may omit an off-screen or minimized sibling window.
  return all.allSatisfy { CFEqual($0, window) || bounds($0)?.integral != frame.integral }
}

func actions(_ el: AXUIElement) -> [String] {
  var names: CFArray?
  guard AXUIElementCopyActionNames(el, &names) == .success else { return [] }
  return names as? [String] ?? []
}

private struct Observation {
  let id = UUID().uuidString
  let windowID: String?
  let details: Bool
  let finder: Bool
  var items = [String: FinderSelection]()
  var elements = [String: AXUIElement]()
  var rows = [Object]()
  var lines = [String]()
  var truncated = false

  mutating func visit(_ el: AXUIElement, pid: pid_t, depth: Int, limit: Int, maxDepth: Int) {
    guard lines.count < limit, depth <= maxDepth else {
      truncated = true
      return
    }
    guard belongs(el, pid) else { return }
    // A JavaScript surface remembers the latest snapshot. An older element
    // reference must not alias the same row number after a refresh.
    let key = "el-\(id)-\(lines.count+1)"
    let indent = String(repeating: "  ", count: depth)
    if secure(el) {
      lines.append("\(indent)[\(key)] AXSecureTextField (redacted)")
      return
    }
    elements[key] = el
    let role = attribute(el, kAXRoleAttribute) as? String ?? "unknown"
    let file = finder && windowID != nil ? FinderSelection(el, pid: pid) : nil
    if let file { items[key] = file }
    var editable = DarwinBoolean(false)
    let canSet =
      !finder && (role == kAXTextFieldRole || role == kAXTextAreaRole)
      && AXUIElementIsAttributeSettable(el, kAXValueAttribute as CFString, &editable) == .success
      && editable.boolValue
    var row: Object = ["elementId": key, "role": role, "canSetValue": canSet]
    let fields = [
      ("title", kAXTitleAttribute), ("description", kAXDescriptionAttribute),
      ("value", kAXValueAttribute),
    ]
    let text = fields.compactMap { name, attr -> String? in
      guard let v = attribute(el, attr) else { return nil }
      if let s = v as? String {
        let prefix = s.prefix(256)
        let clipped = String(prefix)
        row[name] = clipped
        if prefix.endIndex != s.endIndex {
          row[name + "Truncated"] = true
          return clipped.debugDescription + " (\(name) truncated)"
        }
        return clipped.isEmpty ? nil : clipped.debugDescription
      }
      if let number = v as? NSNumber {
        row[name] = number
        return number.stringValue
      }
      return nil
    }.joined(separator: " ")
    if details {
      if let file {
        row["canSelect"] = true
        row["selected"] = file.selected
      }
      row["canPress"] = actions(el).contains(kAXPressAction)
      rows.append(row)
    }
    let hint =
      file.map { " (selectItem, selected=\($0.selected))" }
      ?? (canSet ? " (editable via setValue)" : "")
    lines.append("\(indent)[\(key)] \(role) \(text)\(hint)")
    var children: CFArray?
    guard
      AXUIElementCopyAttributeValues(el, kAXChildrenAttribute as CFString, 0, limit + 1, &children)
        == .success,
      let list = children as? [AXUIElement]
    else { return }
    for child in list {
      guard lines.count < limit, depth < maxDepth else {
        truncated = true
        break
      }
      visit(child, pid: pid, depth: depth + 1, limit: limit, maxDepth: maxDepth)
    }
  }
}

@MainActor
final class WindowDirectory {
  var windows = [String: AXUIElement]()
}

@MainActor
final class Target {
  let app: NSRunningApplication
  let root: AXUIElement
  // Window identities survive a new JS program selecting the same running
  // app in this session. Observation state remains private to each handle.
  let directory: WindowDirectory
  private var snapshot: Observation?
  private var screenshot: PressMap?

  init(_ app: NSRunningApplication, directory: WindowDirectory) {
    self.app = app
    self.directory = directory
    root = AXUIElementCreateApplication(app.processIdentifier)
    AXUIElementSetMessagingTimeout(root, 1)
  }

  private func listWindows() throws -> [Object] {
    guard let list = attribute(root, kAXWindowsAttribute) as? [AXUIElement] else {
      throw Failure("ax_unavailable", "cannot read windows of the selected application")
    }
    var fresh = [String: AXUIElement]()
    var rows = [Object]()
    for w in list.prefix(128) where belongs(w, app.processIdentifier) {
      let key = directory.windows.first { CFEqual($0.value, w) }?.key ?? UUID().uuidString
      fresh[key] = w
      var row: Object = [
        "windowId": key, "title": attribute(w, kAXTitleAttribute) as? String ?? "",
        "isMinimized": attribute(w, kAXMinimizedAttribute) as? Bool ?? false,
      ]
      if let r = bounds(w) {
        row["bounds"] = ["x": r.minX, "y": r.minY, "width": r.width, "height": r.height]
      }
      rows.append(row)
    }
    directory.windows = fresh
    return rows
  }

  func dispatch(_ method: String, _ p: Object) async throws -> Any {
    if method == "listWindows" { return try listWindows() }
    let windowID = p["windowId"] as? String
    let win = windowID.flatMap { directory.windows[$0] }
    if p["windowId"] != nil {
      guard let win, attribute(win, kAXRoleAttribute) != nil else {
        throw Failure("invalid_window", "refresh getWindows")
      }
    }
    let finder = app.bundleIdentifier == "com.apple.finder"
    if finder && ["typeText", "setValue", "selectText"].contains(method) {
      throw Failure("unsupported", "Finder text changes are disabled. Use selectItem for file rows")
    }
    switch method {
    case "getState":
      var observation = Observation(
        windowID: windowID, details: p["details"] as? Bool == true, finder: finder)
      let limit = min(500, max(1, p["maxElements"] as? Int ?? 150))
      let depth = min(30, max(1, p["maxDepth"] as? Int ?? 12))
      observation.visit(
        win ?? root, pid: app.processIdentifier, depth: 0, limit: limit, maxDepth: depth)
      var state: Object = [
        "snapshotId": observation.id, "tree": observation.lines.joined(separator: "\n"),
        "truncated": observation.truncated,
      ]
      state["appHandle"] = p["appHandle"]
      state["windowId"] = windowID
      if observation.details { state["elements"] = observation.rows }
      // Only retain AX identities for dispatch. Do not cache observed text.
      observation.rows.removeAll()
      observation.lines.removeAll()
      snapshot = observation
      return state
    case "screenshot":
      screenshot = nil
      guard let win, let windowID, let frame = bounds(win) else {
        throw Failure("invalid_window", "screenshot requires a window")
      }
      let (image, map) = try await capture(win, windowID: windowID, frame: frame, app: app)
      screenshot = map
      return image
    case "click" where p["elementId"] == nil:
      defer { screenshot = nil }
      guard let win, let screenshot, screenshot.windowID == windowID else {
        throw Failure("screenshot_required", "capture this window before using coordinates")
      }
      let control = try screenshot.resolve(win, p)
      try verify(control, win)
      try press(control, p)
    case "typeText":
      screenshot = nil
      guard let focused = element(root, kAXFocusedUIElementAttribute),
        let text = p["text"] as? String
      else { throw Failure("no_focus", "focus an editable field first") }
      try verify(focused, win)
      try set(focused, kAXSelectedTextAttribute, text as CFString)
    case "listActions", "invoke", "click", "setValue", "selectText", "performAction":
      guard let observation = snapshot, observation.id == p["snapshotId"] as? String,
        observation.windowID == windowID, let key = p["elementId"] as? String,
        let control = observation.elements[key]
      else {
        throw Failure(
          "stale_element",
          "elementId expired or absent. Read getElements() in this program and select the current elementId from the returned array"
        )
      }
      try verify(control, win)
      switch method {
      case "listActions":
        return actions(control) + (observation.items[key] == nil ? [] : ["AXSelect"])
      case "performAction":
        guard finder, let win, p["action"] as? String == "AXSelect", p["argument"] == nil,
          let file = observation.items[key]
        else {
          throw Failure(
            "unsupported", "only AXSelect on a Finder list item with canSelect is supported")
        }
        screenshot = nil
        try file.select(control, window: win, pid: app.processIdentifier)
      case "setValue":
        screenshot = nil
        guard let text = p["value"] as? String else {
          throw Failure("invalid_value", "expected text")
        }
        try set(control, kAXValueAttribute, text as CFString)
      case "selectText":
        screenshot = nil
        try selectText(control, p)
      default:
        screenshot = nil
        try press(control, p)
      }
    default: throw Failure("unsupported", "operation unsupported by the macOS Accessibility helper")
    }
    return ["dispatched": true, "systemPointerMoved": false]
  }

  private func press(_ control: AXUIElement, _ p: Object) throws {
    guard (p["mouseButton"] as? String ?? "left") == "left", (p["clickCount"] as? Int ?? 1) == 1,
      (p["holdMs"] as? Int ?? 0) == 0, (p["modifiers"] as? [String] ?? []).isEmpty
    else {
      throw Failure("unsupported", "only an unmodified AX press is supported")
    }
    guard actions(control).contains(kAXPressAction) else {
      throw Failure(
        "not_pressable",
        "no AXPress action. For editable text use setValue(elementId, value) directly")
    }
    guard AXUIElementPerformAction(control, kAXPressAction as CFString) == .success else {
      throw Failure("ax_press_failed", "control did not accept AXPress")
    }
  }

  private func verify(_ el: AXUIElement, _ win: AXUIElement?) throws {
    guard !app.isTerminated, belongs(el, app.processIdentifier), !secure(el),
      attribute(el, kAXRoleAttribute) != nil
    else {
      throw Failure("invalid_element", "element unavailable or protected")
    }
    if let win, !CFEqual(el, win) {
      guard let owning = element(el, kAXWindowAttribute), CFEqual(win, owning) else {
        throw Failure("stale_element", "control no longer belongs to this window")
      }
    }
  }

  private func selectText(_ el: AXUIElement, _ p: Object) throws {
    guard let value = attribute(el, kAXValueAttribute) as? String,
      let text = p["text"] as? String, !text.isEmpty
    else {
      throw Failure("invalid_value", "selectText requires a nonempty text match")
    }
    let prefix = p["prefix"] as? String ?? ""
    let suffix = p["suffix"] as? String ?? ""
    let match = (value as NSString).range(of: prefix + text + suffix, options: .literal)
    guard match.location != NSNotFound else { throw Failure("missing_text", "text not found") }
    var range = CFRange(location: match.location + prefix.utf16.count, length: text.utf16.count)
    switch p["selectionType"] as? String ?? "select" {
    case "before": range.length = 0
    case "after":
      range.location += range.length
      range.length = 0
    case "select": break
    default: throw Failure("invalid_selection", "unknown selectionType")
    }
    guard let val = AXValueCreate(.cfRange, &range) else {
      throw Failure("invalid_selection", "invalid range")
    }
    try set(el, kAXSelectedTextRangeAttribute, val)
  }
}

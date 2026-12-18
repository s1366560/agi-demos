// Independent TextEdit oracle and cleanup. Never address a frontmost app or send keys.
import AppKit
import ApplicationServices

private struct Failure: Error {
  let message: String
  init(_ message: String) { self.message = message }
}

private func attr(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
  var value: CFTypeRef?
  guard AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success else {
    return nil
  }
  return value
}

private func element(_ parent: AXUIElement, _ name: String) -> AXUIElement? {
  guard let value = attr(parent, name), CFGetTypeID(value) == AXUIElementGetTypeID() else {
    return nil
  }
  return (value as! AXUIElement)
}

private func descendants(_ parent: AXUIElement, depth: Int) -> [AXUIElement] {
  guard depth > 0, let items = attr(parent, kAXChildrenAttribute) as? [AXUIElement] else {
    return []
  }
  return items.prefix(100).flatMap { [$0] + descendants($0, depth: depth - 1) }
}

private func press(_ control: AXUIElement) throws {
  guard AXUIElementPerformAction(control, kAXPressAction as CFString) == .success else {
    throw Failure("TextEdit did not accept AXPress")
  }
}

private func matches(_ window: AXUIElement, file: URL) -> Bool {
  guard let uri = attr(window, kAXDocumentAttribute) as? String,
    let url = URL(string: uri), url.isFileURL
  else { return false }
  return url.resolvingSymlinksInPath().path == file.path
}

@main
@MainActor
private enum TextEditDocument {
  static let id = "com.apple.TextEdit"
  static let bundle = URL(fileURLWithPath: "/System/Applications/TextEdit.app")

  static func main() async {
    let result: [String: Any]
    do {
      result = try await run()
    } catch let error as Failure {
      result = ["error": error.message]
    } catch {
      result = ["error": "TextEdit operation failed"]
    }
    if let bytes = try? JSONSerialization.data(withJSONObject: result) {
      FileHandle.standardOutput.write(bytes)
    }
  }

  static func run() async throws -> [String: Any] {
    let args = CommandLine.arguments
    guard args.count >= 3, AXIsProcessTrusted() else {
      throw Failure("Accessibility must already be granted to the test runner")
    }
    let action = args[1]
    let file = URL(fileURLWithPath: args[2]).standardizedFileURL
    if action == "launch" {
      guard NSRunningApplication.runningApplications(withBundleIdentifier: id).isEmpty else {
        throw Failure("TextEdit is already running. No document was opened")
      }
      let config = NSWorkspace.OpenConfiguration()
      config.activates = false
      config.promptsUserIfNeeded = false
      config.addsToRecentItems = false
      config.createsNewApplicationInstance = true
      config.arguments = ["-ApplePersistenceIgnoreState", "YES"]
      let app = try await NSWorkspace.shared.open(
        [file], withApplicationAt: bundle, configuration: config)
      guard app.bundleIdentifier == id, let date = app.launchDate else {
        throw Failure("Cannot identify the new TextEdit process")
      }
      return ["pid": app.processIdentifier, "started": date.timeIntervalSince1970]
    }

    guard args.count == 5, let pid = Int32(args[3]), let started = Double(args[4]) else {
      throw Failure("Missing TextEdit process identity")
    }
    guard let app = NSRunningApplication(processIdentifier: pid), !app.isTerminated else {
      return ["gone": true]
    }
    guard app.bundleIdentifier == id, app.bundleURL?.path == bundle.path,
      app.launchDate?.timeIntervalSince1970 == started
    else { throw Failure("TextEdit process identity changed") }
    let root = AXUIElementCreateApplication(pid)
    AXUIElementSetMessagingTimeout(root, 1)
    guard let windows = attr(root, kAXWindowsAttribute) as? [AXUIElement] else {
      throw Failure("TextEdit windows not available")
    }
    if action == "status" { return ["empty": windows.isEmpty] }
    if action == "finish" {
      guard windows.isEmpty else { throw Failure("TextEdit still has windows") }
      guard app.terminate() else { throw Failure("TextEdit did not quit") }
      return ["closing": true]
    }
    guard windows.count == 1, let window = windows.first, matches(window, file: file) else {
      throw Failure("Expected one TextEdit window bound to the test document")
    }
    let areas = descendants(window, depth: 12).filter {
      attr($0, kAXRoleAttribute) as? String == kAXTextAreaRole
    }
    guard areas.count == 1, let area = areas.first,
      let text = attr(area, kAXValueAttribute) as? String,
      let title = attr(window, kAXTitleAttribute) as? String
    else { throw Failure("Expected one readable TextEdit text area") }
    guard let button = element(window, kAXCloseButtonAttribute),
      let edited = attr(button, kAXEditedAttribute) as? Bool
    else { throw Failure("Cannot verify the TextEdit close control") }
    switch action {
    case "read":
      return ["text": text, "title": title, "edited": edited]
    case "close":
      guard !edited, matches(window, file: file)
      else { throw Failure("Refusing to close a changed or unverified document") }
      try press(button)
    default:
      throw Failure("Unknown TextEdit fixture operation")
    }
    return ["text": text]
  }
}

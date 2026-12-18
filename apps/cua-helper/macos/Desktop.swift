import AppKit
import ApplicationServices
import ScreenCaptureKit

func capabilities() -> Object {
  let ax = AXIsProcessTrusted()
  let screen = CGPreflightScreenCaptureAccess()
  var methods = [
    "getCapabilities", "listApps", "findApps", "getApp", "getHeldInputs", "releaseHeldInputs",
  ]
  if ax {
    methods += [
      "listWindows", "getState", "listActions", "performAction", "invoke", "click", "setValue",
      "selectText",
      "typeText",
    ]
    if screen { methods.append("screenshot") }
  }
  var result: Object = [
    "protocol_version": version, "platform": "darwin", "methods": methods,
    "accessibility": ax, "screenRecording": screen, "captureAvailable": screen && ax,
    "keyboard": ax ? ["app", "window"] : [], "systemInput": false,
    "appLevelAccessibility": ax, "coordinateSpace": "screenshot",
    "responsibleProcess": [
      "name": ProcessInfo.processInfo.processName, "pid": getpid(),
      "parentPid": getppid(), "path": CommandLine.arguments[0],
    ] as Object,
  ]
  if !ax || !screen {
    result["recoveryGuidance"] =
      "Check Accessibility and Screen Recording for the launching app in Privacy & Security, then restart the helper."
  }
  return result
}

@MainActor
private func permissionAction(_ method: String, _ params: Object) throws -> Object {
  guard let permission = params["permission"] as? String,
    ["accessibility", "screen_recording"].contains(permission)
  else { throw Failure("invalid_permission", "unknown permission") }
  let ax = permission == "accessibility"
  if method == "openSettings" {
    let pane = ax ? "Privacy_Accessibility" : "Privacy_ScreenCapture"
    guard let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?" + pane),
      NSWorkspace.shared.open(url)
    else { throw Failure("open_failed", "cannot open privacy settings") }
    return ["opened": true]
  }
  if ax {
    let key = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
    _ = AXIsProcessTrustedWithOptions([key: true] as CFDictionary)
  } else {
    _ = CGRequestScreenCaptureAccess()
  }
  return capabilities()
}

@MainActor
final class Session {
  let generation = UUID().uuidString
  private var targets = [String: Target]()
  private var selectionOrder = [String]()

  func stop() {
    targets.removeAll()
    selectionOrder.removeAll()
  }

  private var running: [NSRunningApplication] {
    NSWorkspace.shared.runningApplications.filter {
      !$0.isTerminated && $0.activationPolicy == .regular && $0.bundleIdentifier != nil
    }
  }

  func dispatch(_ method: String, _ p: Object) async throws -> Any {
    if p["useSystemInput"] as? Bool == true {
      throw Failure("unsupported", "system input is unsupported")
    }
    switch method {
    case "getCapabilities": return capabilities()
    case "requestPermission", "openSettings": return try permissionAction(method, p)
    case "getActionSchema":
      throw Failure("unsupported", "this helper supports AXPress via invoke or click")
    case "getHeldInputs": return ["held": []]
    case "releaseHeldInputs": return ["released": 0]
    case "listApps", "list_apps", "findApps":
      let query = p["query"] as? String ?? ""
      let apps: [Object] = running.compactMap { app in
        guard let id = app.bundleIdentifier else { return nil }
        let name = app.localizedName ?? id
        guard
          query.isEmpty || id.localizedCaseInsensitiveContains(query)
            || name.localizedCaseInsensitiveContains(query)
        else { return nil }
        return [
          "id": id, "bundleId": id, "name": name, "pid": app.processIdentifier, "isRunning": true,
        ]
      }
      if method == "list_apps" { return ["apps": apps] }
      return apps
    case "getApp":
      guard let selector = p["selector"] as? String else {
        throw Failure("invalid_selector", "bundle ID required")
      }
      let matches = running.filter { $0.bundleIdentifier == selector }
      guard matches.count == 1, let app = matches.first else {
        throw Failure("app_unavailable", "use the exact bundle ID of one running application")
      }
      // A new QuickJS program selects the app again. Retire the oldest
      // handles without reusing identifiers or reviving revoked snapshots.
      var retired = selectionOrder.filter { targets[$0]?.app.isTerminated != false }
      selectionOrder.removeAll { retired.contains($0) }
      if selectionOrder.count >= 128 { retired.append(selectionOrder.removeFirst()) }
      for key in retired { targets.removeValue(forKey: key) }
      let handle = UUID().uuidString
      selectionOrder.append(handle)
      let directory =
        targets.values.first {
          !$0.app.isTerminated && $0.app.processIdentifier == app.processIdentifier
        }?.directory ?? WindowDirectory()
      targets[handle] = Target(app, directory: directory)
      return [
        "appHandle": handle, "appId": selector, "appName": app.localizedName ?? selector,
        "retiredAppHandles": retired,
      ] as Object
    default:
      guard let handle = p["appHandle"] as? String, let target = targets[handle],
        !target.app.isTerminated
      else { throw Failure("invalid_app_handle", "select the application again") }
      guard AXIsProcessTrusted() else {
        throw Failure("permission_required", "Accessibility permission required")
      }
      return try await target.dispatch(method, p)
    }
  }
}

// A screenshot never falls back to a display crop. Resolve exactly one same-process
// window by its AX frame, and fail closed for coincident or moving windows.
@MainActor
func capture(_ window: AXUIElement, windowID: String, frame: CGRect, app: NSRunningApplication)
  async throws -> (Object, PressMap?)
{
  guard CGPreflightScreenCaptureAccess() else {
    throw Failure("permission_required", "Screen Recording permission required")
  }
  guard frame.width >= 1, frame.height >= 1 else {
    throw Failure("invalid_window", "window bounds unavailable")
  }
  do {
    let content = try await SCShareableContent.excludingDesktopWindows(
      true, onScreenWindowsOnly: false)
    let matches = content.windows.filter {
      $0.owningApplication?.processID == app.processIdentifier && $0.windowLayer == 0
        && $0.frame.integral == frame.integral
    }
    guard matches.count == 1, let selected = matches.first, selected.isOnScreen, !app.isTerminated,
      uniquelyVisible(window, frame, app.processIdentifier)
    else {
      throw Failure("ambiguous_window", "need a unique visible window")
    }
    let filter = SCContentFilter(desktopIndependentWindow: selected)
    let config = SCStreamConfiguration()
    config.showsCursor = false
    config.ignoreShadowsSingleWindow = true
    let scale = min(1, 1024 / max(frame.width, frame.height))
    config.width = max(1, Int(frame.width * scale))
    config.height = max(1, Int(frame.height * scale))
    // Bind the actionable controls before capturing. A control introduced
    // after the screenshot must never become the target of a stale click.
    let map = PressMap(
      windowID, window, frame, CGSize(width: config.width, height: config.height),
      app.processIdentifier)
    let image = try await SCScreenshotManager.captureImage(
      contentFilter: filter, configuration: config)
    guard !app.isTerminated, uniquelyVisible(window, frame, app.processIdentifier) else {
      throw Failure("stale_window", "window changed during capture")
    }
    let bitmap = NSBitmapImageRep(cgImage: image)
    for quality in [0.82, 0.56, 0.32, 0.16] {
      if let jpeg = bitmap.representation(using: .jpeg, properties: [.compressionFactor: quality]),
        jpeg.count <= 45 * 1024
      {
        let result: Object = [
          "width": image.width, "height": image.height, "mimeType": "image/jpeg",
          "dataUrl": "data:image/jpeg;base64," + jpeg.base64EncodedString(),
        ]
        return (result, image.width == config.width && image.height == config.height ? map : nil)
      }
    }
    throw Failure("screenshot_too_large", "image exceeds the inline output limit")
  } catch let error as Failure { throw error } catch {
    throw Failure("capture_failed", "ScreenCaptureKit failed to capture this window")
  }
}

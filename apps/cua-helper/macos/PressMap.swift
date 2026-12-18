import AppKit
import ApplicationServices

// Resolve screenshot pixels to AXPress controls inside one window. Never inject
// global input, even if the target is obscured or an app changes focus.
struct PressMap {
  let windowID: String
  let frame: CGRect
  let pixels: CGSize
  let pid: pid_t
  private let created = ContinuousClock.now
  private let controls: [Control]?

  private struct Control {
    let element: AXUIElement
    let rect: CGRect
    let labels: [String?]
  }

  init(_ id: String, _ win: AXUIElement, _ frame: CGRect, _ pixels: CGSize, _ pid: pid_t) {
    self.windowID = id
    self.frame = frame
    self.pixels = pixels
    self.pid = pid
    self.controls = Self.collect(win, pid)
  }

  private static func collect(_ win: AXUIElement, _ pid: pid_t) -> [Control]? {
    var controls = [Control]()
    var remaining = 500
    func walk(_ el: AXUIElement, _ depth: Int) -> Bool {
      guard remaining > 0, depth <= 30, belongs(el, pid) else { return false }
      remaining -= 1
      if secure(el) { return true }
      if actions(el).contains(kAXPressAction), let rect = bounds(el) {
        let labels = [
          kAXRoleAttribute, kAXTitleAttribute, kAXDescriptionAttribute, kAXIdentifierAttribute,
        ]
        .map { attribute(el, $0) as? String }
        controls.append(Control(element: el, rect: rect, labels: labels))
      }
      var count = 0
      let key = kAXChildrenAttribute as CFString
      let status = AXUIElementGetAttributeValueCount(el, key, &count)
      if status == .attributeUnsupported || status == .noValue { return true }
      guard status == .success, count <= remaining else { return false }
      if count == 0 { return true }
      var children: CFArray?
      guard AXUIElementCopyAttributeValues(el, key, 0, count, &children) == .success,
        let list = children as? [AXUIElement], list.count == count
      else { return false }
      return list.allSatisfy { walk($0, depth + 1) }
    }
    return walk(win, 0) ? controls : nil
  }

  func resolve(_ win: AXUIElement, _ p: Object) throws -> AXUIElement {
    guard uniquelyVisible(win, frame, pid), created.duration(to: .now) < .seconds(30) else {
      throw Failure("stale_window", "capture a fresh screenshot")
    }
    guard var x = p["x"] as? Double, var y = p["y"] as? Double else {
      throw Failure("invalid_point", "coordinates required")
    }
    if p["relative"] as? Bool == true {
      x = x * (pixels.width - 1) / 999
      y = y * (pixels.height - 1) / 999
    }
    guard x >= 0, x < pixels.width, y >= 0, y < pixels.height else {
      throw Failure("out_of_bounds", "point outside screenshot")
    }
    let point = CGPoint(
      x: frame.minX + x * frame.width / pixels.width,
      y: frame.minY + y * frame.height / pixels.height)
    func hit(_ list: [Control]?) throws -> Control {
      guard let hits = list?.filter({ $0.rect.contains(point) }), hits.count == 1,
        let control = hits.first
      else {
        throw Failure("ambiguous_hit", "use an element ID, expected exactly one AXPress control")
      }
      return control
    }
    let old = try hit(controls)
    let live = try hit(Self.collect(win, pid))
    guard CFEqual(live.element, old.element), live.rect == old.rect, live.labels == old.labels,
      bounds(win) == frame
    else {
      throw Failure("stale_window", "the control moved or changed")
    }
    return live.element
  }
}

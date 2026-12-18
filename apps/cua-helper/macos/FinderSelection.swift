import AppKit
import ApplicationServices
import CryptoKit

// Bind a Finder list item to its row and file URL without retaining its path.
// AX rows may be reused after sorting, navigation or a directory refresh.
struct FinderSelection {
  private let row: AXUIElement
  private let outline: AXUIElement
  private let file: SHA256.Digest

  init?(_ field: AXUIElement, pid: pid_t) {
    guard attribute(field, kAXRoleAttribute) as? String == kAXTextFieldRole,
      let url = attribute(field, kAXURLAttribute) as? URL, url.isFileURL,
      let cell = element(field, kAXParentAttribute), belongs(cell, pid),
      attribute(cell, kAXRoleAttribute) as? String == kAXCellRole,
      let row = element(cell, kAXParentAttribute), belongs(row, pid),
      attribute(row, kAXRoleAttribute) as? String == kAXRowRole,
      let outline = element(row, kAXParentAttribute), belongs(outline, pid),
      attribute(outline, kAXRoleAttribute) as? String == kAXOutlineRole
    else { return nil }
    var editable = DarwinBoolean(false)
    guard
      AXUIElementIsAttributeSettable(outline, kAXSelectedRowsAttribute as CFString, &editable)
        == .success,
      editable.boolValue
    else { return nil }
    self.row = row
    self.outline = outline
    file = SHA256.hash(data: Data(url.absoluteString.utf8))
  }

  var selected: Bool { attribute(row, kAXSelectedAttribute) as? Bool == true }

  private func matches(_ field: AXUIElement, window: AXUIElement, pid: pid_t) -> Bool {
    guard belongs(field, pid), let current = FinderSelection(field, pid: pid),
      let owner = element(outline, kAXWindowAttribute)
    else { return false }
    return current.file == file && CFEqual(row, current.row) && CFEqual(outline, current.outline)
      && CFEqual(owner, window)
  }
  func select(_ field: AXUIElement, window: AXUIElement, pid: pid_t) throws {
    guard matches(field, window: window, pid: pid)
    else { throw Failure("stale_element", "Finder item changed. Read getElements() again") }
    guard
      AXUIElementSetAttributeValue(outline, kAXSelectedRowsAttribute as CFString, [row] as CFArray)
        == .success,
      let selection = attribute(outline, kAXSelectedRowsAttribute) as? [AXUIElement],
      selection.count == 1, CFEqual(selection[0], row), selected,
      matches(field, window: window, pid: pid)
    else {
      throw Failure("ax_write_failed", "could not confirm Finder selection. Recheck its state")
    }
  }
}

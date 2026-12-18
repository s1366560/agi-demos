// Native oracle for the disposable Finder test. No Finder Apple events, global
// input, screenshots, or model calls. Keep this process separate from the plugin.
import { execFileSync, spawn } from 'node:child_process';
import { lstatSync, mkdtempSync, readdirSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, isAbsolute, join, sep } from 'node:path';
import { createInterface } from 'node:readline';
import { terminateChildProcess } from '../lib/env.mjs';

const oracle = String.raw`
import AppKit
import ApplicationServices

// Parent death closes stdin. Let the read loop reach its scoped cleanup even
// if stdout disappears while we are sending the ready or selection response.
signal(SIGPIPE, SIG_IGN)
func send(_ message: [String: Any]) {
  var data = try! JSONSerialization.data(withJSONObject: message)
  data.append(10)
  try? FileHandle.standardOutput.write(contentsOf: data)
}

func fail(_ reason: String) -> Never {
  send(["error": reason])
  exit(1)
}

func attr(_ item: AXUIElement, _ key: String) -> CFTypeRef? {
  var value: CFTypeRef?
  guard AXUIElementCopyAttributeValue(item, key as CFString, &value) == .success else { return nil }
  return value
}

func child(_ el: AXUIElement, _ key: String) -> AXUIElement? {
  guard let obj = attr(el, key), CFGetTypeID(obj) == AXUIElementGetTypeID() else { return nil }
  return (obj as! AXUIElement)
}

func children(_ el: AXUIElement, _ role: String) -> [AXUIElement] {
  let list = attr(el, kAXChildrenAttribute) as? [AXUIElement] ?? []
  return list.filter { attr($0, kAXRoleAttribute) as? String == role }
}

func pump() { RunLoop.current.run(until: Date().addingTimeInterval(0.1)) }

let folder = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
let expected = Set(CommandLine.arguments.dropFirst(2))
guard AXIsProcessTrusted() else { fail("Accessibility is not already granted") }
guard NSWindow.userTabbingPreference != .always else { fail("Finder needs a separate window") }
let running = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.finder")
guard running.count == 1, let finder = running.first, let url = finder.bundleURL else {
  fail("Expected one running Finder")
}
let app = AXUIElementCreateApplication(finder.processIdentifier)
AXUIElementSetMessagingTimeout(app, 0.5)

// Snapshot only opaque handles. Do not request titles, paths or children of
// existing windows. Never retarget to the frontmost or focused window.
func windows() -> [AXUIElement]? { attr(app, kAXWindowsAttribute) as? [AXUIElement] }
guard let before = windows() else { fail("Cannot identify existing Finder handles") }
// Finder sometimes publishes a new window via AX notifications before its
// window list updates. Subscribe before the Launch Services request.
var observer: AXObserver?
var notified = [AXUIElement]()
let installed = AXObserverCreate(finder.processIdentifier, { _, item, _, _ in
  notified.append(item)
}, &observer)
guard installed == .success, let events = observer else { fail("Cannot watch Finder window creation") }
let source = AXObserverGetRunLoopSource(events)
CFRunLoopAddSource(CFRunLoopGetCurrent(), source, .defaultMode)
for kind in [kAXWindowCreatedNotification, kAXTitleChangedNotification] {
  guard AXObserverAddNotification(events, app, kind as CFString, nil) == .success
  else { fail("Cannot watch Finder fixture events") }
}
let config = NSWorkspace.OpenConfiguration()
config.activates = false
config.addsToRecentItems = false
config.promptsUserIfNeeded = false
NSWorkspace.shared.open([folder], withApplicationAt: url, configuration: config) { running, error in
  if error != nil || running?.processIdentifier != finder.processIdentifier {
    fail("Finder rejected the test folder")
  }
}

func matches(_ window: AXUIElement) -> Bool {
  attr(window, kAXTitleAttribute) as? String == folder.lastPathComponent
    && children(window, kAXTabGroupRole).isEmpty
}

func opened() -> AXUIElement? {
  defer { CFRunLoopRemoveSource(CFRunLoopGetCurrent(), source, .defaultMode) }
  for _ in 0..<100 {
    pump()
    var available = [AXUIElement]()
    for item in notified + (windows() ?? []) {
      if !before.contains(where: { CFEqual($0, item) }),
        !available.contains(where: { CFEqual($0, item) })
      {
        available.append(item)
      }
    }
    let fresh = available.filter { attr($0, kAXRoleAttribute) as? String == kAXWindowRole && matches($0) }
    if fresh.count == 1 { return fresh.first }
  }
  return nil
}
guard let win = opened() else { fail("No independent Finder fixture window appeared") }

func closeFixture() -> Bool {
  if let current = windows(), !current.contains(where: { CFEqual($0, win) }) { return true }
  guard matches(win), let button = child(win, kAXCloseButtonAttribute),
    let owner = child(button, kAXWindowAttribute), CFEqual(win, owner),
    AXUIElementPerformAction(button, kAXPressAction as CFString) == .success
  else { return false }
  for _ in 0..<30 {
    pump()
    if let current = windows(), !current.contains(where: { CFEqual($0, win) }) { return true }
  }
  return false
}

// The outer scroll area is Finder's sidebar. Traverse only the nested file
// pane, require a list view and verify every row's URL against the fixture.
func selection() -> String? {
  guard matches(win) else { return nil }
  var path = [win]
  for role in [kAXSplitGroupRole, kAXSplitGroupRole, kAXScrollAreaRole, kAXOutlineRole] {
    path = path.flatMap { children($0, role) }
  }
  guard path.count == 1, let list = path.first,
    let selected = attr(list, kAXSelectedRowsAttribute) as? [AXUIElement]
  else { return nil }
  let rows = children(list, kAXRowRole)
  guard rows.count == expected.count else { return nil }
  var seen = Set<String>()
  var answer = ""
  for row in rows {
    let fields = children(row, kAXCellRole).flatMap { children($0, kAXTextFieldRole) }
    guard fields.count == 1, let field = fields.first,
      let name = attr(field, kAXFilenameAttribute) as? String, expected.contains(name),
      let file = attr(field, kAXURLAttribute) as? URL, file.isFileURL,
      let owner = child(field, kAXWindowAttribute), CFEqual(win, owner)
    else { return nil }
    let actual = file.standardizedFileURL.path
    let wanted = folder.appendingPathComponent(name).standardizedFileURL.path
    guard actual == wanted || "/private" + actual == wanted else { return nil }
    seen.insert(name)
    if selected.count == 1 && CFEqual(selected[0], row) { answer = name }
  }
  return seen == expected && matches(win) ? answer : nil
}

func run() {
  for _ in 0..<50 {
    pump()
    if selection() != nil {
      send(["ready": true])
      while let command = readLine(), command == "selected" {
        guard let name = selection() else {
          send(["error": "Finder test window changed"])
          return
        }
        send(["selected": name])
      }
      return
    }
  }
  send(["error": "Expected an isolated Finder list view with exactly the supplied test files"])
}
run()
send(["closed": closeFixture()])
`;

async function bounded(operation, timeoutMs, label) {
  let timer;
  try {
    const timeout = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error(`Finder ${label} timed out`)), timeoutMs);
    });
    return await Promise.race([operation, timeout]);
  } finally {
    clearTimeout(timer);
  }
}

export async function openFinder(t, folder) {
  if (process.platform !== 'darwin' || !isAbsolute(folder)) {
    throw new Error('Finder requires an absolute macOS fixture directory');
  }
  const path = realpathSync(folder);
  const roots = [tmpdir(), '/tmp'].map((entry) => realpathSync(entry) + sep);
  const stat = lstatSync(folder);
  if (!roots.some((root) => path.startsWith(root)) || !stat.isDirectory() || stat.uid !== process.getuid()) {
    throw new Error('Expected an owned private temporary directory');
  }
  const entries = readdirSync(path, { withFileTypes: true });
  if (entries.length < 2 || !entries.every((e) => e.isFile() && /^CUA-[^/\r\n]+\.txt$/.test(e.name))) {
    throw new Error('Finder accepts only the disposable CUA test files');
  }
  const work = mkdtempSync(join(tmpdir(), 'cua-finder-oracle-'));
  const bin = join(work, 'oracle');
  let proc;
  let exited;
  let closed;
  let ready = false;
  t.after(async () => {
    try {
      if (!proc) return;
      // EOF first so Swift can close only the original AX window. Never send
      // process signals to Finder or fall back to a global close shortcut.
      proc.stdin.end();
      try {
        await bounded(exited, 15_000, 'oracle shutdown');
      } catch (error) {
        await terminateChildProcess(proc);
        throw error;
      }
      if (closed === false || (ready && !closed)) {
        throw new Error('Could not verify closure of the Finder test window');
      }
    } finally {
      rmSync(work, { recursive: true, force: true });
    }
  });
  execFileSync('swiftc', ['-warnings-as-errors', '-o', bin, '-'], { input: oracle, timeout: 60_000 });
  proc = spawn(bin, [path, ...entries.map((entry) => entry.name)], {
    stdio: ['pipe', 'pipe', 'ignore'],
    env: { PATH: '/usr/bin:/bin', HOME: work, TMPDIR: tmpdir() },
  });
  exited = new Promise((resolve) => proc.once('close', resolve));
  let failure;
  proc.once('error', (error) => {
    failure = error;
  });
  proc.stdin.on('error', (error) => {
    failure = error;
  });
  const output = createInterface({ input: proc.stdout });
  output.on('line', (line) => {
    if (line.startsWith('{"closed":')) closed = JSON.parse(line).closed;
  });
  const lines = output[Symbol.asyncIterator]();
  const receive = async (timeoutMs) => {
    const line = await bounded(lines.next(), timeoutMs, 'oracle response');
    if (line.done) throw failure || new Error('Finder oracle exited before replying');
    const reply = JSON.parse(line.value);
    if (reply.error) throw new Error(reply.error);
    return reply;
  };
  ready = (await receive(25_000)).ready;
  if (!ready) throw new Error('Finder test window did not initialize');
  return {
    title: basename(path),
    async selected() {
      if (failure || !proc.stdin.writable) throw failure || new Error('Finder oracle is no longer running');
      proc.stdin.write('selected\n');
      return (await receive(6_000)).selected || null;
    },
  };
}

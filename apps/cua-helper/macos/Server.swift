// Private, length-framed stdio only. No listener, global input, clipboard or file API.
import AppKit
import CryptoKit

typealias Object = [String: Any]
let version = "AgiStackComputerUseIPC-3"
private let frameLimit = 8 * 1024 * 1024

struct Failure: Error {
  let kind: String
  let detail: String
  init(_ kind: String, _ detail: String) {
    self.kind = kind
    self.detail = detail
  }
}

private func readExactly(_ count: Int) throws -> Data {
  var data = Data()
  while data.count < count {
    guard let bytes = try FileHandle.standardInput.read(upToCount: count - data.count),
      !bytes.isEmpty
    else { throw Failure("eof", "closed") }
    data.append(bytes)
  }
  return data
}

private func nextRequest() throws -> Object {
  let length = try readExactly(4).withUnsafeBytes {
    Int(UInt32(littleEndian: $0.loadUnaligned(as: UInt32.self)))
  }
  guard (1...frameLimit).contains(length),
    let object = try JSONSerialization.jsonObject(with: readExactly(length)) as? Object,
    object["jsonrpc"] as? String == "2.0"
  else { throw Failure("invalid_frame", "invalid request") }
  return object
}

private func send(_ envelope: Object) throws {
  let data = try JSONSerialization.data(withJSONObject: envelope)
  guard data.count <= frameLimit else { throw Failure("invalid_frame", "oversize") }
  let output = FileHandle.standardOutput
  try withUnsafeBytes(of: UInt32(data.count).littleEndian) { try output.write(contentsOf: $0) }
  try output.write(contentsOf: data)
}

private func handshake(_ p: Object) throws -> Object {
  guard p["client_api_version"] as? String == version,
    let secret = p["secret"] as? String, secret.utf8.count == 64,
    let nonce = p["nonce"] as? String, nonce.utf8.count == 64
  else { throw Failure("incompatible_client_version", "incompatible client") }
  let proof = HMAC<SHA256>.authenticationCode(
    for: Data(nonce.utf8), using: SymmetricKey(data: Data(secret.utf8)))
  return [
    "server_api_version": version, "nonce": nonce,
    "proof": proof.map { String(format: "%02x", $0) }.joined(),
  ]
}

@main
@MainActor
struct Server {
  static func main() async throws {
    guard CommandLine.arguments.dropFirst() == ["--stdio"] else { return }
    // Initialize the WindowServer connection before any AX or ScreenCaptureKit call.
    NSApplication.shared.setActivationPolicy(.prohibited)
    var sessions = [String: Session]()
    var ready = false
    // Reading off the main thread lets AppKit refresh the running-app registry.
    while let request = try? await Task.detached(operation: { try nextRequest() }).value,
      let id = request["id"] as? NSNumber,
      let method = request["method"] as? String, let p = request["params"] as? Object
    {
      var reply: Object = ["jsonrpc": "2.0", "id": id]
      do {
        if !ready {
          guard method == "initialize" else { return }
          reply["result"] = try handshake(p)
          ready = true
        } else if method == "capabilities" {
          reply["result"] = capabilities()
        } else if let sid = p["session_id"] as? String, !sid.isEmpty {
          if method == "begin_session" {
            guard sessions.count < 256, sessions[sid] == nil,
              p["input_mode"] as? String == "background"
            else {
              throw Failure("invalid_session", "only new background sessions are supported")
            }
            let session = Session()
            sessions[sid] = session
            reply["result"] = ["input_mode": "background", "input_generation": session.generation]
          } else {
            guard let session = sessions[sid],
              p["input_generation"] as? String == session.generation,
              p["input_mode"] as? String == "background"
            else {
              throw Failure("invalid_session", "missing or retired session")
            }
            if method == "end_session" || method == "stop_session" {
              session.stop()
              if method == "end_session" { sessions.removeValue(forKey: sid) }
              reply["result"] = ["stopped": true]
            } else {
              reply["result"] = try await session.dispatch(method, p)
            }
          }
        } else {
          throw Failure("invalid_session", "session required")
        }
      } catch let error as Failure {
        reply["error"] = [
          "code": -32000, "message": error.detail,
          "data": ["kind": error.kind, "server_api_version": version],
        ]
      }
      try send(reply)
    }
  }
}

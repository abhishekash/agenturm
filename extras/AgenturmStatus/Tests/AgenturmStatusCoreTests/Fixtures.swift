import Foundation
@testable import AgenturmStatusCore

let testToken = String(repeating: "0123456789abcdef", count: 4)
let testIdentity = String(repeating: "a", count: 32)
let testIncarnation = String(repeating: "b", count: 32)
let testBinding = testIdentity + ":" + testIncarnation

func makeScratchDirectory() throws -> URL {
    let url = FileManager.default.temporaryDirectory
        .appendingPathComponent("agenturm-status-tests-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: false)
    try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: url.path)
    return url
}

func writeTokenFile(in directory: URL, contents: String = testToken, mode: mode_t = 0o600) throws -> String {
    let path = directory.appendingPathComponent("read-token").path
    try Data(contents.utf8).write(to: URL(fileURLWithPath: path), options: .atomic)
    guard chmod(path, mode) == 0 else {
        throw NSError(domain: "test-token", code: 1)
    }
    return path
}

func healthBody(binding: String = testBinding, status: String = "ok", readOnly: Bool = true) -> String {
    "{\"status\":\"\(status)\",\"read_only\":\(readOnly),\"version\":\"fixture\",\"format\":\"agenturm.http-history/1\",\"history_identity\":\"\(binding)\"}"
}

func sessionsBody(
    binding: String = testBinding,
    sessions: String = "[]"
) -> String {
    "{\"format\":\"agenturm.http-history/1\",\"history_identity\":\"\(binding)\",\"snapshot_id\":\"7\",\"sessions\":\(sessions),\"next_cursor\":null}"
}

func sessionRowsFixture() -> String {
    "[{\"harness_id\":\"harness.fixture\",\"session_id\":\"PRIVATE_SESSION_SENTINEL\",\"observed_at_unix_ns\":\"9000000000\",\"snapshot_id\":\"7\",\"private_prompt\":\"PRIVATE_PROMPT_SENTINEL\",\"lifecycle\":null,\"worker_lifecycles\":[],\"worker_lifecycles_truncated\":false,\"parent_session_id\":null,\"relationship_kind\":null}]"
}

func attentionReply(
    binding: String = testBinding,
    pending: String = "[]",
    truncated: Bool = false,
    receiverTimeUnixNs: String = "10000000000"
) -> String {
    "{\"version\":1,\"history_identity\":\"\(binding)\",\"result\":{\"Ok\":{\"type\":\"native_attention\",\"value\":{\"snapshot_id\":7,\"pending\":\(pending),\"truncated\":\(truncated),\"receiver_time_unix_ns\":\(receiverTimeUnixNs)}}}}"
}

func attentionPendingFixture(approvals: Int = 1, inputs: Int = 1) -> String {
    var rows: [String] = []
    for index in 0..<approvals {
        rows.append("{\"scope\":{\"source_id\":\"harness.fixture\",\"session_id\":\"PRIVATE_SESSION_SENTINEL\",\"turn_id\":\"PRIVATE_TURN_SENTINEL\",\"worker_id\":null},\"event_id\":\"native-attention:\(String(repeating: "c", count: 64))\",\"kind\":\"approval_requested\",\"receipt_time_unix_ns\":\(9_999_999_900 + index)}")
    }
    for index in 0..<inputs {
        rows.append("{\"scope\":{\"source_id\":\"harness.fixture\",\"session_id\":\"PRIVATE_SESSION_SENTINEL\",\"turn_id\":\"PRIVATE_TURN_SENTINEL\",\"worker_id\":null},\"event_id\":\"native-attention:\(String(repeating: "d", count: 64))\",\"kind\":\"reply_requested\",\"receipt_time_unix_ns\":\(9_999_999_950 + index)}")
    }
    return "[" + rows.joined(separator: ",") + "]"
}

func attentionFailureReply(code: String, binding: String = testBinding) -> String {
    "{\"version\":1,\"history_identity\":\"\(binding)\",\"result\":{\"Err\":{\"code\":\"\(code)\"}}}"
}

func waitUntil(timeout: TimeInterval = 2.0, _ condition: () -> Bool) -> Bool {
    let deadline = Date().addingTimeInterval(timeout)
    while Date() < deadline {
        if condition() { return true }
        usleep(10_000)
    }
    return condition()
}

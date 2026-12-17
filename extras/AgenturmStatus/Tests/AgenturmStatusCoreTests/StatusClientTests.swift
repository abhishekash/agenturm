import Foundation
import Darwin
import XCTest
@testable import AgenturmStatusCore

final class StatusClientTests: XCTestCase {
    private func client(for endpoint: FakeHTTPEndpoint, tokenPath: String, timeout: TimeInterval = 5) throws -> StatusClient {
        let configuration = try StatusConfiguration(endpoint: endpoint.url, tokenFile: tokenPath)
        return StatusClient(configuration: configuration, timeout: timeout)
    }

    func testValidStateUsesOnlyDocumentedMetadataEndpointsAndLeaksNoPrivateFields() throws {
        let directory = try makeScratchDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let tokenPath = try writeTokenFile(in: directory)

        let endpoint = try FakeHTTPEndpoint { request in
            switch (request.method, request.target) {
            case ("GET", "/api/health"):
                return .json(status: "200 OK", body: healthBody())
            case ("GET", "/api/sessions?limit=1"):
                return .json(status: "200 OK", body: sessionsBody(sessions: sessionRowsFixture()))
            case ("POST", "/v1/history/read"):
                return .json(
                    status: "200 OK",
                    body: attentionReply(pending: attentionPendingFixture(approvals: 1, inputs: 1))
                )
            default:
                return .json(status: "404 Not Found", body: "{\"error\":\"unexpected\"}")
            }
        }
        defer { endpoint.stop() }

        let client = try client(for: endpoint, tokenPath: tokenPath)
        let state = client.fetch()
        guard case .ready(let summary) = state else {
            return XCTFail("expected ready state, got \(state)")
        }
        XCTAssertTrue(summary.hasSessions)
        XCTAssertEqual(summary.observedSessionRows, 1)
        XCTAssertEqual(summary.approvalRequests, 1)
        XCTAssertEqual(summary.inputRequests, 1)
        XCTAssertEqual(summary.attentionTotal, 2)
        XCTAssertFalse(summary.attentionTruncated)
        XCTAssertEqual(summary.latestActivityAgeSeconds, 1)
        XCTAssertEqual(summary.freshness, .secondsOld(1))
        XCTAssertFalse(summary.isEmpty)

        let requests = endpoint.recorded()
        XCTAssertEqual(requests.count, 3)
        XCTAssertEqual(requests[0].method, "GET")
        XCTAssertEqual(requests[0].target, "/api/health")
        XCTAssertEqual(requests[1].method, "GET")
        XCTAssertEqual(requests[1].target, "/api/sessions?limit=1")
        XCTAssertEqual(requests[2].method, "POST")
        XCTAssertEqual(requests[2].target, "/v1/history/read")
        for request in requests {
            XCTAssertEqual(request.headers["host"], "127.0.0.1:\(endpoint.endpoint.port)")
            XCTAssertEqual(request.headers["authorization"], "Bearer \(testToken)")
            XCTAssertEqual(request.headers["connection"], "close")
        }
        XCTAssertNil(requests[0].headers["x-agenturm-history-binding"])
        XCTAssertEqual(requests[1].headers["x-agenturm-history-binding"], testBinding)
        XCTAssertEqual(requests[2].headers["x-agenturm-history-binding"], testBinding)
        XCTAssertEqual(requests[2].headers["content-type"], "application/json")

        let frame = try XCTUnwrap(try JSONSerialization.jsonObject(with: requests[2].body) as? [String: Any])
        XCTAssertEqual(frame["version"] as? Int, 1)
        XCTAssertEqual(frame["history_identity"] as? String, testBinding)
        let read = try XCTUnwrap(frame["request"] as? [String: Any])
        XCTAssertEqual(read["op"] as? String, "native_attention")
        let query = try XCTUnwrap(read["query"] as? [String: Any])
        XCTAssertTrue(query["source_id"] is NSNull)
        XCTAssertTrue(query["session_id"] is NSNull)
        XCTAssertTrue(query["snapshot_id"] is NSNull)
        XCTAssertEqual(query["limit"] as? Int, 64)
        XCTAssertEqual(query["include_receiver_clock"] as? Bool, true)
        XCTAssertNil(read["prompt"])

        let visible = [
            state.displayTitle,
            state.detailText ?? "",
            state.accessibilityLabel,
            StatusFormatter.summaryLines(summary).joined(separator: "\n"),
            String(describing: state),
        ].joined(separator: "\n")
        for sentinel in [
            "PRIVATE_SESSION_SENTINEL",
            "PRIVATE_PROMPT_SENTINEL",
            "PRIVATE_TURN_SENTINEL",
            testToken,
            testBinding,
        ] {
            XCTAssertFalse(visible.contains(sentinel), "leaked \(sentinel): \(visible)")
        }
    }

    func testEmptySuccessfulStateIsDistinctFromReady() throws {
        let directory = try makeScratchDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let tokenPath = try writeTokenFile(in: directory)
        let endpoint = try FakeHTTPEndpoint { request in
            switch (request.method, request.target) {
            case ("GET", "/api/health"):
                return .json(status: "200 OK", body: healthBody())
            case ("GET", "/api/sessions?limit=1"):
                return .json(status: "200 OK", body: sessionsBody(sessions: "[]"))
            case ("POST", "/v1/history/read"):
                return .json(status: "200 OK", body: attentionReply(pending: "[]"))
            default:
                return .json(status: "404 Not Found", body: "{\"error\":\"unexpected\"}")
            }
        }
        defer { endpoint.stop() }

        let state = try client(for: endpoint, tokenPath: tokenPath).fetch()
        guard case .empty(let summary) = state else {
            return XCTFail("expected empty state, got \(state)")
        }
        XCTAssertTrue(summary.isEmpty)
        XCTAssertEqual(summary.freshness, .noSessions)
        XCTAssertEqual(state.displayTitle, "Connected · empty")
        XCTAssertNotEqual(state, .ready(summary))
        XCTAssertEqual(endpoint.recorded().count, 3)
    }

    func testDenied401AtEachStageAndEnvelopeUnauthorizedAreDistinct() throws {
        let directory = try makeScratchDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let tokenPath = try writeTokenFile(in: directory)

        let stages: [(String, (FakeHTTPEndpoint.Request) -> FakeHTTPEndpoint.Response)] = [
            ("health", { _ in .json(status: "401 Unauthorized", body: "{\"error\":\"401 Unauthorized\"}") }),
            ("sessions", { request in
                request.target == "/api/health"
                    ? .json(status: "200 OK", body: healthBody())
                    : .json(status: "401 Unauthorized", body: "{\"error\":\"401 Unauthorized\"}")
            }),
            ("attention", { request in
                switch request.target {
                case "/api/health": return .json(status: "200 OK", body: healthBody())
                case "/api/sessions?limit=1": return .json(status: "200 OK", body: sessionsBody())
                default: return .json(status: "401 Unauthorized", body: "{\"error\":\"401 Unauthorized\"}")
                }
            }),
            ("envelope", { request in
                switch request.target {
                case "/api/health": return .json(status: "200 OK", body: healthBody())
                case "/api/sessions?limit=1": return .json(status: "200 OK", body: sessionsBody())
                default: return .json(status: "200 OK", body: attentionFailureReply(code: "unauthorized"))
                }
            }),
        ]
        for (name, handler) in stages {
            let endpoint = try FakeHTTPEndpoint(handler: handler)
            let state = try client(for: endpoint, tokenPath: tokenPath).fetch()
            XCTAssertEqual(state, .denied, "stage \(name)")
            endpoint.stop()
        }
    }

    func testStaleOrMissingBinding409And428AndReplacedEnvelopeAreDistinct() throws {
        let directory = try makeScratchDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let tokenPath = try writeTokenFile(in: directory)

        let stages: [(String, (FakeHTTPEndpoint.Request) -> FakeHTTPEndpoint.Response)] = [
            ("sessions-409", { request in
                request.target == "/api/health"
                    ? .json(status: "200 OK", body: healthBody())
                    : .json(status: "409 Conflict", body: "{\"error\":\"409 Conflict\"}")
            }),
            ("sessions-428", { request in
                request.target == "/api/health"
                    ? .json(status: "200 OK", body: healthBody())
                    : .json(status: "428 Precondition Required", body: "{\"error\":\"428 Precondition Required\"}")
            }),
            ("attention-409", { request in
                switch request.target {
                case "/api/health": return .json(status: "200 OK", body: healthBody())
                case "/api/sessions?limit=1": return .json(status: "200 OK", body: sessionsBody())
                default: return .json(status: "409 Conflict", body: "{\"error\":\"409 Conflict\"}")
                }
            }),
            ("sessions-binding-changed", { request in
                request.target == "/api/health"
                    ? .json(status: "200 OK", body: healthBody())
                    : .json(status: "200 OK", body: sessionsBody(binding: String(repeating: "c", count: 32)))
            }),
            ("reply-binding-changed", { request in
                switch request.target {
                case "/api/health": return .json(status: "200 OK", body: healthBody())
                case "/api/sessions?limit=1": return .json(status: "200 OK", body: sessionsBody())
                default: return .json(status: "200 OK", body: attentionReply(binding: String(repeating: "c", count: 32)))
                }
            }),
            ("envelope-snapshot-replaced", { request in
                switch request.target {
                case "/api/health": return .json(status: "200 OK", body: healthBody())
                case "/api/sessions?limit=1": return .json(status: "200 OK", body: sessionsBody())
                default: return .json(status: "200 OK", body: attentionFailureReply(code: "snapshot_replaced"))
                }
            }),
            ("envelope-history-replaced", { request in
                switch request.target {
                case "/api/health": return .json(status: "200 OK", body: healthBody())
                case "/api/sessions?limit=1": return .json(status: "200 OK", body: sessionsBody())
                default: return .json(status: "200 OK", body: attentionFailureReply(code: "history_replaced"))
                }
            }),
        ]
        for (name, handler) in stages {
            let endpoint = try FakeHTTPEndpoint(handler: handler)
            let state = try client(for: endpoint, tokenPath: tokenPath).fetch()
            XCTAssertEqual(state, .staleBinding, "stage \(name)")
            endpoint.stop()
        }
    }

    func testUnavailable503AtEachStageAndEnvelopeUnavailableAreDistinct() throws {
        let directory = try makeScratchDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let tokenPath = try writeTokenFile(in: directory)

        let stages: [(String, (FakeHTTPEndpoint.Request) -> FakeHTTPEndpoint.Response)] = [
            ("health", { _ in .json(status: "503 Service Unavailable", body: "{\"error\":\"503 Service Unavailable\"}") }),
            ("sessions", { request in
                request.target == "/api/health"
                    ? .json(status: "200 OK", body: healthBody())
                    : .json(status: "503 Service Unavailable", body: "{\"error\":\"503 Service Unavailable\"}")
            }),
            ("attention", { request in
                switch request.target {
                case "/api/health": return .json(status: "200 OK", body: healthBody())
                case "/api/sessions?limit=1": return .json(status: "200 OK", body: sessionsBody())
                default: return .json(status: "503 Service Unavailable", body: "{\"error\":\"503 Service Unavailable\"}")
                }
            }),
            ("envelope", { request in
                switch request.target {
                case "/api/health": return .json(status: "200 OK", body: healthBody())
                case "/api/sessions?limit=1": return .json(status: "200 OK", body: sessionsBody())
                default: return .json(status: "200 OK", body: attentionFailureReply(code: "unavailable"))
                }
            }),
        ]
        for (name, handler) in stages {
            let endpoint = try FakeHTTPEndpoint(handler: handler)
            let state = try client(for: endpoint, tokenPath: tokenPath).fetch()
            XCTAssertEqual(state, .unavailable, "stage \(name)")
            endpoint.stop()
        }
    }

    func testDisconnectedAndMalformedResponsesStayDistinct() throws {
        let directory = try makeScratchDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let tokenPath = try writeTokenFile(in: directory)

        // Reserve a loopback port, then close it so connection is refused.
        let listener = socket(AF_INET, SOCK_STREAM, 0)
        XCTAssertGreaterThanOrEqual(listener, 0)
        var address = sockaddr_in()
        #if os(macOS)
        address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        #endif
        address.sin_family = sa_family_t(AF_INET)
        address.sin_port = 0
        address.sin_addr = in_addr(s_addr: inet_addr("127.0.0.1"))
        let bound = withUnsafePointer(to: &address) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(listener, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        XCTAssertEqual(bound, 0)
        var boundAddress = sockaddr_in()
        var length = socklen_t(MemoryLayout<sockaddr_in>.size)
        _ = withUnsafeMutablePointer(to: &boundAddress) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { getsockname(listener, $0, &length) }
        }
        let closedPort = UInt16(bigEndian: boundAddress.sin_port)
        _ = close(listener)
        let closedConfiguration = try StatusConfiguration(endpoint: "http://127.0.0.1:\(closedPort)", tokenFile: tokenPath)
        XCTAssertEqual(StatusClient(configuration: closedConfiguration).fetch(), .disconnected)

        let malformedCases: [(String, FakeHTTPEndpoint.Response)] = [
            ("invalid-json", .json(status: "200 OK", body: "{not json")),
            ("missing-format", .json(status: "200 OK", body: "{\"status\":\"ok\",\"read_only\":true,\"history_identity\":\"\(testBinding)\"}")),
            ("bad-binding", .json(status: "200 OK", body: healthBody(binding: "not-a-binding"))),
            ("wrong-type", .raw(status: "200 OK", headers: ["Content-Type": "text/plain"], body: Data("hello".utf8))),
            ("dropped", .drop),
            ("missing-content-type", .raw(status: "200 OK", headers: [:], body: Data())),
        ]
        for (name, response) in malformedCases {
            let endpoint = try FakeHTTPEndpoint { _ in response }
            let state = try client(for: endpoint, tokenPath: tokenPath).fetch()
            if name == "dropped" {
                XCTAssertEqual(state, .disconnected, "case \(name)")
            } else {
                XCTAssertEqual(state, .invalidResponse, "case \(name)")
            }
            endpoint.stop()
        }
    }

    func testInvalidTokenFileIsNotConfiguredWithoutContactingEndpoint() throws {
        let directory = try makeScratchDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let badTokenPath = try writeTokenFile(in: directory, mode: 0o644)
        let endpoint = try FakeHTTPEndpoint { _ in
            .json(status: "200 OK", body: healthBody())
        }
        defer { endpoint.stop() }
        let state = try client(for: endpoint, tokenPath: badTokenPath).fetch()
        if case .notConfigured = state {
            // expected
        } else {
            XCTFail("expected notConfigured, got \(state)")
        }
        XCTAssertTrue(endpoint.recorded().isEmpty)
    }

    func testCancelShutsDownInFlightSocketPromptlyForQuitCleanup() throws {
        let directory = try makeScratchDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let tokenPath = try writeTokenFile(in: directory)
        let endpoint = try FakeHTTPEndpoint { _ in .stall(0.8) }
        let client = try client(for: endpoint, tokenPath: tokenPath)

        let lock = NSLock()
        var result: StatusState?
        let done = DispatchSemaphore(value: 0)
        DispatchQueue.global(qos: .userInitiated).async {
            let state = client.fetch()
            lock.lock()
            result = state
            lock.unlock()
            done.signal()
        }
        XCTAssertTrue(waitUntil(timeout: 1.5) { endpoint.recorded().count == 1 })
        let started = Date()
        client.cancel()
        XCTAssertEqual(done.wait(timeout: .now() + 1.0), .success)
        let elapsed = Date().timeIntervalSince(started)
        XCTAssertLessThan(elapsed, 0.5)
        lock.lock()
        let finalState = result
        lock.unlock()
        XCTAssertEqual(finalState, .disconnected)
        endpoint.stop()
    }
}

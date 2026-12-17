import Foundation
import XCTest
@testable import AgenturmStatusCore

final class PollingAndConfigurationTests: XCTestCase {
    func testPollingPolicyBoundsCadenceBackoffAndSuspension() {
        let policy = PollingPolicy()
        let summary = StatusSummary(
            hasSessions: false,
            observedSessionRows: 0,
            approvalRequests: 0,
            inputRequests: 0,
            attentionTruncated: false,
            latestActivityAgeSeconds: nil,
            receiverTimeUnixNs: nil,
            observedAtUnixNs: nil
        )
        XCTAssertEqual(
            policy.nextDelay(for: .ready(summary), isMenuOpen: true, consecutiveFailures: 0, isSuspended: false),
            5
        )
        XCTAssertEqual(
            policy.nextDelay(for: .empty(summary), isMenuOpen: false, consecutiveFailures: 0, isSuspended: false),
            30
        )
        XCTAssertNil(
            policy.nextDelay(for: .ready(summary), isMenuOpen: true, consecutiveFailures: 0, isSuspended: true)
        )

        let failures: [StatusState] = [
            .disconnected,
            .denied,
            .staleBinding,
            .unavailable,
            .invalidResponse,
        ]
        let expected: [TimeInterval] = [2, 4, 8, 16, 32, 60, 60]
        for state in failures {
            for (index, delay) in expected.enumerated() {
                XCTAssertEqual(
                    policy.nextDelay(
                        for: state,
                        isMenuOpen: true,
                        consecutiveFailures: index + 1,
                        isSuspended: false
                    ),
                    delay,
                    "failure \(index + 1) for \(state)"
                )
            }
        }
        let tiny = PollingPolicy(activeInterval: 0.001, idleInterval: 0.001, baseBackoff: 0.001, maxBackoff: 0.01)
        XCTAssertGreaterThanOrEqual(tiny.nextDelay(for: .disconnected, isMenuOpen: true, consecutiveFailures: 1, isSuspended: false) ?? 0, 0.05)
    }

    func testPollerSuspendsResumesRefreshesAndStopsCleanly() {
        let fetcher = FakeFetcher()
        let policy = PollingPolicy(activeInterval: 0.08, idleInterval: 0.4, baseBackoff: 0.05, maxBackoff: 0.2)
        let callbackQueue = DispatchQueue(label: "agenturm-status-test-callbacks")
        let lock = NSLock()
        var callbacks: [StatusState] = []
        let poller = StatusPoller(fetcher: fetcher, policy: policy, callbackQueue: callbackQueue) { state in
            lock.lock()
            callbacks.append(state)
            lock.unlock()
        }
        poller.setSuspended(true)
        poller.start()
        usleep(150_000)
        XCTAssertEqual(fetcher.current().count, 0, "suspended poller must not fetch")

        poller.setSuspended(false)
        XCTAssertTrue(waitUntil { fetcher.current().count >= 1 })
        XCTAssertTrue(waitUntil { lock.lock(); defer { lock.unlock() }; return !callbacks.isEmpty })

        let beforeRefresh = fetcher.current().count
        poller.refreshNow()
        XCTAssertTrue(waitUntil { fetcher.current().count > beforeRefresh })
        XCTAssertTrue(waitUntil(timeout: 0.5) { lock.lock(); defer { lock.unlock() }; return callbacks.count >= 2 })

        poller.setSuspended(true)
        let suspendedCount = fetcher.current().count
        usleep(300_000)
        XCTAssertEqual(fetcher.current().count, suspendedCount, "suspension must stop new polls")

        poller.stop()
        let stoppedCount = fetcher.current().count
        XCTAssertTrue(fetcher.current().cancelled)
        usleep(150_000)
        XCTAssertEqual(fetcher.current().count, stoppedCount, "stop must leave no polling loop")

        // Quit cleanup also cancels the transport used by the real client.
        XCTAssertTrue(fetcher.current().cancelled)
    }

    func testEndpointParserRejectsNonLoopbackAndNonHTTP() throws {
        XCTAssertEqual(try StatusEndpoint.parse("http://127.0.0.1:4318"), StatusEndpoint(host: "127.0.0.1", port: 4318, isIPv6: false))
        XCTAssertEqual(try StatusEndpoint.parse("http://127.0.0.1:4318/"), StatusEndpoint(host: "127.0.0.1", port: 4318, isIPv6: false))
        XCTAssertEqual(try StatusEndpoint.parse("http://127.8.9.1:1").host, "127.8.9.1")
        XCTAssertEqual(try StatusEndpoint.parse("http://[::1]:4318"), StatusEndpoint(host: "::1", port: 4318, isIPv6: true))
        for invalid in [
            "https://127.0.0.1:4318",
            "http://localhost:4318",
            "http://192.0.2.1:4318",
            "http://127.0.0.1:0",
            "http://127.0.0.1",
            "http://127.0.0.1:4318/path",
            "http://127.0.0.1:4318?x=1",
            "http://user@127.0.0.1:4318",
            "http://127.0.0.1:99999",
            "http://[::2]:4318",
        ] {
            XCTAssertThrowsError(try StatusEndpoint.parse(invalid), invalid)
        }
    }

    func testConfigurationParsesArgumentsAndEnvironmentWithoutTokens() {
        let parsed = CompanionConfiguration.parse(
            arguments: [
                "AgenturmStatus",
                "--endpoint", "http://127.0.0.1:4318",
                "--token-file", "/tmp/read-token",
                "--agenturm=/tmp/agenturm",
            ],
            environment: [:],
            homeDirectory: "/tmp/home",
            isExecutable: { $0 == "/tmp/agenturm" }
        )
        XCTAssertEqual(parsed.endpoint, "http://127.0.0.1:4318")
        XCTAssertEqual(parsed.tokenFile, "/tmp/read-token")
        XCTAssertEqual(parsed.cockpitBinary, "/tmp/agenturm")
        XCTAssertNil(parsed.error)

        let fromEnvironment = CompanionConfiguration.parse(
            arguments: ["AgenturmStatus"],
            environment: [
                "AGENTURM_STATUS_ENDPOINT": "http://127.0.0.1:4400",
                "AGENTURM_STATUS_TOKEN_FILE": "/tmp/env-token",
            ],
            homeDirectory: "/tmp/home",
            isExecutable: { _ in false }
        )
        XCTAssertEqual(fromEnvironment.endpoint, "http://127.0.0.1:4400")
        XCTAssertEqual(fromEnvironment.tokenFile, "/tmp/env-token")
        XCTAssertNil(fromEnvironment.cockpitBinary)
        XCTAssertNil(fromEnvironment.error)

        let invalid = CompanionConfiguration.parse(
            arguments: ["AgenturmStatus", "--endpoint", "http://example.com:4318"],
            environment: [:],
            homeDirectory: "/tmp/home",
            isExecutable: { _ in false }
        )
        XCTAssertNotNil(invalid.error)
        if let reason = invalid.statusConfiguration().disabledReason {
            XCTAssertFalse(reason.isEmpty)
        } else {
            XCTFail("invalid endpoint must disable status configuration")
        }
    }

    func testCockpitCommandQuotesArgumentsAndCarriesNoTokenBytes() {
        let command = CockpitCommand(
            executable: "/Applications/Agenturm Status/bin/agenturm",
            endpoint: "http://127.0.0.1:4318",
            tokenFile: "/tmp/it's a token"
        )
        XCTAssertEqual(
            command.arguments,
            [
                "/Applications/Agenturm Status/bin/agenturm",
                "cockpit",
                "--endpoint",
                "http://127.0.0.1:4318",
                "--token-file",
                "/tmp/it's a token",
            ]
        )
        XCTAssertEqual(
            command.shellCommand,
            "'/Applications/Agenturm Status/bin/agenturm' 'cockpit' '--endpoint' 'http://127.0.0.1:4318' '--token-file' '/tmp/it'\\''s a token'"
        )
        XCTAssertFalse(command.shellCommand.contains(testToken))
        XCTAssertFalse(command.arguments.contains("PRIVATE_PROMPT_SENTINEL"))
    }
}

final class FakeFetcher: StatusFetching {
    private let lock = NSLock()
    private var count = 0
    private var cancelCalled = false
    private var nextState: StatusState = .disconnected

    func setState(_ state: StatusState) {
        lock.lock()
        nextState = state
        lock.unlock()
    }

    func fetch() -> StatusState {
        lock.lock()
        count += 1
        let state = nextState
        lock.unlock()
        return state
    }

    func cancel() {
        lock.lock()
        cancelCalled = true
        lock.unlock()
    }

    func current() -> (count: Int, cancelled: Bool) {
        lock.lock()
        defer { lock.unlock() }
        return (count, cancelCalled)
    }
}

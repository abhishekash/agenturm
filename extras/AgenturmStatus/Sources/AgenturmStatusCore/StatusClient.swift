import Foundation

public protocol StatusFetching: AnyObject {
    func fetch() -> StatusState
    func cancel()
}

/// Minimal authenticated status client for the D-030B read-only interface.
/// It uses only:
///   GET /api/health
///   GET /api/sessions?limit=1
///   POST /v1/history/read  (native_attention metadata)
/// It never opens SQLite, reparses logs, starts a collector, sends prompts or
/// displays/stores private fields such as session, event, turn or prompt data.
public final class StatusClient: StatusFetching {
    private let endpoint: StatusEndpoint?
    private let tokenFile: String?
    private let disabledReason: String?
    private let transport: StatusTransport
    private let timeout: TimeInterval

    public convenience init(configuration: StatusConfiguration, timeout: TimeInterval = 5) {
        self.init(
            configuration: configuration,
            transport: LoopbackHTTPTransport(),
            timeout: timeout
        )
    }

    public init(configuration: StatusConfiguration, transport: StatusTransport, timeout: TimeInterval = 5) {
        self.endpoint = configuration.endpoint
        self.tokenFile = configuration.tokenFile
        self.disabledReason = configuration.disabledReason
        self.transport = transport
        self.timeout = timeout
    }

    public static func disabled(_ reason: String, transport: StatusTransport = LoopbackHTTPTransport()) -> StatusClient {
        StatusClient(
            configuration: StatusConfiguration(disabledReason: reason),
            transport: transport
        )
    }

    public func cancel() {
        transport.cancel()
    }

    public func fetch() -> StatusState {
        if let disabledReason {
            return .notConfigured(disabledReason)
        }
        guard let endpoint, let tokenFile else {
            return .notConfigured("Provide a loopback endpoint and an owner-only token file.")
        }
        let token: ReadToken
        switch ReadToken.load(from: tokenFile) {
        case .success(let loaded):
            token = loaded
        case .failure:
            return .notConfigured("Token file must be an owner-only 0600 file with 64 lowercase hex digits.")
        }

        do {
            let healthResponse = try transport.send(
                healthRequest(token: token, endpoint: endpoint),
                to: endpoint,
                timeout: timeout
            )
            if let state = state(forHTTPStatus: healthResponse.status) {
                return state
            }
            guard let health = try? JSONDecoder().decode(HealthDTO.self, from: healthResponse.body),
                  health.status == "ok",
                  health.readOnly == true,
                  health.format == "agenturm.http-history/1",
                  let binding = health.historyIdentity,
                  isValidBinding(binding)
            else {
                return .invalidResponse
            }

            let sessionsResponse = try transport.send(
                sessionsRequest(token: token, endpoint: endpoint, binding: binding),
                to: endpoint,
                timeout: timeout
            )
            if let state = state(forHTTPStatus: sessionsResponse.status) {
                return state
            }
            guard let sessions = try? JSONDecoder().decode(SessionsDTO.self, from: sessionsResponse.body),
                  sessions.format == "agenturm.http-history/1",
                  let sessionsBinding = sessions.historyIdentity,
                  isValidBinding(sessionsBinding)
            else {
                return .invalidResponse
            }
            if sessionsBinding != binding {
                return .staleBinding
            }
            guard sessions.sessions.count <= 1 else {
                return .invalidResponse
            }
            let observedAt = sessions.sessions.first?.observedAtUnixNs?.value

            let attentionResponse = try transport.send(
                attentionRequest(token: token, endpoint: endpoint, binding: binding),
                to: endpoint,
                timeout: timeout
            )
            if let state = state(forHTTPStatus: attentionResponse.status) {
                return state
            }
            guard let reply = try? JSONDecoder().decode(NativeReplyDTO.self, from: attentionResponse.body),
                  reply.version == 1,
                  let replyBinding = reply.historyIdentity,
                  isValidBinding(replyBinding)
            else {
                return .invalidResponse
            }
            if replyBinding != binding {
                return .staleBinding
            }
            guard let result = reply.result else {
                return .invalidResponse
            }
            if let failure = result.err {
                guard result.ok == nil else { return .invalidResponse }
                return state(forFailureCode: failure.code)
            }
            guard let ok = result.ok, ok.type == "native_attention" else {
                return .invalidResponse
            }
            guard ok.value.pending.count <= 64 else {
                return .invalidResponse
            }
            var approvals = 0
            var inputs = 0
            for pending in ok.value.pending {
                switch pending.kind {
                case "approval_requested":
                    approvals += 1
                case "reply_requested":
                    inputs += 1
                default:
                    return .invalidResponse
                }
            }
            let receiverTime = ok.value.receiverTimeUnixNs?.value
            var age: UInt64?
            if let observedAt, let receiverTime, receiverTime >= observedAt {
                age = (receiverTime - observedAt) / 1_000_000_000
            }
            let summary = StatusSummary(
                hasSessions: !sessions.sessions.isEmpty,
                observedSessionRows: sessions.sessions.count,
                approvalRequests: approvals,
                inputRequests: inputs,
                attentionTruncated: ok.value.truncated,
                latestActivityAgeSeconds: age,
                receiverTimeUnixNs: receiverTime,
                observedAtUnixNs: observedAt
            )
            return summary.isEmpty ? .empty(summary) : .ready(summary)
        } catch let error as HTTPTransportError {
            switch error {
            case .cancelled, .connectionFailed, .timedOut:
                return .disconnected
            case .invalidResponse, .requestTooLarge, .responseTooLarge:
                return .invalidResponse
            }
        } catch {
            return .disconnected
        }
    }

    private func state(forHTTPStatus status: Int) -> StatusState? {
        switch status {
        case 200:
            return nil
        case 401, 403:
            return .denied
        case 409, 428:
            return .staleBinding
        case 503:
            return .unavailable
        default:
            return .invalidResponse
        }
    }

    private func state(forFailureCode code: String) -> StatusState {
        switch code {
        case "unauthorized", "host_history_disabled":
            return .denied
        case "history_replaced", "snapshot_replaced", "expired_snapshot":
            return .staleBinding
        case "unavailable":
            return .unavailable
        default:
            return .invalidResponse
        }
    }

    private func commonHeaders(token: ReadToken, endpoint: StatusEndpoint) -> [HTTPHeader] {
        [
            HTTPHeader(name: "Host", value: endpoint.hostHeader),
            HTTPHeader(name: "Authorization", value: token.bearerHeader),
            HTTPHeader(name: "Connection", value: "close"),
        ]
    }

    private func healthRequest(token: ReadToken, endpoint: StatusEndpoint) -> HTTPRequest {
        HTTPRequest(
            method: "GET",
            target: "/api/health",
            headers: commonHeaders(token: token, endpoint: endpoint)
        )
    }

    private func sessionsRequest(token: ReadToken, endpoint: StatusEndpoint, binding: String) -> HTTPRequest {
        var headers = commonHeaders(token: token, endpoint: endpoint)
        headers.append(HTTPHeader(name: "X-Agenturm-History-Binding", value: binding))
        return HTTPRequest(
            method: "GET",
            target: "/api/sessions?limit=1",
            headers: headers
        )
    }

    private func attentionRequest(token: ReadToken, endpoint: StatusEndpoint, binding: String) -> HTTPRequest {
        var headers = commonHeaders(token: token, endpoint: endpoint)
        headers.append(HTTPHeader(name: "X-Agenturm-History-Binding", value: binding))
        headers.append(HTTPHeader(name: "Content-Type", value: "application/json"))
        let body = Data(
            "{\"version\":1,\"history_identity\":\"\(binding)\",\"request\":{\"op\":\"native_attention\",\"query\":{\"source_id\":null,\"session_id\":null,\"snapshot_id\":null,\"limit\":64,\"include_receiver_clock\":true}}}".utf8
        )
        headers.append(HTTPHeader(name: "Content-Length", value: String(body.count)))
        return HTTPRequest(
            method: "POST",
            target: "/v1/history/read",
            headers: headers,
            body: body
        )
    }

    private func isValidBinding(_ binding: String) -> Bool {
        let parts = binding.split(separator: ":", omittingEmptySubsequences: false)
        switch parts.count {
        case 1:
            return isHex32(parts[0])
        case 2:
            return isHex32(parts[0]) && isHex32(parts[1])
        default:
            return false
        }
    }

    private func isHex32(_ value: Substring) -> Bool {
        let bytes = Array(value.utf8)
        return bytes.count == 32
            && bytes.allSatisfy({ ($0 >= 48 && $0 <= 57) || ($0 >= 97 && $0 <= 102) })
    }
}

public struct StatusConfiguration: Equatable, Sendable {
    public let endpoint: StatusEndpoint?
    public let tokenFile: String?
    public let disabledReason: String?

    public init(endpoint: String, tokenFile: String) throws {
        guard !tokenFile.isEmpty else {
            throw ConfigurationError.endpoint("Token file path is empty")
        }
        self.endpoint = try StatusEndpoint.parse(endpoint)
        self.tokenFile = tokenFile
        self.disabledReason = nil
    }

    public init(disabledReason: String) {
        self.endpoint = nil
        self.tokenFile = nil
        self.disabledReason = disabledReason
    }
}

private struct FlexibleUInt64: Decodable {
    let value: UInt64

    init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if let number = try? container.decode(UInt64.self) {
            value = number
            return
        }
        if let text = try? container.decode(String.self),
           !text.isEmpty,
           text.utf8.count <= 20,
           text.utf8.allSatisfy({ $0 >= 48 && $0 <= 57 }),
           let parsed = UInt64(text)
        {
            value = parsed
            return
        }
        throw DecodingError.typeMismatch(
            UInt64.self,
            DecodingError.Context(codingPath: decoder.codingPath, debugDescription: "expected unsigned integer")
        )
    }
}

private struct HealthDTO: Decodable {
    let status: String?
    let readOnly: Bool?
    let format: String?
    let historyIdentity: String?

    enum CodingKeys: String, CodingKey {
        case status
        case readOnly = "read_only"
        case format
        case historyIdentity = "history_identity"
    }
}

private struct SessionsDTO: Decodable {
    let format: String?
    let historyIdentity: String?
    let sessions: [SessionRowDTO]

    enum CodingKeys: String, CodingKey {
        case format
        case historyIdentity = "history_identity"
        case sessions
    }
}

private struct SessionRowDTO: Decodable {
    let observedAtUnixNs: FlexibleUInt64?

    enum CodingKeys: String, CodingKey {
        case observedAtUnixNs = "observed_at_unix_ns"
    }
}

private struct NativeReplyDTO: Decodable {
    let version: Int?
    let historyIdentity: String?
    let result: NativeResultDTO?

    enum CodingKeys: String, CodingKey {
        case version
        case historyIdentity = "history_identity"
        case result
    }
}

private struct NativeResultDTO: Decodable {
    let ok: NativeOKDTO?
    let err: NativeFailureDTO?

    enum CodingKeys: String, CodingKey {
        case ok = "Ok"
        case err = "Err"
    }
}

private struct NativeOKDTO: Decodable {
    let type: String
    let value: NativePageDTO
}

private struct NativePageDTO: Decodable {
    let pending: [PendingDTO]
    let truncated: Bool
    let receiverTimeUnixNs: FlexibleUInt64?

    enum CodingKeys: String, CodingKey {
        case pending
        case truncated
        case receiverTimeUnixNs = "receiver_time_unix_ns"
    }
}

private struct PendingDTO: Decodable {
    let kind: String
}

private struct NativeFailureDTO: Decodable {
    let code: String
}

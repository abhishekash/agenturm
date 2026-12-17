import Foundation

/// Verified minimal metadata only: session presence, bounded attention counts,
/// and a receiver-clock-based age for the latest retained session observation.
/// No session/event/source identifiers, prompts, commands or paths enter this
/// model or its textual representations.
public struct StatusSummary: Equatable, Sendable {
    public let hasSessions: Bool
    public let observedSessionRows: Int
    public let approvalRequests: Int
    public let inputRequests: Int
    public let attentionTruncated: Bool
    public let latestActivityAgeSeconds: UInt64?
    public let receiverTimeUnixNs: UInt64?
    public let observedAtUnixNs: UInt64?

    public init(
        hasSessions: Bool,
        observedSessionRows: Int,
        approvalRequests: Int,
        inputRequests: Int,
        attentionTruncated: Bool,
        latestActivityAgeSeconds: UInt64?,
        receiverTimeUnixNs: UInt64?,
        observedAtUnixNs: UInt64?
    ) {
        self.hasSessions = hasSessions
        self.observedSessionRows = observedSessionRows
        self.approvalRequests = approvalRequests
        self.inputRequests = inputRequests
        self.attentionTruncated = attentionTruncated
        self.latestActivityAgeSeconds = latestActivityAgeSeconds
        self.receiverTimeUnixNs = receiverTimeUnixNs
        self.observedAtUnixNs = observedAtUnixNs
    }

    public var attentionTotal: Int {
        approvalRequests + inputRequests
    }

    public var isEmpty: Bool {
        !hasSessions && attentionTotal == 0 && !attentionTruncated
    }

    public var freshness: Freshness {
        if !hasSessions { return .noSessions }
        guard let age = latestActivityAgeSeconds else { return .unknown }
        return .secondsOld(age)
    }
}

public enum Freshness: Equatable, Sendable {
    case noSessions
    case unknown
    case secondsOld(UInt64)
}

/// Distinct states required by D-034:
/// disconnected, denied (401), missing/stale binding (409/428),
/// unavailable (503), successful empty, and successful non-empty.
public enum StatusState: Equatable, Sendable {
    case connecting
    case notConfigured(String)
    case disconnected
    case denied
    case staleBinding
    case unavailable
    case invalidResponse
    case empty(StatusSummary)
    case ready(StatusSummary)

    public var isSuccess: Bool {
        switch self {
        case .empty, .ready:
            return true
        default:
            return false
        }
    }

    public var summary: StatusSummary? {
        switch self {
        case .empty(let summary), .ready(let summary):
            return summary
        default:
            return nil
        }
    }

    public var displayTitle: String {
        switch self {
        case .connecting:
            return "Connecting"
        case .notConfigured:
            return "Not configured"
        case .disconnected:
            return "Disconnected"
        case .denied:
            return "Access denied"
        case .staleBinding:
            return "History binding stale"
        case .unavailable:
            return "Service unavailable"
        case .invalidResponse:
            return "Invalid response"
        case .empty:
            return "Connected · empty"
        case .ready:
            return "Connected"
        }
    }

    public var detailText: String? {
        switch self {
        case .connecting:
            return "Checking the local read-only status endpoint."
        case .notConfigured(let message):
            return message
        case .disconnected:
            return "Cannot reach the local status endpoint."
        case .denied:
            return "The status token was rejected (401)."
        case .staleBinding:
            return "The history binding changed; refresh will re-attach (409/428)."
        case .unavailable:
            return "The broker reported history unavailable (503)."
        case .invalidResponse:
            return "The status endpoint returned unexpected metadata."
        case .empty:
            return "No retained sessions and no pending attention."
        case .ready:
            return nil
        }
    }

    public var menuBarSymbolName: String {
        switch self {
        case .connecting, .notConfigured:
            return "ellipsis.circle"
        case .disconnected:
            return "wifi.slash"
        case .denied:
            return "lock.slash"
        case .staleBinding:
            return "arrow.triangle.2.circlepath"
        case .unavailable:
            return "bolt.horizontal.circle"
        case .invalidResponse:
            return "questionmark.circle"
        case .empty:
            return "checkmark.circle"
        case .ready(let summary):
            return summary.attentionTotal > 0 || summary.attentionTruncated
                ? "exclamationmark.bubble"
                : "checkmark.circle"
        }
    }

    public var attentionBadge: String? {
        guard let summary else { return nil }
        if summary.attentionTruncated {
            return "\(summary.attentionTotal)+"
        }
        guard summary.attentionTotal > 0 else { return nil }
        return "\(summary.attentionTotal)"
    }

    public var accessibilityLabel: String {
        var parts = ["Agenturm Status: \(displayTitle)"]
        if let summary, summary.attentionTotal > 0 || summary.attentionTruncated {
            parts.append(StatusFormatter.attentionLine(summary))
        }
        if !isSuccess, displayTitle != "Connecting" {
            parts.append("attention needed")
        }
        return parts.joined(separator: ", ")
    }
}

public enum StatusFormatter {
    public static func age(_ seconds: UInt64) -> String {
        if seconds < 60 {
            return "\(seconds)s"
        }
        if seconds < 3_600 {
            return "\(seconds / 60)m"
        }
        if seconds < 86_400 {
            return "\(seconds / 3_600)h"
        }
        return "\(seconds / 86_400)d"
    }

    public static func attentionLine(_ summary: StatusSummary) -> String {
        if summary.attentionTruncated {
            return "Attention: \(summary.attentionTotal)+ pending (bounded page)"
        }
        if summary.attentionTotal == 0 {
            return "Attention: none"
        }
        var parts: [String] = []
        if summary.approvalRequests > 0 {
            parts.append("\(summary.approvalRequests) approval")
        }
        if summary.inputRequests > 0 {
            parts.append("\(summary.inputRequests) input")
        }
        return "Attention: \(parts.joined(separator: ", "))"
    }

    public static func freshnessLine(_ summary: StatusSummary) -> String {
        switch summary.freshness {
        case .noSessions:
            return "Latest activity: none"
        case .unknown:
            return "Latest activity: clock unavailable"
        case .secondsOld(let seconds):
            return "Latest activity: \(age(seconds)) ago"
        }
    }

    public static func summaryLines(_ summary: StatusSummary) -> [String] {
        let sessions = summary.hasSessions ? "History: retained sessions present" : "History: no sessions"
        return [sessions, attentionLine(summary), freshnessLine(summary)]
    }
}

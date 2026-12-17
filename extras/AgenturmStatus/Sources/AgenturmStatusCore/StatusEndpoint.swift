import Foundation
#if os(macOS)
import Darwin
#else
import Glibc
#endif

public enum ConfigurationError: Error, Equatable, Sendable {
    case endpoint(String)
    case arguments(String)
}

/// A literal loopback HTTP endpoint, matching the D-030B read-only status
/// interface. Hostnames, HTTPS, paths, queries and non-loopback IPs are
/// rejected before any socket is opened.
public struct StatusEndpoint: Equatable, Sendable {
    public let host: String
    public let port: UInt16
    public let isIPv6: Bool

    public init(host: String, port: UInt16, isIPv6: Bool) {
        self.host = host
        self.port = port
        self.isIPv6 = isIPv6
    }

    public var hostHeader: String {
        isIPv6 ? "[\(host)]:\(port)" : "\(host):\(port)"
    }

    public static func parse(_ raw: String) throws -> StatusEndpoint {
        let prefix = "http://"
        guard raw.count <= 256, raw.hasPrefix(prefix) else {
            throw ConfigurationError.endpoint("Endpoint must be a literal loopback http:// IP:port")
        }
        var remainder = String(raw.dropFirst(prefix.count))
        if remainder.hasSuffix("/") {
            remainder.removeLast()
        }
        guard !remainder.isEmpty,
              !remainder.contains("/"),
              !remainder.contains("?"),
              !remainder.contains("#"),
              !remainder.contains("@")
        else {
            throw ConfigurationError.endpoint("Endpoint must be a literal loopback http:// IP:port")
        }
        let host: String
        let portText: String
        let isIPv6: Bool
        if remainder.hasPrefix("[") {
            guard let close = remainder.firstIndex(of: "]") else {
                throw ConfigurationError.endpoint("Endpoint must be a literal loopback http:// IP:port")
            }
            let after = remainder.index(after: close)
            guard after < remainder.endIndex, remainder[after] == ":" else {
                throw ConfigurationError.endpoint("Endpoint must be a literal loopback http:// IP:port")
            }
            host = String(remainder[remainder.index(after: remainder.startIndex)..<close])
            portText = String(remainder[remainder.index(after: after)...])
            isIPv6 = true
            guard isLoopbackIPv6(host) else {
                throw ConfigurationError.endpoint("Endpoint must be a literal loopback http:// IP:port")
            }
        } else {
            let parts = remainder.split(separator: ":", omittingEmptySubsequences: false)
            guard parts.count == 2 else {
                throw ConfigurationError.endpoint("Endpoint must be a literal loopback http:// IP:port")
            }
            host = String(parts[0])
            portText = String(parts[1])
            isIPv6 = false
            guard isLoopbackIPv4(host) else {
                throw ConfigurationError.endpoint("Endpoint must be a literal loopback http:// IP:port")
            }
        }
        guard !portText.isEmpty,
              portText.count <= 5,
              portText.utf8.allSatisfy({ $0 >= 48 && $0 <= 57 }),
              let port = UInt16(portText),
              port != 0
        else {
            throw ConfigurationError.endpoint("Endpoint must be a literal loopback http:// IP:port")
        }
        return StatusEndpoint(host: host, port: port, isIPv6: isIPv6)
    }

    private static func isLoopbackIPv4(_ host: String) -> Bool {
        var address = in_addr()
        guard inet_pton(AF_INET, host, &address) == 1 else { return false }
        return (UInt32(bigEndian: address.s_addr) >> 24) == 127
    }

    private static func isLoopbackIPv6(_ host: String) -> Bool {
        var address = in6_addr()
        guard inet_pton(AF_INET6, host, &address) == 1 else { return false }
        let bytes = withUnsafeBytes(of: &address) { Array($0) }
        return bytes.count == 16 && bytes[0..<15].allSatisfy({ $0 == 0 }) && bytes[15] == 1
    }
}

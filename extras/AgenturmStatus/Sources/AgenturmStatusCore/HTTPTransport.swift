import Foundation
#if os(macOS)
import Darwin
#else
import Glibc
#endif

public struct HTTPHeader: Equatable, Sendable {
    public let name: String
    public let value: String

    public init(name: String, value: String) {
        self.name = name
        self.value = value
    }
}

public struct HTTPRequest: Equatable, Sendable {
    public let method: String
    public let target: String
    public let headers: [HTTPHeader]
    public let body: Data

    public init(method: String, target: String, headers: [HTTPHeader], body: Data = Data()) {
        self.method = method
        self.target = target
        self.headers = headers
        self.body = body
    }
}

public struct HTTPResponse: Equatable, Sendable {
    public let status: Int
    public let headers: [String: String]
    public let body: Data

    public init(status: Int, headers: [String: String], body: Data) {
        self.status = status
        self.headers = headers
        self.body = body
    }
}

public enum HTTPTransportError: Error, Equatable, Sendable {
    case cancelled
    case timedOut
    case connectionFailed
    case invalidResponse
    case responseTooLarge
    case requestTooLarge
}

public protocol StatusTransport: AnyObject {
    func send(_ request: HTTPRequest, to endpoint: StatusEndpoint, timeout: TimeInterval) throws -> HTTPResponse
    func cancel()
}

/// Bounded one-request-per-connection HTTP/1.1 loopback transport.
/// It refuses HTTP parsing surprises (chunked/encoded replies, missing JSON
/// content type, duplicate headers, oversized frames) and keeps the active
/// socket registered so quit can shut it down immediately.
public final class LoopbackHTTPTransport: StatusTransport {
    public static let maxRequestBytes = 16 * 1024
    public static let maxHeaderBytes = 8 * 1024
    public static let maxResponseBytes = 1 * 1024 * 1024

    private let lock = NSLock()
    private var cancelled = false
    private var activeFD: Int32 = -1

    public init() {}

    public func cancel() {
        lock.lock()
        cancelled = true
        let fd = activeFD
        if fd >= 0 {
            _ = shutdown(fd, Int32(SHUT_RDWR))
        }
        lock.unlock()
    }

    public func send(_ request: HTTPRequest, to endpoint: StatusEndpoint, timeout: TimeInterval) throws -> HTTPResponse {
        let wire = try encode(request)
        let boundedTimeout = min(max(timeout, 0.05), 10.0)
        let deadline = DispatchTime.now().uptimeNanoseconds + UInt64(boundedTimeout * 1_000_000_000)

        let family = endpoint.isIPv6 ? AF_INET6 : AF_INET
        let fd = socket(family, SOCK_STREAM, 0)
        guard fd >= 0 else { throw HTTPTransportError.connectionFailed }
        #if os(macOS)
        var noSigPipe: Int32 = 1
        _ = setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &noSigPipe, socklen_t(MemoryLayout<Int32>.size))
        #endif
        guard register(fd) else {
            _ = close(fd)
            throw HTTPTransportError.cancelled
        }
        defer {
            unregister(fd)
            _ = close(fd)
        }

        let flags = fcntl(fd, F_GETFL, 0)
        guard flags >= 0 else { throw HTTPTransportError.connectionFailed }
        guard fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0 else {
            throw HTTPTransportError.connectionFailed
        }

        let connectResult: Int32
        if endpoint.isIPv6 {
            var address = sockaddr_in6()
            #if os(macOS)
            address.sin6_len = UInt8(MemoryLayout<sockaddr_in6>.size)
            #endif
            address.sin6_family = sa_family_t(AF_INET6)
            address.sin6_port = in_port_t(endpoint.port).bigEndian
            _ = inet_pton(AF_INET6, endpoint.host, &address.sin6_addr)
            connectResult = withUnsafePointer(to: &address) { pointer in
                pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockaddrPointer in
                    connect(fd, sockaddrPointer, socklen_t(MemoryLayout<sockaddr_in6>.size))
                }
            }
        } else {
            var address = sockaddr_in()
            #if os(macOS)
            address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
            #endif
            address.sin_family = sa_family_t(AF_INET)
            address.sin_port = in_port_t(endpoint.port).bigEndian
            _ = inet_pton(AF_INET, endpoint.host, &address.sin_addr)
            connectResult = withUnsafePointer(to: &address) { pointer in
                pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockaddrPointer in
                    connect(fd, sockaddrPointer, socklen_t(MemoryLayout<sockaddr_in>.size))
                }
            }
        }
        if connectResult != 0 {
            if errno != EINPROGRESS {
                throw HTTPTransportError.connectionFailed
            }
            try waitFor(fd, event: Int16(POLLOUT), deadline: deadline)
            var socketError: Int32 = 0
            var length = socklen_t(MemoryLayout<Int32>.size)
            guard getsockopt(fd, SOL_SOCKET, SO_ERROR, &socketError, &length) == 0,
                  socketError == 0
            else {
                throw HTTPTransportError.connectionFailed
            }
        }

        try writeAll(fd, data: wire, deadline: deadline)
        return try readResponse(fd, deadline: deadline)
    }

    private func register(_ fd: Int32) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if cancelled { return false }
        activeFD = fd
        return true
    }

    private func unregister(_ fd: Int32) {
        lock.lock()
        if activeFD == fd { activeFD = -1 }
        lock.unlock()
    }

    private func isCancelled() -> Bool {
        lock.lock()
        let value = cancelled
        lock.unlock()
        return value
    }

    private func encode(_ request: HTTPRequest) throws -> Data {
        guard !request.method.isEmpty,
              !request.target.isEmpty,
              request.method.utf8.allSatisfy(isTokenByte),
              !request.target.contains("\r"),
              !request.target.contains("\n"),
              !request.target.contains(" ")
        else {
            throw HTTPTransportError.requestTooLarge
        }
        var head = "\(request.method) \(request.target) HTTP/1.1\r\n"
        for header in request.headers {
            guard !header.name.isEmpty,
                  header.name.utf8.allSatisfy(isTokenByte),
                  !header.value.contains("\r"),
                  !header.value.contains("\n")
            else {
                throw HTTPTransportError.requestTooLarge
            }
            head += "\(header.name): \(header.value)\r\n"
        }
        head += "\r\n"
        guard let headData = head.data(using: .utf8) else {
            throw HTTPTransportError.requestTooLarge
        }
        var wire = Data()
        wire.append(headData)
        wire.append(request.body)
        guard wire.count <= LoopbackHTTPTransport.maxRequestBytes else {
            throw HTTPTransportError.requestTooLarge
        }
        return wire
    }

    private func writeAll(_ fd: Int32, data: Data, deadline: UInt64) throws {
        try data.withUnsafeBytes { raw in
            guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return }
            var offset = 0
            while offset < raw.count {
                if isCancelled() { throw HTTPTransportError.cancelled }
                #if os(macOS)
                let written = Darwin.send(fd, base.advanced(by: offset), raw.count - offset, 0)
                #else
                let written = Glibc.send(fd, base.advanced(by: offset), raw.count - offset, 0)
                #endif
                if written > 0 {
                    offset += written
                    continue
                }
                if written < 0 && errno == EINTR { continue }
                if written < 0 && (errno == EAGAIN || errno == EWOULDBLOCK) {
                    try waitFor(fd, event: Int16(POLLOUT), deadline: deadline)
                    continue
                }
                throw HTTPTransportError.connectionFailed
            }
        }
    }

    private func readResponse(_ fd: Int32, deadline: UInt64) throws -> HTTPResponse {
        var received = Data()
        var headerEnd: Range<Data.Index>?
        var status = 0
        var headers: [String: String] = [:]
        var expectedBody = 0
        var bodyStart = 0

        while true {
            if isCancelled() { throw HTTPTransportError.cancelled }
            var chunk = [UInt8](repeating: 0, count: 4096)
            let count = recv(fd, &chunk, chunk.count, 0)
            if count > 0 {
                received.append(contentsOf: chunk[0..<count])
                if headerEnd == nil {
                    if let range = received.range(of: Data("\r\n\r\n".utf8)) {
                        guard range.lowerBound <= LoopbackHTTPTransport.maxHeaderBytes else {
                            throw HTTPTransportError.invalidResponse
                        }
                        let head = received[..<range.lowerBound]
                        let parsed = try parseHead(Data(head))
                        status = parsed.status
                        headers = parsed.headers
                        expectedBody = parsed.contentLength
                        guard expectedBody <= LoopbackHTTPTransport.maxResponseBytes else {
                            throw HTTPTransportError.responseTooLarge
                        }
                        headerEnd = range
                        bodyStart = range.upperBound
                    } else if received.count > LoopbackHTTPTransport.maxHeaderBytes {
                        throw HTTPTransportError.invalidResponse
                    }
                }
                if headerEnd != nil, received.count >= bodyStart + expectedBody {
                    let body = received[bodyStart..<(bodyStart + expectedBody)]
                    return HTTPResponse(status: status, headers: headers, body: Data(body))
                }
            } else if count == 0 {
                if isCancelled() { throw HTTPTransportError.cancelled }
                throw received.isEmpty
                    ? HTTPTransportError.connectionFailed
                    : HTTPTransportError.invalidResponse
            } else if errno == EINTR {
                continue
            } else if errno == EAGAIN || errno == EWOULDBLOCK {
                try waitFor(fd, event: Int16(POLLIN), deadline: deadline)
            } else {
                throw HTTPTransportError.connectionFailed
            }
        }
    }

    private func parseHead(_ data: Data) throws -> (status: Int, headers: [String: String], contentLength: Int) {
        guard let text = String(data: data, encoding: .utf8) else {
            throw HTTPTransportError.invalidResponse
        }
        var lines = text.components(separatedBy: "\r\n")
        guard let start = lines.first, !start.isEmpty else {
            throw HTTPTransportError.invalidResponse
        }
        let parts = start.split(separator: " ", omittingEmptySubsequences: true)
        guard parts.count >= 2,
              parts[0] == "HTTP/1.1",
              let code = Int(parts[1]),
              (100...599).contains(code)
        else {
            throw HTTPTransportError.invalidResponse
        }
        lines.removeFirst()
        var headers: [String: String] = [:]
        var contentLength: Int?
        for line in lines where !line.isEmpty {
            guard let colon = line.firstIndex(of: ":") else {
                throw HTTPTransportError.invalidResponse
            }
            let name = String(line[..<colon])
            guard !name.isEmpty, name.utf8.allSatisfy(isTokenByte) else {
                throw HTTPTransportError.invalidResponse
            }
            let value = String(line[line.index(after: colon)...]).trimmingCharacters(in: .whitespaces)
            guard !value.unicodeScalars.contains(where: { $0.value < 0x20 && $0.value != 0x09 }) else {
                throw HTTPTransportError.invalidResponse
            }
            let lower = name.lowercased()
            guard headers[lower] == nil else {
                throw HTTPTransportError.invalidResponse
            }
            headers[lower] = value
            if lower == "content-length" {
                guard !value.isEmpty,
                      value.utf8.allSatisfy({ $0 >= 48 && $0 <= 57 }),
                      let length = Int(value)
                else {
                    throw HTTPTransportError.invalidResponse
                }
                contentLength = length
            }
        }
        guard headers["transfer-encoding"] == nil,
              headers["content-encoding"] == nil,
              let contentType = headers["content-type"],
              contentType.lowercased().hasPrefix("application/json"),
              let contentLength
        else {
            throw HTTPTransportError.invalidResponse
        }
        return (code, headers, contentLength)
    }

    private func waitFor(_ fd: Int32, event: Int16, deadline: UInt64) throws {
        while true {
            if isCancelled() { throw HTTPTransportError.cancelled }
            let now = DispatchTime.now().uptimeNanoseconds
            if now >= deadline { throw HTTPTransportError.timedOut }
            let remaining = deadline - now
            let milliseconds = Int32(min(UInt64(100), max(UInt64(1), remaining / 1_000_000)))
            var descriptor = pollfd(fd: fd, events: event, revents: 0)
            let result = poll(&descriptor, 1, milliseconds)
            if result > 0 {
                if (descriptor.revents & Int16(POLLNVAL)) != 0 {
                    throw HTTPTransportError.connectionFailed
                }
                return
            }
            if result == 0 { continue }
            if errno == EINTR { continue }
            throw HTTPTransportError.connectionFailed
        }
    }

    private func isTokenByte(_ byte: UInt8) -> Bool {
        (byte >= 48 && byte <= 57)
            || (byte >= 65 && byte <= 90)
            || (byte >= 97 && byte <= 122)
            || byte == 45
    }
}

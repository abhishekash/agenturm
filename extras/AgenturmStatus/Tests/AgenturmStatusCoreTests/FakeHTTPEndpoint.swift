import Foundation
import Darwin
@testable import AgenturmStatusCore

/// Scripted loopback HTTP/1.1 endpoint for headless tests. One bounded request
/// per connection, mirroring the D-030B read-only server's transport shape.
final class FakeHTTPEndpoint {
    struct Request {
        let method: String
        let target: String
        let headers: [String: String]
        let body: Data
    }

    enum Response {
        case json(status: String, body: String)
        case raw(status: String, headers: [String: String], body: Data)
        case drop
        case stall(TimeInterval)
    }

    typealias Handler = (Request) -> Response

    private let handler: Handler
    private let listenFD: Int32
    private let port: UInt16
    private let lock = NSLock()
    private var requests: [Request] = []
    private var stopped = false
    private let group = DispatchGroup()
    private let queue = DispatchQueue(label: "agenturm-status-fake-http")

    init(handler: @escaping Handler) throws {
        self.handler = handler
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else {
            throw NSError(domain: "FakeHTTPEndpoint", code: 1)
        }
        var yes: Int32 = 1
        _ = setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &yes, socklen_t(MemoryLayout<Int32>.size))
        var address = sockaddr_in()
        #if os(macOS)
        address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        #endif
        address.sin_family = sa_family_t(AF_INET)
        address.sin_port = 0
        address.sin_addr = in_addr(s_addr: inet_addr("127.0.0.1"))
        let bindResult = withUnsafePointer(to: &address) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockaddrPointer in
                bind(fd, sockaddrPointer, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        guard bindResult == 0, listen(fd, 16) == 0 else {
            _ = close(fd)
            throw NSError(domain: "FakeHTTPEndpoint", code: 2)
        }
        var bound = sockaddr_in()
        var boundLength = socklen_t(MemoryLayout<sockaddr_in>.size)
        let nameResult = withUnsafeMutablePointer(to: &bound) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockaddrPointer in
                getsockname(fd, sockaddrPointer, &boundLength)
            }
        }
        guard nameResult == 0 else {
            _ = close(fd)
            throw NSError(domain: "FakeHTTPEndpoint", code: 3)
        }
        self.listenFD = fd
        self.port = UInt16(bigEndian: bound.sin_port)
        group.enter()
        queue.async { [weak self] in
            self?.acceptLoop()
            self?.group.leave()
        }
    }

    deinit {
        stop()
    }

    var url: String {
        "http://127.0.0.1:\(port)"
    }

    var endpoint: StatusEndpoint {
        StatusEndpoint(host: "127.0.0.1", port: port, isIPv6: false)
    }

    func recorded() -> [Request] {
        lock.lock()
        defer { lock.unlock() }
        return requests
    }

    func stop() {
        lock.lock()
        if stopped {
            lock.unlock()
            return
        }
        stopped = true
        lock.unlock()
        _ = group.wait(timeout: .now() + 2)
        _ = close(listenFD)
    }

    private func isStopped() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return stopped
    }

    private func append(_ request: Request) {
        lock.lock()
        requests.append(request)
        lock.unlock()
    }

    private func acceptLoop() {
        while !isStopped() {
            var descriptor = pollfd(fd: listenFD, events: Int16(POLLIN), revents: 0)
            let ready = poll(&descriptor, 1, 50)
            if ready <= 0 {
                continue
            }
            var clientAddress = sockaddr_in()
            var clientLength = socklen_t(MemoryLayout<sockaddr_in>.size)
            let client = withUnsafeMutablePointer(to: &clientAddress) { pointer in
                pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockaddrPointer in
                    accept(listenFD, sockaddrPointer, &clientLength)
                }
            }
            if client < 0 {
                continue
            }
            handle(client)
            _ = close(client)
        }
    }

    private func handle(_ fd: Int32) {
        var received = Data()
        var headerEnd: Range<Data.Index>?
        var contentLength = 0
        var requestLine = ""
        var headers: [String: String] = [:]

        while headerEnd == nil {
            var buffer = [UInt8](repeating: 0, count: 4096)
            let count = recv(fd, &buffer, buffer.count, 0)
            if count <= 0 { return }
            received.append(contentsOf: buffer[0..<count])
            if received.count > 32 * 1024 { return }
            if let range = received.range(of: Data("\r\n\r\n".utf8)) {
                headerEnd = range
                let text = String(decoding: received[..<range.lowerBound], as: UTF8.self)
                let lines = text.components(separatedBy: "\r\n")
                requestLine = lines.first ?? ""
                for line in lines.dropFirst() {
                    guard let colon = line.firstIndex(of: ":") else { continue }
                    let name = String(line[..<colon]).lowercased()
                    let value = String(line[line.index(after: colon)...]).trimmingCharacters(in: .whitespaces)
                    headers[name] = value
                }
                if let lengthText = headers["content-length"], let length = Int(lengthText) {
                    contentLength = length
                }
            }
        }
        guard let range = headerEnd else { return }
        var body = Data(received[range.upperBound...])
        while body.count < contentLength {
            var buffer = [UInt8](repeating: 0, count: 4096)
            let count = recv(fd, &buffer, buffer.count, 0)
            if count <= 0 { return }
            body.append(contentsOf: buffer[0..<count])
        }
        if body.count > contentLength {
            body = Data(body.prefix(contentLength))
        }
        let parts = requestLine.split(separator: " ")
        guard parts.count >= 2 else { return }
        let request = Request(
            method: String(parts[0]),
            target: String(parts[1]),
            headers: headers,
            body: body
        )
        append(request)
        switch handler(request) {
        case .json(let status, let text):
            write(fd, status: status, headers: ["Content-Type": "application/json"], body: Data(text.utf8))
        case .raw(let status, let headers, let body):
            write(fd, status: status, headers: headers, body: body)
        case .drop:
            break
        case .stall(let seconds):
            usleep(useconds_t(seconds * 1_000_000))
        }
    }

    private func write(_ fd: Int32, status: String, headers: [String: String], body: Data) {
        var head = "HTTP/1.1 \(status)\r\n"
        for (name, value) in headers.sorted(by: { $0.key < $1.key }) {
            head += "\(name): \(value)\r\n"
        }
        head += "Connection: close\r\nContent-Length: \(body.count)\r\n\r\n"
        var wire = Data(head.utf8)
        wire.append(body)
        wire.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return }
            var offset = 0
            while offset < raw.count {
                let sent = send(fd, base.advanced(by: offset), raw.count - offset, 0)
                if sent <= 0 { break }
                offset += sent
            }
        }
    }
}

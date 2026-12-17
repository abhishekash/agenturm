import Foundation
#if os(macOS)
import Darwin
#else
import Glibc
#endif

public enum TokenFileError: Error, Equatable, Sendable {
    case invalid
}

/// Owner-only bearer token policy shared with D-030A/D-030B:
/// a regular non-symlink file owned by the current effective user with no
/// group/other permissions, containing 64 lowercase hex digits and at most
/// one trailing newline. The token bytes are never logged or displayed.
public struct ReadToken: Equatable, Sendable {
    public let value: String

    public var bearerHeader: String {
        "Bearer \(value)"
    }

    public static func load(from path: String) -> Result<ReadToken, TokenFileError> {
        guard !path.isEmpty, path.utf8.count <= 4096 else {
            return .failure(.invalid)
        }
        let flags = O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC
        let fd = open(path, flags)
        guard fd >= 0 else { return .failure(.invalid) }
        defer { _ = close(fd) }

        var info = stat()
        guard fstat(fd, &info) == 0 else { return .failure(.invalid) }
        guard (info.st_mode & mode_t(S_IFMT)) == mode_t(S_IFREG) else {
            return .failure(.invalid)
        }
        guard info.st_uid == geteuid() else { return .failure(.invalid) }
        guard (info.st_mode & mode_t(0o077)) == 0 else { return .failure(.invalid) }

        var bytes: [UInt8] = []
        var buffer = [UInt8](repeating: 0, count: 66)
        while bytes.count <= 65 {
            let count = buffer.withUnsafeMutableBytes { raw -> Int in
                guard let base = raw.baseAddress else { return -1 }
                return read(fd, base, raw.count)
            }
            if count < 0 {
                if errno == EINTR { continue }
                return .failure(.invalid)
            }
            if count == 0 { break }
            bytes.append(contentsOf: buffer[0..<count])
        }
        guard bytes.count <= 65, let text = String(bytes: bytes, encoding: .utf8) else {
            return .failure(.invalid)
        }
        let value = text.hasSuffix("\n") ? String(text.dropLast()) : text
        let scalars = Array(value.utf8)
        guard scalars.count == 64,
              scalars.allSatisfy({ ($0 >= 48 && $0 <= 57) || ($0 >= 97 && $0 <= 102) })
        else {
            return .failure(.invalid)
        }
        return .success(ReadToken(value: value))
    }
}

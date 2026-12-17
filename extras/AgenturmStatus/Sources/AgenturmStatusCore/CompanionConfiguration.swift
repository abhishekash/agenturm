import Foundation

/// Launch-time configuration for the optional user-launched companion.
/// Values are supplied with explicit arguments or environment variables; the
/// token file contents are never stored here.
public struct CompanionConfiguration: Equatable, Sendable {
    public let endpoint: String
    public let tokenFile: String
    public let cockpitBinary: String?
    public let error: String?

    public static let defaultEndpoint = "http://127.0.0.1:4318"

    public static func parse(
        arguments: [String],
        environment: [String: String],
        homeDirectory: String = NSHomeDirectory(),
        isExecutable: (String) -> Bool = { FileManager.default.isExecutableFile(atPath: $0) }
    ) -> CompanionConfiguration {
        var endpoint = environment["AGENTURM_STATUS_ENDPOINT"] ?? defaultEndpoint
        let defaultToken = (homeDirectory as NSString).appendingPathComponent(".config/agenturm/read-token")
        var tokenFile = environment["AGENTURM_STATUS_TOKEN_FILE"] ?? defaultToken
        let explicitCockpit = environment["AGENTURM_COCKPIT_BIN"]
        var cockpitOverride: String?

        var index = 1
        let args = arguments
        while index < args.count {
            let arg = args[index]
            func valueFor(_ flag: String) -> String? {
                if arg == flag {
                    guard index + 1 < args.count else { return nil }
                    index += 1
                    return args[index]
                }
                let prefix = flag + "="
                if arg.hasPrefix(prefix) {
                    return String(arg.dropFirst(prefix.count))
                }
                return nil
            }
            if arg == "--endpoint" || arg.hasPrefix("--endpoint=") {
                guard let value = valueFor("--endpoint"), !value.isEmpty else {
                    return CompanionConfiguration(
                        endpoint: endpoint,
                        tokenFile: tokenFile,
                        cockpitBinary: nil,
                        error: "Missing value for --endpoint."
                    )
                }
                endpoint = value
            } else if arg == "--token-file" || arg.hasPrefix("--token-file=") {
                guard let value = valueFor("--token-file"), !value.isEmpty else {
                    return CompanionConfiguration(
                        endpoint: endpoint,
                        tokenFile: tokenFile,
                        cockpitBinary: nil,
                        error: "Missing value for --token-file."
                    )
                }
                tokenFile = value
            } else if arg == "--agenturm" || arg.hasPrefix("--agenturm=") {
                guard let value = valueFor("--agenturm"), !value.isEmpty else {
                    return CompanionConfiguration(
                        endpoint: endpoint,
                        tokenFile: tokenFile,
                        cockpitBinary: nil,
                        error: "Missing value for --agenturm."
                    )
                }
                cockpitOverride = value
            } else if arg == "--help" || arg == "-h" {
                return CompanionConfiguration(
                    endpoint: endpoint,
                    tokenFile: tokenFile,
                    cockpitBinary: nil,
                    error: "Usage: AgenturmStatus [--endpoint http://127.0.0.1:4318] [--token-file PATH] [--agenturm PATH]"
                )
            } else {
                return CompanionConfiguration(
                    endpoint: endpoint,
                    tokenFile: tokenFile,
                    cockpitBinary: nil,
                    error: "Unknown argument."
                )
            }
            index += 1
        }

        let expandedToken = tokenFile.hasPrefix("~")
            ? (tokenFile as NSString).expandingTildeInPath
            : tokenFile
        var endpointError: String?
        do {
            _ = try StatusEndpoint.parse(endpoint)
        } catch {
            endpointError = "Endpoint must be a literal loopback http:// IP:port."
        }
        let explicit = cockpitOverride ?? explicitCockpit
        let cockpit: String?
        if let explicit {
            cockpit = isExecutable(explicit) ? explicit : nil
        } else {
            let candidates = [
                "/opt/homebrew/bin/agenturm",
                "/usr/local/bin/agenturm",
                (homeDirectory as NSString).appendingPathComponent(".cargo/bin/agenturm"),
                (homeDirectory as NSString).appendingPathComponent(".local/bin/agenturm"),
            ]
            cockpit = candidates.first(where: isExecutable)
        }
        return CompanionConfiguration(
            endpoint: endpoint,
            tokenFile: expandedToken,
            cockpitBinary: cockpit,
            error: endpointError
        )
    }

    public func statusConfiguration() -> StatusConfiguration {
        if let error {
            return StatusConfiguration(disabledReason: error)
        }
        do {
            return try StatusConfiguration(endpoint: endpoint, tokenFile: tokenFile)
        } catch {
            return StatusConfiguration(disabledReason: "Endpoint must be a literal loopback http:// IP:port.")
        }
    }
}

/// Fixed cockpit launch arguments. Only the endpoint and token file path are
/// passed; bearer token contents and prompts are never part of the command.
public struct CockpitCommand: Equatable, Sendable {
    public let executable: String
    public let endpoint: String
    public let tokenFile: String

    public init(executable: String, endpoint: String, tokenFile: String) {
        self.executable = executable
        self.endpoint = endpoint
        self.tokenFile = tokenFile
    }

    public var arguments: [String] {
        [executable, "cockpit", "--endpoint", endpoint, "--token-file", tokenFile]
    }

    public var shellCommand: String {
        arguments.map(Self.shellQuote).joined(separator: " ")
    }

    public static func shellQuote(_ argument: String) -> String {
        "'" + argument.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }
}

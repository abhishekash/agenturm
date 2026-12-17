import Foundation
import AgenturmStatusCore

enum CockpitLaunchError: Error {
    case notExecutable
    case launchFailed
}

/// Opens a Terminal window for `agenturm cockpit` using a fixed AppleScript
/// whose only dynamic value is passed as argv and is already POSIX-quoted by
/// CockpitCommand. Token bytes and prompt content are never passed.
final class CockpitLauncher {
    private var process: Process?

    private let script = """
    on run argv
      if (do shell script "/bin/launchctl managername") is not "Aqua" then error "no graphical session" number -10810
      tell application "Terminal"
        activate
        do script (item 1 of argv)
      end tell
    end run
    """

    func open(_ command: CockpitCommand) -> Result<Void, CockpitLaunchError> {
        guard FileManager.default.isExecutableFile(atPath: command.executable) else {
            return .failure(.notExecutable)
        }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/osascript")
        process.arguments = ["-e", script, command.shellCommand]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
            self.process = process
            return .success(())
        } catch {
            return .failure(.launchFailed)
        }
    }

    func cancel() {
        if let process, process.isRunning {
            process.terminate()
        }
        process = nil
    }
}

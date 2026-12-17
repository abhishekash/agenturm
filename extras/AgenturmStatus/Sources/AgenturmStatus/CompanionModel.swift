import AppKit
import Foundation
import AgenturmStatusCore

/// Display-only companion model. D-026 remains the sole notification owner:
/// this model never requests notification permission, sends banners, or writes
/// delivery claims, so it cannot produce duplicate alerts. It never launches
/// or stops the D-020 collector and never opens SQLite.
final class CompanionModel: ObservableObject {
    @Published private(set) var state: StatusState = .connecting
    @Published private(set) var actionMessage: String?

    let configuration: CompanionConfiguration
    private let client: StatusClient
    private let launcher = CockpitLauncher()
    private var sleepObserver: NSObjectProtocol?
    private var wakeObserver: NSObjectProtocol?
    private var started = false
    private var shutDown = false

    private lazy var poller: StatusPoller = {
        StatusPoller(
            fetcher: self.client,
            callbackQueue: .main,
            onState: { [weak self] state in
                self?.state = state
            }
        )
    }()

    init(configuration: CompanionConfiguration = .parse(
        arguments: CommandLine.arguments,
        environment: ProcessInfo.processInfo.environment
    )) {
        self.configuration = configuration
        self.client = StatusClient(configuration: configuration.statusConfiguration())
    }

    var canOpenCockpit: Bool {
        configuration.cockpitBinary != nil
    }

    func start() {
        guard !started, !shutDown else { return }
        started = true
        let workspace = NSWorkspace.shared.notificationCenter
        sleepObserver = workspace.addObserver(
            forName: NSWorkspace.willSleepNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.poller.setSuspended(true)
        }
        wakeObserver = workspace.addObserver(
            forName: NSWorkspace.didWakeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            self.poller.setSuspended(false)
            self.poller.refreshNow()
        }
        poller.start()
    }

    func menuOpened() {
        guard !shutDown else { return }
        poller.setMenuOpen(true)
        poller.refreshNow()
    }

    func menuClosed() {
        guard !shutDown else { return }
        poller.setMenuOpen(false)
    }

    func refresh() {
        guard !shutDown else { return }
        actionMessage = nil
        poller.refreshNow()
    }

    func openCockpit() {
        guard !shutDown else { return }
        guard let executable = configuration.cockpitBinary else {
            actionMessage = "Set --agenturm to the Agenturm executable to open the cockpit."
            return
        }
        let command = CockpitCommand(
            executable: executable,
            endpoint: configuration.endpoint,
            tokenFile: configuration.tokenFile
        )
        switch launcher.open(command) {
        case .success:
            actionMessage = nil
        case .failure(.notExecutable):
            actionMessage = "The configured Agenturm executable is unavailable."
        case .failure:
            actionMessage = "Could not open Terminal for the cockpit."
        }
    }

    func quit() {
        NSApplication.shared.terminate(nil)
    }

    func shutdown() {
        guard !shutDown else { return }
        shutDown = true
        poller.stop()
        client.cancel()
        launcher.cancel()
        let workspace = NSWorkspace.shared.notificationCenter
        if let sleepObserver { workspace.removeObserver(sleepObserver) }
        if let wakeObserver { workspace.removeObserver(wakeObserver) }
        sleepObserver = nil
        wakeObserver = nil
    }
}

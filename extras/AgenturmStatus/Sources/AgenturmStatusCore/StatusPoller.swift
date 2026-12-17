import Foundation

/// Single-flight polling loop separated from SwiftUI for headless tests.
/// It stops scheduling new work while suspended, supports an immediate manual
/// refresh, backs off after failures, and cancels/joins its in-flight request
/// when `stop()` is called at quit.
public final class StatusPoller {
    public typealias StateHandler = (StatusState) -> Void

    private let fetcher: StatusFetching
    private let policy: PollingPolicy
    private let callbackQueue: DispatchQueue
    private let onState: StateHandler
    private let queue = DispatchQueue(label: "dev.agenturm.status.poller")
    private let condition = NSCondition()

    private var started = false
    private var running = false
    private var stopped = false
    private var suspended = false
    private var isMenuOpen = false
    private var refreshRequested = false
    private var failureCount = 0
    private var lastState: StatusState = .connecting

    public init(
        fetcher: StatusFetching,
        policy: PollingPolicy = PollingPolicy(),
        callbackQueue: DispatchQueue = .main,
        onState: @escaping StateHandler
    ) {
        self.fetcher = fetcher
        self.policy = policy
        self.callbackQueue = callbackQueue
        self.onState = onState
    }

    public func start() {
        condition.lock()
        guard !started, !stopped else {
            condition.unlock()
            return
        }
        started = true
        running = true
        condition.unlock()
        queue.async { [weak self] in
            self?.runLoop()
        }
    }

    public func setMenuOpen(_ open: Bool) {
        condition.lock()
        if isMenuOpen != open {
            isMenuOpen = open
            condition.broadcast()
        }
        condition.unlock()
    }

    public func setSuspended(_ suspended: Bool) {
        condition.lock()
        if self.suspended != suspended {
            self.suspended = suspended
            condition.broadcast()
        }
        condition.unlock()
    }

    public func refreshNow() {
        condition.lock()
        guard !stopped else {
            condition.unlock()
            return
        }
        refreshRequested = true
        condition.broadcast()
        condition.unlock()
    }

    public func stop() {
        condition.lock()
        if stopped {
            condition.unlock()
            return
        }
        stopped = true
        refreshRequested = false
        condition.broadcast()
        condition.unlock()

        fetcher.cancel()

        condition.lock()
        let limit = Date().addingTimeInterval(2.0)
        while running && Date() < limit {
            if !condition.wait(until: limit) {
                break
            }
        }
        condition.unlock()
    }

    private func runLoop() {
        var waitForInterval = false
        runLoop: while true {
            condition.lock()
            while suspended && !stopped {
                condition.wait()
            }
            if stopped {
                condition.unlock()
                break runLoop
            }

            if waitForInterval {
                var currentMenu = isMenuOpen
                guard var delay = policy.nextDelay(
                    for: lastState,
                    isMenuOpen: currentMenu,
                    consecutiveFailures: failureCount,
                    isSuspended: suspended
                ) else {
                    condition.unlock()
                    waitForInterval = false
                    continue runLoop
                }
                var deadline = Date().addingTimeInterval(delay)
                var shouldFetch = false
                while true {
                    if stopped {
                        condition.unlock()
                        break runLoop
                    }
                    if suspended {
                        break
                    }
                    if refreshRequested {
                        refreshRequested = false
                        shouldFetch = true
                        break
                    }
                    if currentMenu != isMenuOpen {
                        currentMenu = isMenuOpen
                        if let next = policy.nextDelay(
                            for: lastState,
                            isMenuOpen: currentMenu,
                            consecutiveFailures: failureCount,
                            isSuspended: suspended
                        ) {
                            delay = next
                            deadline = Date().addingTimeInterval(delay)
                        }
                    }
                    if !condition.wait(until: deadline) {
                        if !stopped && !suspended && !refreshRequested {
                            shouldFetch = true
                        }
                        break
                    }
                }
                if !shouldFetch {
                    condition.unlock()
                    waitForInterval = false
                    continue runLoop
                }
            }
            condition.unlock()

            let state = fetcher.fetch()

            condition.lock()
            if stopped {
                condition.unlock()
                break runLoop
            }
            if state.isSuccess {
                failureCount = 0
            } else {
                failureCount += 1
            }
            lastState = state
            condition.unlock()

            callbackQueue.async { [weak self] in
                self?.onState(state)
            }
            waitForInterval = true
        }
        condition.lock()
        running = false
        condition.broadcast()
        condition.unlock()
    }
}

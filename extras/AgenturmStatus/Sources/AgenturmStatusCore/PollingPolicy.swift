import Foundation

/// Bounded polling cadence and exponential reconnect backoff.
public struct PollingPolicy: Equatable, Sendable {
    public let activeInterval: TimeInterval
    public let idleInterval: TimeInterval
    public let baseBackoff: TimeInterval
    public let maxBackoff: TimeInterval

    public init(
        activeInterval: TimeInterval = 5,
        idleInterval: TimeInterval = 30,
        baseBackoff: TimeInterval = 2,
        maxBackoff: TimeInterval = 60
    ) {
        let floor: TimeInterval = 0.05
        let boundedMax = max(maxBackoff, floor)
        self.activeInterval = min(max(activeInterval, floor), boundedMax)
        self.idleInterval = min(max(idleInterval, floor), boundedMax)
        self.maxBackoff = boundedMax
        self.baseBackoff = min(max(baseBackoff, floor), boundedMax)
    }

    /// Returns nil while suspended (sleep/idle-suspended). Successful states
    /// poll at the active cadence while the menu is open and the slower idle
    /// cadence otherwise. Failures back off exponentially and are clamped.
    public func nextDelay(
        for state: StatusState,
        isMenuOpen: Bool,
        consecutiveFailures: Int,
        isSuspended: Bool
    ) -> TimeInterval? {
        if isSuspended {
            return nil
        }
        if state.isSuccess {
            return min(max(isMenuOpen ? activeInterval : idleInterval, 0.05), maxBackoff)
        }
        let failures = max(1, consecutiveFailures)
        let exponent = min(failures - 1, 16)
        let scaled = baseBackoff * pow(2.0, Double(exponent))
        return min(max(scaled, 0.05), maxBackoff)
    }
}

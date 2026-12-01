// swift-tools-version: 5.9
import PackageDescription

// QA-only AppKit host; the shipped Rust application does not depend on SwiftTerm.
let package = Package(
    name: "MacCockpitCapture", platforms: [.macOS(.v13)],
    dependencies: [.package(url: "https://github.com/migueldeicaza/SwiftTerm.git",
                            revision: "5d14406844143538cd8f8851d2d8a67c1fe443e5")], // v1.20.0
    targets: [.executableTarget(name: "MacCockpitCapture", dependencies: [
        .product(name: "SwiftTerm", package: "SwiftTerm")
    ], path: "Sources")]
)

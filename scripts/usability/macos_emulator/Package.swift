// swift-tools-version: 5.9
import PackageDescription

// QA-only AppKit host; the shipped Rust application does not depend on SwiftTerm.
let package = Package(
    name: "MacCockpitCapture", platforms: [.macOS(.v13)],
    dependencies: [.package(url: "https://github.com/migueldeicaza/SwiftTerm.git",
                            revision: "5c83a9d214e7354697624c11deb4e488bdcfabad")], // v1.10.1
    targets: [.executableTarget(name: "MacCockpitCapture", dependencies: [
        .product(name: "SwiftTerm", package: "SwiftTerm")
    ], path: "Sources")]
)

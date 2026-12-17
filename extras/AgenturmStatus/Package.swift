// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "AgenturmStatus",
    platforms: [.macOS(.v13)],
    products: [
        .library(name: "AgenturmStatusCore", targets: ["AgenturmStatusCore"]),
        .executable(name: "AgenturmStatus", targets: ["AgenturmStatus"]),
    ],
    targets: [
        .target(
            name: "AgenturmStatusCore",
            path: "Sources/AgenturmStatusCore"
        ),
        .executableTarget(
            name: "AgenturmStatus",
            dependencies: ["AgenturmStatusCore"],
            path: "Sources/AgenturmStatus"
        ),
        .testTarget(
            name: "AgenturmStatusCoreTests",
            dependencies: ["AgenturmStatusCore"],
            path: "Tests/AgenturmStatusCoreTests"
        ),
    ]
)

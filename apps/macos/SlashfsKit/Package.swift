// swift-tools-version: 6.0

import PackageDescription

// The App's logic: the module that runs the CLI, and the state model above it. The App
// target in project.yml holds only the SwiftUI views and depends on this package.
let package = Package(
    name: "SlashfsKit",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "SlashfsKit", targets: ["SlashfsKit"]),
    ],
    targets: [
        .target(name: "SlashfsKit"),
        .testTarget(name: "SlashfsKitTests", dependencies: ["SlashfsKit"]),
    ]
)

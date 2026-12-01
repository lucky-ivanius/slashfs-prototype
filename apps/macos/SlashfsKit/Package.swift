// swift-tools-version: 6.0

import PackageDescription

let package = Package(
    name: "SlashfsKit",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "SlashfsKit", targets: ["SlashfsKit", "SlashfsFFI"]),
    ],
    targets: [
        .binaryTarget(name: "SlashfsFFIRust", path: "Frameworks/SlashfsFFI.xcframework"),
        .target(
            name: "SlashfsFFI",
            dependencies: ["SlashfsFFIRust"],
            linkerSettings: [
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration"),
            ]
        ),
        .target(name: "SlashfsKit", dependencies: ["SlashfsFFI"]),
        .testTarget(name: "SlashfsKitTests", dependencies: ["SlashfsKit"]),
    ]
)

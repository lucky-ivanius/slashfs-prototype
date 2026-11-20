// swift-tools-version: 6.0

import PackageDescription

// The app's logic, below its SwiftUI views:
// - SlashfsFFI: the Swift bindings to slashfs-ffi and the XCFramework they call, both
//   written by scripts/build-rust.sh and not committed.
// - SlashfsKit: the `SlashfsClient` protocol the generated `Client` conforms to, and the
//   menu model, which depends only on that protocol so its tests can use a fake.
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
                // What the Rust code calls: the Keychain and TLS certificate checks.
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration"),
            ]
        ),
        .target(name: "SlashfsKit", dependencies: ["SlashfsFFI"]),
        .testTarget(name: "SlashfsKitTests", dependencies: ["SlashfsKit"]),
    ]
)

import Foundation
import SlashfsKit

extension Network {
    /// The network this build of the App works on: Galileo for debug builds, mainnet for
    /// release builds. There is no picker (ADR-0013).
    static var thisBuild: Network {
        #if DEBUG
            .galileo
        #else
            .mainnet
        #endif
    }
}

extension URL {
    /// The `slashfs` CLI inside this App's bundle, next to the App's own executable.
    static var bundledCLI: URL {
        Bundle.main.bundleURL.appending(path: "Contents/MacOS/slashfs")
    }
}

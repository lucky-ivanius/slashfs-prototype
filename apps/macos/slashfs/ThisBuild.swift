import AppKit
import Foundation
import Security
import SlashfsKit

extension MenuModel {
    /// The model over this build's Client, or one that says why there is none.
    static func forThisBuild() -> MenuModel {
        do {
            let client = try Client(config: ThisBuild.clientConfig())
            return MenuModel(
                client: client, toggles: DefaultsMountToggles(),
                progress: DefaultsOnboardingProgress(),
                launchAtLogin: LaunchAgent.setup(),
                notify: Notifications.post,
                ownerCheck: DeviceOwnerCheck(),
                copy: Pasteboard.copyConcealed
            ) { url in
                // A web page opens in the default browser and a mounted Drive in Finder. A
                // Mac with no browser shows its own alert.
                _ = NSWorkspace.shared.open(url)
            }
        } catch {
            return MenuModel(unavailable: error)
        }
    }
}

/// What this build of the app is fixed to.
enum ThisBuild {
    /// Galileo for Debug builds, mainnet for Release builds. There is no picker (ADR-0013).
    static var network: Network {
        #if DEBUG
            .galileo
        #else
            .mainnet
        #endif
    }

    /// The Client's setup: this build's network, and its own keychain access group, from
    /// its entitlements. With one, the Master Key is a synchronizable item that iCloud
    /// Keychain carries to the user's other Macs. A Debug build signed ad hoc has none, so
    /// the Client keeps its secrets in the login keychain, which doesn't sync; a Release
    /// build must have one.
    static func clientConfig() throws -> ClientConfig {
        guard let bundleID = Bundle.main.bundleIdentifier else {
            throw ClientError.Failed(detail: "the app has no bundle ID")
        }
        let accessGroup = keychainAccessGroup()
        #if !DEBUG
            guard accessGroup != nil else {
                throw ClientError.Failed(
                    detail: "this build has no keychain access group: sign it with a team")
            }
        #endif
        return ClientConfig(
            network: network, keychainAccessGroup: accessGroup,
            keychainServicePrefix: bundleID)
    }

    /// The first keychain access group the app is signed with, which is its own.
    private static func keychainAccessGroup() -> String? {
        guard let task = SecTaskCreateFromSelf(nil),
            let groups = SecTaskCopyValueForEntitlement(
                task, "keychain-access-groups" as CFString, nil) as? [String]
        else { return nil }
        return groups.first
    }
}

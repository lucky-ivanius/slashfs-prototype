import AppKit
import Foundation
import Security
import SlashfsKit

extension MenuModel {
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
                _ = NSWorkspace.shared.open(url)
            }
        } catch {
            return MenuModel(unavailable: error)
        }
    }
}

enum ThisBuild {
    static var network: Network {
        #if DEBUG
            .testnet
        #else
            .mainnet
        #endif
    }

    /// With the app's own keychain access group, iCloud Keychain syncs the Master Key. An ad hoc
    /// Debug build has none and uses the login keychain. A Release build must have one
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

    private static func keychainAccessGroup() -> String? {
        guard let task = SecTaskCreateFromSelf(nil),
            let groups = SecTaskCopyValueForEntitlement(
                task, "keychain-access-groups" as CFString, nil) as? [String]
        else { return nil }
        return groups.first
    }
}

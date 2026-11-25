import AppKit
import LocalAuthentication
import SlashfsKit

/// Asks for the Mac's login password or Touch ID before the Recovery Key shows (SPEC §5.8).
/// macOS words the prompt as "“slashfs” is trying to <reason>."
@MainActor
final class DeviceOwnerCheck: OwnerCheck {
    func confirm(reason: String) async throws -> Bool {
        let context = LAContext()
        var unavailable: NSError?
        guard context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &unavailable) else {
            throw ClientError.Failed(
                detail: unavailable?.localizedDescription ?? "this Mac can't ask for its password")
        }
        return try await withCheckedThrowingContinuation { continuation in
            context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason) { ok, error in
                switch (error as? LAError)?.code {
                case nil where ok:
                    continuation.resume(returning: true)
                case .userCancel?, .appCancel?, .systemCancel?, .userFallback?:
                    continuation.resume(returning: false)
                default:
                    continuation.resume(
                        throwing: ClientError.Failed(
                            detail: error?.localizedDescription ?? "the Mac didn't confirm who you are"))
                }
            }
        }
    }
}

/// The general pasteboard, as Copy fills it with the Recovery Key.
enum Pasteboard {
    /// Puts `text` on the pasteboard, marked concealed so that clipboard managers that honour
    /// the marker keep no history of it.
    static func copyConcealed(_ text: String) {
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        let item = NSPasteboardItem()
        item.setString(text, forType: .string)
        item.setString("", forType: NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType"))
        pasteboard.writeObjects([item])
    }
}

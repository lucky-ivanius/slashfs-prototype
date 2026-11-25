import AppKit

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

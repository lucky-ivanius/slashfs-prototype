// Prints the owner of every on-screen window, one per line, so a test can spot the
// "Server connections interrupted" dialog appearing. Owner names need no Screen Recording grant;
// window titles are printed only when the calling app has that grant.
// Usage: swift windows.swift
import CoreGraphics

let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
for w in list {
    let owner = w[kCGWindowOwnerName as String] as? String ?? "?"
    let title = w[kCGWindowName as String] as? String ?? ""
    let layer = w[kCGWindowLayer as String] as? Int ?? 0
    let b = w[kCGWindowBounds as String] as? [String: Any] ?? [:]
    let id = w[kCGWindowNumber as String] as? Int ?? 0
    print("\(owner)\tlayer=\(layer)\t\(b["Width"] ?? 0)x\(b["Height"] ?? 0)@\(b["X"] ?? 0),\(b["Y"] ?? 0)\tid=\(id)\t\(title)")
}

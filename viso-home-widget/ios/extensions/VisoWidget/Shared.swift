// What the app and the widget extension share: the records the app writes
// for a widget and the attributes of a Live Activity. The app's half
// (`apple/App.swift`) is compiled with this file, and so is the extension.

import Foundation

#if canImport(ActivityKit)
import ActivityKit
#endif

/// One entry of a widget's timeline, as the app writes it: what the widget
/// shows from `at` (milliseconds from the epoch) on. `image` names a file
/// in the app group's `VisoWidget` directory; colors are `#RRGGBBAA`.
struct VisoWidgetEntry: Codable {
    var at: Double
    var title: String?
    var value: String?
    var subtitle: String?
    var image: String?
    var background: String?
    var foreground: String?
    var link: String?
}

/// Where the app keeps what its widgets show: in the app group Viso names
/// (`VisoAppGroup` in each one's Info.plist), each kind's entries under
/// `viso.widget.<kind>`, their pictures in the group's `VisoWidget/`.
enum VisoWidgetStore {
    static var group: String? {
        Bundle.main.object(forInfoDictionaryKey: "VisoAppGroup") as? String
    }

    static func key(_ kind: String) -> String { "viso.widget.\(kind)" }

    static var defaults: UserDefaults? { group.flatMap { UserDefaults(suiteName: $0) } }

    static var pictures: URL? {
        group
            .flatMap { FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: $0) }?
            .appendingPathComponent("VisoWidget", isDirectory: true)
    }

    /// The entries of `kind`, in instant order.
    static func entries(_ kind: String) -> [VisoWidgetEntry] {
        guard let data = defaults?.data(forKey: key(kind)),
            let entries = try? JSONDecoder().decode([VisoWidgetEntry].self, from: data)
        else { return [] }
        return entries.sorted { $0.at < $1.at }
    }
}

/// `#RRGGBBAA` (or `#RRGGBB`) as red, green, blue and alpha from 0 to 1.
func visoRGBA(_ hex: String?) -> (Double, Double, Double, Double)? {
    guard var digits = hex, digits.hasPrefix("#") else { return nil }
    digits.removeFirst()
    if digits.count == 6 { digits += "FF" }
    guard digits.count == 8, let value = UInt32(digits, radix: 16) else { return nil }
    let part = { (shift: UInt32) in Double((value >> shift) & 0xFF) / 255 }
    return (part(24), part(16), part(8), part(0))
}

#if canImport(ActivityKit)
/// A Live Activity's attributes: its name, fixed, and what it shows now.
@available(iOS 16.1, *)
struct VisoActivityAttributes: ActivityAttributes {
    struct ContentState: Codable, Hashable {
        var title: String
        var value: String?
        var subtitle: String?
        var progress: Double?
        /// When it ends, in milliseconds from the epoch: a clock counts
        /// down to it.
        var ends: Double?
        var tint: String?
        var link: String?
    }

    var name: String
}
#endif

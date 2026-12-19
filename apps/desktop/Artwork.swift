import AppKit

public enum Artwork {
    // Packaged apps keep the SwiftPM bundle inside Contents/Resources.
    private static let resources = Bundle.main.url(
        forResource: "QuickmoteDesktop_QuickmoteDesktop", withExtension: "bundle"
    ).flatMap(Bundle.init(url:)) ?? Bundle.module

    public static let logo = image("Quickmote")
    public static let display = image("Display")
    public static let offline = image("Offline")
    public static let pairing = image("Pairing")

    private static func image(_ name: String) -> NSImage {
        guard let path = resources.url(forResource: name, withExtension: "svg", subdirectory: "Artwork"),
              let image = NSImage(contentsOf: path) else {
            return NSImage(named: NSImage.computerName) ?? NSImage()
        }
        return image
    }

    private static let colors: [String: [NSColor]] = {
        guard let url = resources.url(forResource: "Palette", withExtension: "json", subdirectory: "Artwork"),
              let data = try? Data(contentsOf: url),
              let palette = try? JSONDecoder().decode([String: [String]].self, from: data)
        else { return [:] }
        return palette.mapValues { pair in
            pair.compactMap { hex in
                guard let rgb = UInt32(hex.dropFirst(), radix: 16) else { return nil }
                return NSColor(srgbRed: CGFloat(rgb >> 16) / 255,
                               green: CGFloat((rgb >> 8) & 255) / 255,
                               blue: CGFloat(rgb & 255) / 255, alpha: 1)
            }
        }
    }()

    public static func color(_ name: String) -> NSColor {
        guard let pair = colors[name], pair.count == 2 else { return .labelColor }
        return NSColor(name: nil) { appearance in
            pair[appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua ? 1 : 0]
        }
    }
}

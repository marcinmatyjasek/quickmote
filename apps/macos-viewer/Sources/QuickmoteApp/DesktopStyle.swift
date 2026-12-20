import QuickmoteDesktop
import SwiftUI

enum Desktop {
    static let canvas = Color(nsColor: Artwork.color("canvas"))
    static let sidebar = Color(nsColor: Artwork.color("sidebar"))
    static let surface = Color(nsColor: Artwork.color("surface"))
    static let line = Color(nsColor: Artwork.color("line"))
    static let ink = Color(nsColor: Artwork.color("ink"))
    static let muted = Color(nsColor: Artwork.color("muted"))
    static let hover = Color(nsColor: Artwork.color("hover"))
    static let selected = Color(nsColor: Artwork.color("selected"))
    static let accent = Color(nsColor: Artwork.color("accent"))
    static let primary = Color(nsColor: Artwork.color("primary"))
    static let soft = Color(nsColor: Artwork.color("soft"))
    static let green = Color(nsColor: Artwork.color("green"))
    static let dot = Color(nsColor: Artwork.color("dot"))
    static let star = Color(nsColor: Artwork.color("star"))
    static let danger = Color(nsColor: Artwork.color("danger"))
    static let dangerSoft = Color(nsColor: Artwork.color("dangerSoft"))
}

extension View {
    func desktopPanel(radius: CGFloat = 12, border: Color = Desktop.line) -> some View {
        background(Desktop.surface, in: RoundedRectangle(cornerRadius: radius))
            .overlay(RoundedRectangle(cornerRadius: radius).strokeBorder(border))
    }
}

struct DesktopButton: ButtonStyle {
    enum Kind { case primary, secondary, connect, disconnect, icon }
    let kind: Kind
    @Environment(\.isEnabled) private var enabled
    @State private var hovered = false

    init(_ kind: Kind) { self.kind = kind }

    private var colors: (Color, Color) {
        if !enabled { return (Desktop.muted, Desktop.sidebar) }
        switch kind {
        case .primary: return (.white, Desktop.primary)
        case .secondary: return (Desktop.ink, Desktop.surface)
        case .connect: return (Desktop.accent, Desktop.soft)
        case .disconnect: return (Desktop.danger, Desktop.dangerSoft)
        case .icon: return (Desktop.muted, .clear)
        }
    }

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.system(size: 13, weight: .semibold))
            .lineLimit(1)
            .foregroundStyle(colors.0)
            .padding(.horizontal, kind == .icon ? 0 : 12)
            .frame(height: kind == .primary ? 36 : 32)
            .background(colors.1)
            .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(kind == .secondary ? Desktop.line : .clear))
            .overlay(Desktop.ink.opacity(configuration.isPressed ? 0.13 : (hovered && enabled ? 0.06 : 0)))
            .clipShape(RoundedRectangle(cornerRadius: 8))
            .contentShape(Rectangle())
            .onHover { hovered = $0 }
    }
}

/// A compact two-choice control for language and availability filters.
struct DesktopChoice: View {
    let labels: [String]
    let selection: Int
    let select: (Int) -> Void

    var body: some View {
        HStack(spacing: 0) {
            ForEach(labels.indices, id: \.self) { i in
                Button { select(i) } label: {
                    Text(labels[i])
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundColor(selection == i ? Desktop.ink : Desktop.muted)
                        .padding(.horizontal, 10)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .background(selection == i ? Desktop.surface : Color.clear, in: RoundedRectangle(cornerRadius: 6))
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(selection == i ? .isSelected : [])
            }
        }
        .padding(3)
        .background(Desktop.hover, in: RoundedRectangle(cornerRadius: 9))
    }
}

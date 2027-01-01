import AppKit
import QuickmoteAppCore
import SwiftUI

/// Unmistakable rounded squircle application badge with category SF Symbol (or 1-letter monogram)
/// and an optional crisp green status dot when the remote application is running.
struct AppIconBadge: View {
    let name: String
    let appId: String
    var running: Bool = false
    var size: CGFloat = 32

    private var style: AppBadgeStyle {
        AppBadgeStyle.resolve(name: name, appId: appId)
    }

    private var palette: (foreground: Color, background: Color, border: Color) {
        Self.colors(for: style.tint)
    }

    private var cornerRadius: CGFloat {
        max(6, (size * 0.26).rounded())
    }

    var body: some View {
        let colors = palette
        ZStack(alignment: .bottomTrailing) {
            ZStack {
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .fill(colors.background)
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .strokeBorder(colors.border, lineWidth: 1)

                if let symbolName = style.symbolName {
                    Image(systemName: symbolName)
                        .font(.system(size: size * 0.47, weight: .semibold))
                        .foregroundStyle(colors.foreground)
                } else {
                    Text(style.monogram)
                        .font(.system(size: size * 0.48, weight: .bold, design: .rounded))
                        .foregroundStyle(colors.foreground)
                }
            }
            .frame(width: size, height: size)

            if running {
                let dotSize = max(7, (size * 0.28).rounded())
                Circle()
                    .fill(Desktop.dot)
                    .frame(width: dotSize, height: dotSize)
                    .overlay(
                        Circle()
                            .strokeBorder(Desktop.surface, lineWidth: 1.5)
                    )
                    .offset(x: 2, y: 2)
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }

    private static func adaptiveColor(
        light: (CGFloat, CGFloat, CGFloat),
        dark: (CGFloat, CGFloat, CGFloat),
        alpha: CGFloat = 1.0
    ) -> Color {
        Color(nsColor: NSColor(name: nil) { appearance in
            let isDark = appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
            let rgb = isDark ? dark : light
            return NSColor(srgbRed: rgb.0, green: rgb.1, blue: rgb.2, alpha: alpha)
        })
    }

    private static func colors(for tint: AppBadgeTint) -> (foreground: Color, background: Color, border: Color) {
        switch tint {
        case .blue:
            return (
                foreground: adaptiveColor(light: (0.11, 0.41, 0.87), dark: (0.43, 0.69, 1.0)),
                background: adaptiveColor(light: (0.14, 0.46, 0.95), dark: (0.32, 0.58, 1.0), alpha: 0.16),
                border: adaptiveColor(light: (0.14, 0.46, 0.95), dark: (0.45, 0.70, 1.0), alpha: 0.28)
            )
        case .indigo:
            return (
                foreground: adaptiveColor(light: (0.31, 0.28, 0.84), dark: (0.61, 0.60, 1.0)),
                background: adaptiveColor(light: (0.35, 0.32, 0.90), dark: (0.50, 0.48, 1.0), alpha: 0.16),
                border: adaptiveColor(light: (0.35, 0.32, 0.90), dark: (0.62, 0.60, 1.0), alpha: 0.28)
            )
        case .slate:
            return (
                foreground: adaptiveColor(light: (0.27, 0.33, 0.42), dark: (0.75, 0.81, 0.89)),
                background: adaptiveColor(light: (0.30, 0.36, 0.46), dark: (0.62, 0.69, 0.79), alpha: 0.15),
                border: adaptiveColor(light: (0.30, 0.36, 0.46), dark: (0.70, 0.77, 0.86), alpha: 0.26)
            )
        case .teal:
            return (
                foreground: adaptiveColor(light: (0.05, 0.50, 0.55), dark: (0.32, 0.82, 0.86)),
                background: adaptiveColor(light: (0.07, 0.56, 0.61), dark: (0.22, 0.75, 0.80), alpha: 0.16),
                border: adaptiveColor(light: (0.07, 0.56, 0.61), dark: (0.35, 0.82, 0.86), alpha: 0.28)
            )
        case .orange:
            return (
                foreground: adaptiveColor(light: (0.78, 0.39, 0.05), dark: (1.0, 0.67, 0.30)),
                background: adaptiveColor(light: (0.90, 0.48, 0.08), dark: (1.0, 0.60, 0.20), alpha: 0.16),
                border: adaptiveColor(light: (0.90, 0.48, 0.08), dark: (1.0, 0.67, 0.30), alpha: 0.28)
            )
        case .purple:
            return (
                foreground: adaptiveColor(light: (0.53, 0.24, 0.82), dark: (0.79, 0.56, 1.0)),
                background: adaptiveColor(light: (0.58, 0.28, 0.88), dark: (0.70, 0.46, 1.0), alpha: 0.16),
                border: adaptiveColor(light: (0.58, 0.28, 0.88), dark: (0.79, 0.56, 1.0), alpha: 0.28)
            )
        case .green:
            return (
                foreground: adaptiveColor(light: (0.11, 0.53, 0.28), dark: (0.38, 0.84, 0.54)),
                background: adaptiveColor(light: (0.13, 0.60, 0.32), dark: (0.28, 0.76, 0.46), alpha: 0.16),
                border: adaptiveColor(light: (0.13, 0.60, 0.32), dark: (0.38, 0.84, 0.54), alpha: 0.28)
            )
        case .coral:
            return (
                foreground: adaptiveColor(light: (0.79, 0.23, 0.34), dark: (1.0, 0.52, 0.60)),
                background: adaptiveColor(light: (0.86, 0.27, 0.39), dark: (0.98, 0.44, 0.53), alpha: 0.16),
                border: adaptiveColor(light: (0.86, 0.27, 0.39), dark: (1.0, 0.52, 0.60), alpha: 0.28)
            )
        }
    }
}

/// Compact capsule tags displaying up to 2 workspace memberships plus an optional `+N` overflow pill.
struct WorkspacePillsStrip: View {
    let workspaces: [WorkspaceSummary]
    var maxVisible: Int = 2

    var body: some View {
        if !workspaces.isEmpty {
            let visible = Array(workspaces.prefix(maxVisible))
            let overflowCount = max(0, workspaces.count - visible.count)
            let allNames = workspaces.map(\.name).joined(separator: ", ")

            HStack(spacing: 5) {
                ForEach(visible) { workspace in
                    HStack(spacing: 4) {
                        Image(systemName: "rectangle.3.group")
                            .font(.system(size: 9, weight: .semibold))
                        Text(workspace.name)
                            .font(.system(size: 11, weight: .medium))
                            .lineLimit(1)
                    }
                    .foregroundStyle(Desktop.accent)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 3)
                    .background(Desktop.soft, in: Capsule())
                    .frame(maxWidth: 120)
                }
                if overflowCount > 0 {
                    Text("+\(overflowCount)")
                        .font(.system(size: 11, weight: .semibold))
                        .monospacedDigit()
                        .foregroundStyle(Desktop.muted)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 3)
                        .background(Desktop.hover, in: Capsule())
                }
            }
            .help(allNames)
        }
    }
}

/// Lightweight wrapping flow layout (macOS 13+) for compact workspace app target chips.
struct FlowLayout: Layout {
    var horizontalSpacing: CGFloat = 8
    var verticalSpacing: CGFloat = 8

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let maxWidth = proposal.width ?? .infinity
        var currentX: CGFloat = 0
        var currentY: CGFloat = 0
        var lineHeight: CGFloat = 0
        var usedWidth: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if currentX > 0 && currentX + size.width > maxWidth {
                currentX = 0
                currentY += lineHeight + verticalSpacing
                lineHeight = 0
            }
            usedWidth = max(usedWidth, currentX + size.width)
            currentX += size.width + horizontalSpacing
            lineHeight = max(lineHeight, size.height)
        }
        return CGSize(width: min(usedWidth, maxWidth), height: currentY + lineHeight)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var currentX = bounds.minX
        var currentY = bounds.minY
        var lineHeight: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if currentX > bounds.minX && currentX + size.width > bounds.maxX {
                currentX = bounds.minX
                currentY += lineHeight + verticalSpacing
                lineHeight = 0
            }
            subview.place(
                at: CGPoint(x: currentX, y: currentY),
                anchor: .topLeading,
                proposal: ProposedViewSize(size)
            )
            currentX += size.width + horizontalSpacing
            lineHeight = max(lineHeight, size.height)
        }
    }
}

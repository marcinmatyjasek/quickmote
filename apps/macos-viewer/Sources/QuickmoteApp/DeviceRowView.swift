import QuickmoteAppCore
import QuickmoteDesktop
import SwiftUI

struct DeviceRowView: View {
    let device: DeviceEntry
    let isConnected: Bool
    let waiting: String?
    let networkOnly: String
    let s: AppStrings
    let onConnect: () -> Void
    let onDisconnect: () -> Void
    let onPair: () -> Void
    let onToggleFavorite: () -> Void
    let onCopy: (String) -> Void
    let onEditPermissions: () -> Void
    let onRevoke: () -> Void

    private var route: String {
        switch device.connectionType.lowercased() {
        case "direct": return s.directBadge
        case "relayed", "relay": return s.relayedBadge
        case "manual": return s.manualBadge
        default: return device.connectionType
        }
    }

    var body: some View {
        HStack(spacing: 12) {
            Image(nsImage: device.online || isConnected ? Artwork.display : Artwork.offline)
                .resizable().frame(width: 46, height: 38)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 5) {
                Text(device.name).lineLimit(1).font(.system(size: 15, weight: .semibold))
                Text([device.address ?? device.id, route].filter { !$0.isEmpty }.joined(separator: "  ·  "))
                    .font(.system(size: 12)).foregroundStyle(Desktop.muted)
                    .lineLimit(2).truncationMode(.middle)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .help([device.name, device.id, device.address, device.paired ? s.pairedBadge : s.unpairedBadge,
                   device.permissions].compactMap { $0 }.joined(separator: "\n"))

            HStack(spacing: 7) {
                Circle().fill(isConnected ? Desktop.primary : device.online ? Desktop.dot : Desktop.muted)
                    .frame(width: 7, height: 7)
                Text(waiting ?? (isConnected ? s.connectedBadge : device.online ? networkOnly : s.offlineStatus))
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(isConnected ? Desktop.accent : device.online ? Desktop.green : Desktop.muted)
            }
            .frame(width: 110, alignment: .leading)

            if device.paired {
                Button(action: onToggleFavorite) {
                    Image(systemName: device.favorite ? "star.fill" : "star")
                        .font(.system(size: 16))
                        .foregroundStyle(device.favorite ? Desktop.star : Desktop.muted)
                        .frame(width: 30)
                }
                .buttonStyle(DesktopButton(.icon))
                .accessibilityLabel(s.favoriteToggleTooltip)
                .accessibilityAddTraits(device.favorite ? .isSelected : [])
                .help(s.favoriteToggleTooltip)
            } else {
                Color.clear.frame(width: 30, height: 1)
            }

            Button(action: isConnected ? onDisconnect : device.paired ? onConnect : onPair) {
                Text(isConnected ? (waiting == nil ? s.disconnect : s.cancel) : device.paired ? s.connect : s.pairButton)
                    .frame(width: 80)
            }
            .buttonStyle(DesktopButton(isConnected ? .disconnect : device.paired ? .connect : .secondary))
            .disabled(!isConnected && device.paired && (!device.canConnect || device.address == nil))

            Menu {
                if let address = device.address {
                    Button(s.copyAddress) { onCopy(address) }
                }
                if device.paired {
                    Button(s.permissions, action: onEditPermissions)
                }
                Button("\(s.wake) · \(s.wakePlannedTooltip)") {}.disabled(true)
                if device.paired {
                    Divider()
                    Button(s.revoke, role: .destructive, action: onRevoke)
                }
            } label: {
                Image(systemName: "ellipsis").font(.system(size: 16, weight: .bold))
                    .foregroundStyle(Desktop.muted).frame(width: 26, height: 32)
            }
            .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
            .accessibilityLabel(s.moreActions).help(s.moreActions)
        }
        .padding(.horizontal, 16)
        .frame(height: 76)
    }
}

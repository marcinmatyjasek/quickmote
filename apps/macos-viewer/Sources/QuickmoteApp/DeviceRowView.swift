import QuickmoteAppCore
import QuickmoteDesktop
import SwiftUI

struct DeviceRowView: View {
    let device: DeviceEntry
    let isConnected: Bool
    let waiting: String?
    let networkOnly: String
    let capabilityNotice: HostCapabilityNotice?
    let s: AppStrings
    let onConnect: () -> Void
    let onDisconnect: () -> Void
    let onOpenApps: () -> Void
    let onShowDetails: () -> Void
    let onPair: () -> Void
    let onToggleFavorite: () -> Void
    let onCopy: (String) -> Void
    let onEditPermissions: () -> Void
    let onRevoke: () -> Void

    init(
        device: DeviceEntry,
        isConnected: Bool,
        waiting: String?,
        networkOnly: String,
        capabilityNotice: HostCapabilityNotice? = nil,
        s: AppStrings,
        onConnect: @escaping () -> Void,
        onDisconnect: @escaping () -> Void,
        onOpenApps: @escaping () -> Void = {},
        onShowDetails: @escaping () -> Void = {},
        onPair: @escaping () -> Void,
        onToggleFavorite: @escaping () -> Void,
        onCopy: @escaping (String) -> Void,
        onEditPermissions: @escaping () -> Void,
        onRevoke: @escaping () -> Void
    ) {
        self.device = device
        self.isConnected = isConnected
        self.waiting = waiting
        self.networkOnly = networkOnly
        self.capabilityNotice = capabilityNotice
        self.s = s
        self.onConnect = onConnect
        self.onDisconnect = onDisconnect
        self.onOpenApps = onOpenApps
        self.onShowDetails = onShowDetails
        self.onPair = onPair
        self.onToggleFavorite = onToggleFavorite
        self.onCopy = onCopy
        self.onEditPermissions = onEditPermissions
        self.onRevoke = onRevoke
    }

    private var route: String {
        switch device.connectionType.lowercased() {
        case "direct": return s.directBadge
        case "relayed", "relay": return s.relayedBadge
        case "manual": return s.manualBadge
        default: return device.connectionType
        }
    }

    private var appsActionDisabled: Bool {
        guard device.paired, device.online else { return true }
        switch capabilityNotice {
        case .macOs13AppsHostUnsupported, .olderPeer, .offline:
            return true
        default:
            return false
        }
    }

    var body: some View {
        HStack(spacing: 12) {
            Image(nsImage: device.online || isConnected ? Artwork.display : Artwork.offline)
                .resizable().frame(width: 46, height: 38)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 6) {
                    Text(device.name)
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(Desktop.ink)
                        .onTapGesture(perform: onShowDetails)
                        .help(s.detailsAction)

                    if let notice = capabilityNotice, notice != .offline {
                        Text(notice.title(in: s))
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(.orange)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Color.orange.opacity(0.14), in: Capsule())
                            .lineLimit(1)
                            .help(notice.detail(in: s))
                    }
                }
                Text([device.address ?? device.id, route].filter { !$0.isEmpty }.joined(separator: "  ·  "))
                    .font(.system(size: 12)).foregroundStyle(Desktop.muted)
                    .lineLimit(2).truncationMode(.middle)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .help([device.name, device.id, device.address, device.paired ? s.pairedBadge : s.unpairedBadge,
                   device.permissions].compactMap { $0 }.joined(separator: "\n"))

            HStack(spacing: 6) {
                Circle().fill(isConnected ? Desktop.primary : device.online ? Desktop.dot : Desktop.muted)
                    .frame(width: 7, height: 7)
                Text(waiting ?? (isConnected ? s.connectedBadge : device.online ? networkOnly : s.offlineStatus))
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(isConnected ? Desktop.accent : device.online ? Desktop.green : Desktop.muted)
                    .lineLimit(1)
            }
            .frame(width: 82, alignment: .leading)

            if device.paired {
                Button(action: onToggleFavorite) {
                    Image(systemName: device.favorite ? "star.fill" : "star")
                        .font(.system(size: 15))
                        .foregroundStyle(device.favorite ? Desktop.star : Desktop.muted)
                        .frame(width: 26)
                }
                .buttonStyle(DesktopButton(.icon))
                .accessibilityLabel(s.favoriteToggleTooltip)
                .accessibilityAddTraits(device.favorite ? .isSelected : [])
                .help(s.favoriteToggleTooltip)

                Button(action: onOpenApps) {
                    Text(s.appsAction)
                        .frame(minWidth: 48)
                }
                .buttonStyle(DesktopButton(.secondary))
                .disabled(appsActionDisabled)
                .help(capabilityNotice?.detail(in: s) ?? s.appsAction)
            } else {
                Color.clear.frame(width: 26, height: 1)
            }

            Button(action: isConnected ? onDisconnect : device.paired ? onConnect : onPair) {
                Text(isConnected ? (waiting == nil ? s.disconnect : s.cancel) : device.paired ? s.desktopAction : s.pairButton)
                    .frame(width: 80)
            }
            .buttonStyle(DesktopButton(isConnected ? .disconnect : device.paired ? .connect : .secondary))
            .disabled(!isConnected && device.paired && (!device.canConnect || device.address == nil))

            Menu {
                Button(s.detailsAction, action: onShowDetails)
                if device.paired {
                    Button(s.appsAction, action: onOpenApps)
                        .disabled(appsActionDisabled)
                }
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

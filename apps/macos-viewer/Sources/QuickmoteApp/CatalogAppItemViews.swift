import QuickmoteAppCore
import SwiftUI

/// Clean `...` overflow menu shared by Apps List rows and Grid cards.
/// Contains ONLY non-duplicated secondary actions (Add to Workspace submenu + Hide / Unhide).
private struct CatalogOverflowMenu: View {
    let entry: CatalogAppEntry
    let allWorkspaces: [WorkspaceSummary]
    let s: AppStrings
    let onToggleWorkspace: (String) -> Void
    let onNewWorkspaceWithApp: () -> Void
    let onToggleHidden: () -> Void

    var body: some View {
        Menu {
            Menu {
                ForEach(allWorkspaces) { workspace in
                    let isMember = WorkspaceEngine.contains(
                        appId: entry.appId,
                        hostDeviceId: entry.hostDeviceId,
                        in: workspace
                    )
                    Button {
                        onToggleWorkspace(workspace.workspaceId)
                    } label: {
                        if isMember {
                            Label(workspace.name, systemImage: "checkmark")
                        } else {
                            Text(workspace.name)
                        }
                    }
                }
                if !allWorkspaces.isEmpty {
                    Divider()
                }
                Button {
                    onNewWorkspaceWithApp()
                } label: {
                    Label(s.workspaceNewWithApp, systemImage: "plus")
                }
            } label: {
                Label(s.workspaceAddTo, systemImage: "rectangle.3.group")
            }

            Divider()

            Button {
                onToggleHidden()
            } label: {
                Label(
                    entry.hidden ? s.catalogUnhide : s.catalogHide,
                    systemImage: entry.hidden ? "eye" : "eye.slash"
                )
            }
        } label: {
            Image(systemName: "ellipsis")
                .font(.system(size: 15, weight: .bold))
                .foregroundStyle(Desktop.muted)
                .frame(width: 26, height: 32)
        }
        .menuStyle(.borderlessButton)
        .menuIndicator(.hidden)
        .fixedSize()
        .accessibilityLabel(s.catalogMoreActions)
        .help(s.catalogMoreActions)
    }
}

/// Remodeled List row for a single remote application in the Apps catalog.
struct CatalogAppRowView: View {
    let entry: CatalogAppEntry
    let memberWorkspaces: [WorkspaceSummary]
    let allWorkspaces: [WorkspaceSummary]
    let s: AppStrings
    let onTogglePin: () -> Void
    let onLaunch: () -> Void
    let onToggleWorkspace: (String) -> Void
    let onNewWorkspaceWithApp: () -> Void
    let onToggleHidden: () -> Void

    @State private var hovered = false

    var body: some View {
        HStack(spacing: 12) {
            AppIconBadge(
                name: entry.name,
                appId: entry.appId,
                running: entry.running,
                size: 32
            )

            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(entry.name)
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(Desktop.ink)
                        .lineLimit(1)
                        .truncationMode(.tail)

                    if entry.running {
                        Text(s.catalogRunningBadge)
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(Desktop.green)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Desktop.green.opacity(0.14), in: Capsule())
                    }
                    if entry.hidden {
                        Text(s.catalogHiddenBadge)
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(Desktop.muted)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Desktop.muted.opacity(0.14), in: Capsule())
                    }
                }
                Text("\(entry.hostName)  ·  \(entry.osKind.capitalized)")
                    .font(.system(size: 12))
                    .foregroundStyle(Desktop.muted)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            WorkspacePillsStrip(workspaces: memberWorkspaces, maxVisible: 2)

            Button(action: onTogglePin) {
                Image(systemName: entry.pinned ? "pin.fill" : "pin")
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(entry.pinned ? Desktop.accent : Desktop.muted)
                    .frame(width: 28)
            }
            .buttonStyle(DesktopButton(.icon))
            .accessibilityLabel(entry.pinned ? s.catalogUnpin : s.catalogPin)
            .accessibilityAddTraits(entry.pinned ? .isSelected : [])
            .help(entry.pinned ? s.catalogUnpin : s.catalogPin)

            Button(action: onLaunch) {
                Text(s.catalogLaunch)
                    .frame(minWidth: 58)
            }
            .buttonStyle(DesktopButton(.connect))

            CatalogOverflowMenu(
                entry: entry,
                allWorkspaces: allWorkspaces,
                s: s,
                onToggleWorkspace: onToggleWorkspace,
                onNewWorkspaceWithApp: onNewWorkspaceWithApp,
                onToggleHidden: onToggleHidden
            )
        }
        .padding(.horizontal, 14)
        .frame(height: 62)
        .background(hovered ? Desktop.hover.opacity(0.45) : Color.clear)
        .contentShape(Rectangle())
        .onHover { hovered = $0 }
    }
}

/// Remodeled Grid card for a single remote application in the Apps catalog.
struct CatalogAppCardView: View {
    let entry: CatalogAppEntry
    let memberWorkspaces: [WorkspaceSummary]
    let allWorkspaces: [WorkspaceSummary]
    let s: AppStrings
    let onTogglePin: () -> Void
    let onLaunch: () -> Void
    let onToggleWorkspace: (String) -> Void
    let onNewWorkspaceWithApp: () -> Void
    let onToggleHidden: () -> Void

    @State private var hovered = false

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 6) {
                AppIconBadge(
                    name: entry.name,
                    appId: entry.appId,
                    running: entry.running,
                    size: 34
                )
                Spacer(minLength: 4)

                Button(action: onTogglePin) {
                    Image(systemName: entry.pinned ? "pin.fill" : "pin")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(entry.pinned ? Desktop.accent : Desktop.muted)
                        .frame(width: 26)
                }
                .buttonStyle(DesktopButton(.icon))
                .accessibilityLabel(entry.pinned ? s.catalogUnpin : s.catalogPin)
                .accessibilityAddTraits(entry.pinned ? .isSelected : [])
                .help(entry.pinned ? s.catalogUnpin : s.catalogPin)

                CatalogOverflowMenu(
                    entry: entry,
                    allWorkspaces: allWorkspaces,
                    s: s,
                    onToggleWorkspace: onToggleWorkspace,
                    onNewWorkspaceWithApp: onNewWorkspaceWithApp,
                    onToggleHidden: onToggleHidden
                )
            }

            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 5) {
                    Text(entry.name)
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(Desktop.ink)
                        .lineLimit(1)
                    if entry.hidden {
                        Text(s.catalogHiddenBadge)
                            .font(.system(size: 9, weight: .semibold))
                            .foregroundStyle(Desktop.muted)
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1.5)
                            .background(Desktop.muted.opacity(0.14), in: Capsule())
                    }
                }
                Text("\(entry.hostName) · \(entry.osKind.capitalized)")
                    .font(.system(size: 12))
                    .foregroundStyle(Desktop.muted)
                    .lineLimit(1)
            }

            if !memberWorkspaces.isEmpty {
                WorkspacePillsStrip(workspaces: memberWorkspaces, maxVisible: 2)
            }

            Spacer(minLength: 2)

            Button(action: onLaunch) {
                Text(s.catalogLaunch)
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(DesktopButton(.connect))
        }
        .padding(14)
        .frame(maxWidth: .infinity, minHeight: 150, alignment: .topLeading)
        .desktopPanel(border: hovered ? Desktop.accent.opacity(0.45) : Desktop.line)
        .onHover { hovered = $0 }
    }
}

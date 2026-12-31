import QuickmoteAppCore
import SwiftUI

/// Presentation request for `WorkspaceEditorSheet` supporting create, edit, and
/// "New Workspace with this app…" flows.
struct WorkspaceEditorRequest: Identifiable {
    let id = UUID()
    let editingWorkspace: WorkspaceSummary?
    let preselectedTarget: WorkspaceTarget?

    static var createNew: WorkspaceEditorRequest {
        WorkspaceEditorRequest(editingWorkspace: nil, preselectedTarget: nil)
    }

    static func edit(_ workspace: WorkspaceSummary) -> WorkspaceEditorRequest {
        WorkspaceEditorRequest(editingWorkspace: workspace, preselectedTarget: nil)
    }

    static func createWithApp(_ entry: CatalogAppEntry) -> WorkspaceEditorRequest {
        WorkspaceEditorRequest(editingWorkspace: nil, preselectedTarget: WorkspaceTarget(entry: entry))
    }
}

/// Modal sheet for creating or editing a saved multi-app Workspace.
/// Preserves already-selected targets from currently-offline hosts so editing never drops them.
struct WorkspaceEditorSheet: View {
    @ObservedObject var store: QuickmoteStore
    let request: WorkspaceEditorRequest
    @Environment(\.dismiss) private var dismiss

    @State private var name: String
    @State private var searchText: String = ""
    @State private var selectedTargetsByKey: [String: WorkspaceTarget]
    @State private var preservedTargetsByKey: [String: WorkspaceTarget]
    @FocusState private var nameFocused: Bool

    init(store: QuickmoteStore, request: WorkspaceEditorRequest) {
        self.store = store
        self.request = request
        _name = State(initialValue: request.editingWorkspace?.name ?? "")

        var initialSelected: [String: WorkspaceTarget] = [:]
        if let workspace = request.editingWorkspace {
            for target in workspace.targets {
                let key = WorkspaceEngine.targetKey(hostDeviceId: target.hostDeviceId, appId: target.appId)
                initialSelected[key] = target
            }
        }
        if let preselected = request.preselectedTarget {
            let key = WorkspaceEngine.targetKey(hostDeviceId: preselected.hostDeviceId, appId: preselected.appId)
            initialSelected[key] = preselected
        }
        _selectedTargetsByKey = State(initialValue: initialSelected)
        _preservedTargetsByKey = State(initialValue: initialSelected)
    }

    private var s: AppStrings { store.strings }

    private var trimmedName: String {
        name.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var canSave: Bool {
        !trimmedName.isEmpty && !selectedTargetsByKey.isEmpty
    }

    private struct PickerRow: Identifiable {
        let key: String
        let target: WorkspaceTarget
        let hostLabel: String
        let osLabel: String?
        let running: Bool
        let offlineStatusLabel: String?

        var id: String { key }
    }

    private var pickerRows: [PickerRow] {
        let needle = searchText
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .folding(options: [.caseInsensitive, .diacriticInsensitive], locale: .current)

        let accessibleCatalog = store.catalogApps
            .filter(\.isAccessible)
            .sorted { lhs, rhs in
                let cmp = lhs.name.localizedCaseInsensitiveCompare(rhs.name)
                if cmp != .orderedSame { return cmp == .orderedAscending }
                return lhs.hostName.localizedCaseInsensitiveCompare(rhs.hostName) == .orderedAscending
            }

        var rows: [PickerRow] = []
        var seenKeys: Set<String> = []

        // Keep previously selected targets whose host is currently offline or missing from catalog
        // visible and checked at the top so editing never drops them accidentally.
        let catalogKeys = Set(accessibleCatalog.map {
            WorkspaceEngine.targetKey(hostDeviceId: $0.hostDeviceId, appId: $0.appId)
        })
        let preservedKeys = Set(preservedTargetsByKey.keys).union(selectedTargetsByKey.keys)
        let missingPreserved = preservedKeys
            .filter { !catalogKeys.contains($0) }
            .compactMap { selectedTargetsByKey[$0] ?? preservedTargetsByKey[$0] }
            .sorted { lhs, rhs in
                lhs.displayName.localizedCaseInsensitiveCompare(rhs.displayName) == .orderedAscending
            }

        for target in missingPreserved {
            let key = WorkspaceEngine.targetKey(hostDeviceId: target.hostDeviceId, appId: target.appId)
            guard seenKeys.insert(key).inserted else { continue }
            let hostLabel = store.resolvedHostName(for: target)
            let availability = WorkspaceEngine.targetAvailability(
                target,
                devices: store.devices,
                catalogApps: store.catalogApps
            )
            let statusBadge: String
            switch availability {
            case .hostOffline:
                statusBadge = s.workspaceHostOfflineBadge
            case .unavailable, .available:
                statusBadge = s.workspaceTargetUnavailableBadge
            }

            if !needle.isEmpty {
                let fields = [target.displayName, target.appId, hostLabel]
                let matches = fields.contains {
                    $0.folding(options: [.caseInsensitive, .diacriticInsensitive], locale: .current)
                        .contains(needle)
                }
                if !matches { continue }
            }

            rows.append(
                PickerRow(
                    key: key,
                    target: target,
                    hostLabel: hostLabel,
                    osLabel: nil,
                    running: false,
                    offlineStatusLabel: statusBadge
                )
            )
        }

        for entry in accessibleCatalog {
            let key = WorkspaceEngine.targetKey(hostDeviceId: entry.hostDeviceId, appId: entry.appId)
            guard seenKeys.insert(key).inserted else { continue }

            if !needle.isEmpty {
                let fields = [entry.name, entry.appId, entry.hostName, entry.osKind]
                let matches = fields.contains {
                    $0.folding(options: [.caseInsensitive, .diacriticInsensitive], locale: .current)
                        .contains(needle)
                }
                if !matches { continue }
            }

            rows.append(
                PickerRow(
                    key: key,
                    target: WorkspaceTarget(entry: entry),
                    hostLabel: entry.hostName,
                    osLabel: entry.osKind.isEmpty ? nil : entry.osKind.capitalized,
                    running: entry.running,
                    offlineStatusLabel: nil
                )
            )
        }

        return rows
    }

    var body: some View {
        VStack(spacing: 0) {
            // Header
            HStack {
                HStack(spacing: 10) {
                    ZStack {
                        RoundedRectangle(cornerRadius: 8, style: .continuous)
                            .fill(Desktop.soft)
                        Image(systemName: "rectangle.3.group.fill")
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundStyle(Desktop.accent)
                    }
                    .frame(width: 30, height: 30)

                    Text(request.editingWorkspace == nil ? s.workspaceCreateTitle : s.workspaceEditTitle)
                        .font(.title3.weight(.semibold))
                }
                Spacer()
                Button {
                    dismiss()
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Desktop.muted)
                        .frame(width: 24, height: 24)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(s.close)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 14)

            Desktop.line.frame(height: 1)

            // Content
            VStack(alignment: .leading, spacing: 14) {
                VStack(alignment: .leading, spacing: 6) {
                    Text(s.workspaceNameLabel)
                        .font(.system(size: 13, weight: .semibold))
                    TextField(
                        s.workspaceNamePlaceholder,
                        text: $name,
                        prompt: Text(s.workspaceNamePlaceholder).foregroundColor(Desktop.muted)
                    )
                    .textFieldStyle(.plain)
                    .font(.system(size: 14))
                    .focused($nameFocused)
                    .padding(.horizontal, 11)
                    .frame(height: 36)
                    .desktopPanel(radius: 9, border: nameFocused ? Desktop.accent : Desktop.line)
                }

                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text(s.workspaceSelectAppsLabel)
                            .font(.system(size: 13, weight: .semibold))
                        Spacer()
                        if store.isLoadingCatalog {
                            HStack(spacing: 6) {
                                ProgressView().controlSize(.small)
                                Text(s.catalogLoadingLabel)
                                    .font(.system(size: 11))
                                    .foregroundStyle(Desktop.muted)
                            }
                        } else {
                            Button {
                                store.refreshCatalog()
                            } label: {
                                Label(s.refreshAction, systemImage: "arrow.clockwise")
                                    .font(.system(size: 11, weight: .medium))
                                    .foregroundStyle(Desktop.muted)
                            }
                            .buttonStyle(.plain)
                        }
                    }

                    // Search bar
                    HStack(spacing: 8) {
                        Image(systemName: "magnifyingglass")
                            .foregroundStyle(Desktop.muted)
                        TextField(
                            s.catalogSearchPlaceholder,
                            text: $searchText,
                            prompt: Text(s.catalogSearchPlaceholder).foregroundColor(Desktop.muted)
                        )
                        .textFieldStyle(.plain)
                        if !searchText.isEmpty {
                            Button { searchText = "" } label: {
                                Image(systemName: "xmark.circle.fill")
                                    .foregroundStyle(Desktop.muted)
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    .font(.system(size: 13))
                    .padding(.horizontal, 10)
                    .frame(height: 34)
                    .desktopPanel(radius: 9)

                    // Interactive selectable app list
                    let rows = pickerRows
                    if rows.isEmpty {
                        VStack(spacing: 10) {
                            if store.isLoadingCatalog {
                                ProgressView()
                            } else {
                                Image(systemName: "square.grid.2x2")
                                    .font(.system(size: 24))
                                    .foregroundStyle(Desktop.muted)
                                Text(searchText.isEmpty ? s.workspaceNoAppsToAdd : s.noMatches)
                                    .font(.system(size: 13))
                                    .foregroundStyle(Desktop.muted)
                                    .multilineTextAlignment(.center)
                                    .frame(maxWidth: 340)
                            }
                        }
                        .frame(maxWidth: .infinity, minHeight: 210, maxHeight: .infinity)
                        .desktopPanel(radius: 10)
                    } else {
                        ScrollView {
                            LazyVStack(spacing: 0) {
                                ForEach(rows) { row in
                                    selectableRow(row)
                                    if row.id != rows.last?.id {
                                        Desktop.line.frame(height: 1)
                                    }
                                }
                            }
                        }
                        .frame(minHeight: 210, maxHeight: .infinity)
                        .desktopPanel(radius: 10)
                    }
                }
            }
            .padding(18)

            Desktop.line.frame(height: 1)

            // Footer
            HStack(spacing: 10) {
                Text("\(selectedTargetsByKey.count) \(s.workspaceSelectedCount)")
                    .font(.system(size: 12, weight: .medium))
                    .monospacedDigit()
                    .foregroundStyle(selectedTargetsByKey.isEmpty ? Desktop.muted : Desktop.ink)

                Spacer()

                Button(s.workspaceCancel) {
                    dismiss()
                }
                .buttonStyle(DesktopButton(.secondary))
                .keyboardShortcut(.cancelAction)

                Button(s.workspaceSave) {
                    saveWorkspace()
                }
                .buttonStyle(DesktopButton(.primary))
                .keyboardShortcut(.defaultAction)
                .disabled(!canSave)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 13)
        }
        .frame(width: 520, height: 540)
        .background(Desktop.canvas)
        .foregroundStyle(Desktop.ink)
        .tint(Desktop.primary)
        .onAppear {
            nameFocused = true
            if store.catalogApps.isEmpty && !store.isLoadingCatalog {
                store.refreshCatalog()
            }
        }
    }

    private func selectableRow(_ row: PickerRow) -> some View {
        let isSelected = selectedTargetsByKey[row.key] != nil
        return HStack(spacing: 11) {
            Toggle(
                isOn: Binding(
                    get: { selectedTargetsByKey[row.key] != nil },
                    set: { checked in
                        setSelected(checked, for: row)
                    }
                )
            ) {
                EmptyView()
            }
            .toggleStyle(.checkbox)
            .labelsHidden()
            .accessibilityLabel(row.target.displayName)

            HStack(spacing: 11) {
                AppIconBadge(
                    name: row.target.displayName,
                    appId: row.target.appId,
                    running: row.running,
                    size: 28
                )
                .opacity(row.offlineStatusLabel == nil ? 1.0 : 0.6)

                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(row.target.displayName)
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(row.offlineStatusLabel == nil ? Desktop.ink : Desktop.muted)
                            .lineLimit(1)

                        if let statusBadge = row.offlineStatusLabel {
                            Text(statusBadge)
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(.orange)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 1.5)
                                .background(Color.orange.opacity(0.14), in: Capsule())
                        }
                    }
                    let subtitle = [row.hostLabel, row.osLabel].compactMap { $0 }.joined(separator: "  ·  ")
                    Text(subtitle)
                        .font(.system(size: 11))
                        .foregroundStyle(Desktop.muted)
                        .lineLimit(1)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .contentShape(Rectangle())
            .onTapGesture {
                setSelected(!isSelected, for: row)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(isSelected ? Desktop.selected.opacity(0.55) : Color.clear)
    }

    private func setSelected(_ checked: Bool, for row: PickerRow) {
        if checked {
            selectedTargetsByKey[row.key] = row.target
        } else {
            selectedTargetsByKey.removeValue(forKey: row.key)
        }
    }

    private func saveWorkspace() {
        guard canSave else { return }
        let orderedTargets = selectedTargetsByKey.values.sorted { lhs, rhs in
            let cmp = lhs.displayName.localizedCaseInsensitiveCompare(rhs.displayName)
            if cmp != .orderedSame { return cmp == .orderedAscending }
            return lhs.hostDeviceId < rhs.hostDeviceId
        }
        if let existing = request.editingWorkspace {
            store.updateWorkspace(id: existing.workspaceId, name: trimmedName, targets: orderedTargets)
        } else {
            store.createWorkspace(name: trimmedName, targets: orderedTargets)
        }
        dismiss()
    }
}

import AppKit
import ServiceManagement
import ApplicationServices
import Combine
import CoreGraphics
import Darwin
import Foundation
import QuickmoteAppCore
import QuickmoteViewerCore
import QuickmoteViewerUI

/// Errors raised when orchestrating the `quickmote-cli` CLI engine.
enum QuickmoteEngineError: LocalizedError {
    case cliNotFound(AppLanguage)
    case commandFailed(status: Int32, message: String)
    case invalidJson(String)
    case noBindAddress

    var errorDescription: String? {
        switch self {
        case .cliNotFound(let language):
            return AppStrings.forLanguage(language).binaryMissingWarning
        case .commandFailed(let status, let message):
            let clean = message.trimmingCharacters(in: .whitespacesAndNewlines)
            return clean.isEmpty ? "Command failed with exit code \(status)." : clean
        case .invalidJson(let detail):
            return "Unexpected CLI JSON response: \(detail)"
        case .noBindAddress:
            return "Tailscale IPv4 address not detected. Enable Tailscale or allow loopback (127.0.0.1) in Settings."
        }
    }
}

/// Central `@MainActor` state store orchestrating `quickmote-cli` CLI commands,
/// the background `host --serve` listener, and per-device `connect` viewer sessions.
@MainActor
final class QuickmoteStore: ObservableObject {
    @Published var settings: AppSettings {
        didSet {
            settings.save(to: userDefaults)
            if settings.captureGestures != oldValue.captureGestures {
                for viewer in activeViewers.values { viewer.captureGestures = settings.captureGestures }
            }
            if settings.portableMode != oldValue.portableMode || settings.rememberPairing != oldValue.rememberPairing {
                devices = []
                refreshAll()
            }
        }
    }
    @Published var devices: [DeviceEntry] = []
    @Published var catalogApps: [CatalogAppEntry] = []
    @Published var isLoadingCatalog: Bool = false
    @Published var catalogNoticesByDeviceId: [String: String] = [:]
    @Published var workspaces: [WorkspaceSummary] = []
    @Published var hostCapabilitiesByDeviceId: [String: HostCapabilitiesSummary] = [:]
    @Published var status: StatusResponse?
    @Published var diagnostics: DiagnosticsResponse?
    @Published var localTailscaleIp: String?
    @Published var hostState: HostRuntimeState = .stopped {
        didSet {
            if case .error(let detail) = hostState {
                errorMessage = detail
            }
        }
    }
    @Published var hostNotice: HostNotice?
    @Published private(set) var waiting: [String: WaitingState] = [:]
    @Published var activeSessionIds: Set<String> = []
    @Published var isRefreshing: Bool = false
    @Published var errorMessage: String?
    @Published var cliBinaryPath: String?
    @Published var viewerBinaryPath: String?
    @Published var permissions: MacPermissionsSnapshot = .unknown
    @Published private(set) var missingGesturePermission: GesturePermission?
    @Published var dismissedGesturePermission: GesturePermission?

    private struct PendingRefreshRequest {
        var silent: Bool
        var alsoRefreshCatalog: Bool
        var catalogTargetDeviceId: String?
    }

    private let userDefaults: UserDefaults
    private let resolver = BinaryPathResolver()
    private let processTracker = ManagedProcessTracker()
    private let longLivedTeardownTracker = ManagedProcessTracker()
    private var hostProcess: Process?
    private var hostBindIp: String = "127.0.0.1"
    private var hostStoppingIntentionally: Bool = false
    private var hostStderrLines: [String] = []
    private var activeConnections: [String: Process] = [:]
    private var activeViewers: [String: ViewerSessionWindowController] = [:]
    private var intentionallyDisconnectedIds: Set<String> = []
    private var refreshTimer: Timer?
    private var refreshTask: Task<Void, Never>?
    private var catalogRefreshTask: Task<Void, Never>?
    private var isRefreshInFlight: Bool = false
    private var pendingRefresh: PendingRefreshRequest?
    private var isShuttingDown: Bool = false
    private var pendingLoginStart = false

    func setLoginSharing(_ enabled: Bool) {
        do {
            if enabled {
                try SMAppService.mainApp.register()
                if SMAppService.mainApp.status == .requiresApproval {
                    SMAppService.openSystemSettingsLoginItems()
                }
            } else if SMAppService.mainApp.status != .notRegistered {
                try SMAppService.mainApp.unregister()
            }
            settings.shareAtLogin = enabled
            pendingLoginStart = false
            refreshAll()
        } catch {
            errorMessage = setup.loginFailed
        }
    }

    init(initialLanguage: AppLanguage? = nil, userDefaults: UserDefaults = .standard) {
        self.userDefaults = userDefaults
        var loaded = AppSettings.load(from: userDefaults)
        if let initialLanguage {
            loaded.language = initialLanguage
        }
        self.settings = loaded
        self.workspaces = loaded.workspaces
        self.cliBinaryPath = resolver.resolveQuickmoteCli()
        self.viewerBinaryPath = resolveEffectiveViewerBinary()
        refreshPermissions()
    }

    private func resolveEffectiveViewerBinary() -> String? {
        resolver.resolveBundledAppViewerBinary(bundleExecutablePath: Bundle.main.executablePath)
            ?? resolver.resolveViewerBinary()
    }

    func refreshPermissions() {
        let updated = MacPermissionsSnapshot(
            accessibilityGranted: AXIsProcessTrusted(),
            inputMonitoringGranted: CGPreflightListenEventAccess(),
            screenRecordingGranted: CGPreflightScreenCaptureAccess()
        )
        if let notice = hostNotice, notice.refreshed(from: permissions, to: updated) == nil {
            hostNotice = nil
        }
        permissions = updated
        for viewer in activeViewers.values {
            viewer.refreshGestureCapture()
        }
    }

    private func updateGesturePermission() {
        let missing = activeViewers.values.compactMap(\.missingGesturePermission).first
        if missingGesturePermission != missing {
            missingGesturePermission = missing
            dismissedGesturePermission = nil
        }
    }

    func requestAccessibilityPermission() {
        if let url = URL(string: MacPermissionSettingsURL.accessibility) {
            NSWorkspace.shared.open(url)
        }
        refreshPermissions()
    }

    func requestInputMonitoringPermission() {
        if let url = URL(string: MacPermissionSettingsURL.inputMonitoring) {
            NSWorkspace.shared.open(url)
        }
        refreshPermissions()
    }

    func openScreenRecordingSettings() {
        if let url = URL(string: MacPermissionSettingsURL.screenRecording) {
            NSWorkspace.shared.open(url)
        }
        refreshPermissions()
    }

    var setup: SetupCopy { SetupCopy(settings.language) }
    var needsSetup: Bool { pairedDevices.isEmpty && !hostState.isRunning }
    var canInvite: Bool { !guest && hostState.listeningAddress != nil }
    @Published var pairedPeer: String?

    var strings: AppStrings {
        AppStrings.forLanguage(settings.language)
    }

    var hostDisplayName: String {
        if let localized = Host.current().localizedName, !localized.isEmpty {
            return localized
        }
        return ProcessInfo.processInfo.hostName
    }

    var effectiveBindIp: String? {
        if let tsIp = localTailscaleIp, !tsIp.isEmpty {
            return tsIp
        }
        if settings.allowLoopback {
            return "127.0.0.1"
        }
        return nil
    }

    var advertisedHostAddress: String {
        let ip = localTailscaleIp ?? "127.0.0.1"
        return "\(ip):\(settings.hostPort)"
    }

    var favoriteDevices: [DeviceEntry] {
        devices.filter { $0.favorite }
    }

    var pairingChoices: [DeviceEntry] {
        devices.filter { !$0.paired && $0.online && $0.address != nil }
    }

    var pairedDevices: [DeviceEntry] {
        devices.filter { $0.paired }
    }

    var pinnedCatalogApps: [CatalogAppEntry] {
        CatalogFilterEngine.filter(catalogApps, query: CatalogQuery(view: .pinned))
    }

    func capabilityNotice(for device: DeviceEntry) -> HostCapabilityNotice? {
        HostCapabilityNotice.evaluate(
            device: device,
            capabilities: hostCapabilitiesByDeviceId[device.deviceId]
        )
    }

    private static func catalogPreferenceKey(hostDeviceId: String, appId: String) -> String {
        "\(hostDeviceId)::\(appId)"
    }

    private func persistCatalogPreferences() {
        var pinned = Set(settings.pinnedAppKeys)
        var hidden = Set(settings.hiddenAppKeys)
        for entry in catalogApps {
            let key = Self.catalogPreferenceKey(hostDeviceId: entry.hostDeviceId, appId: entry.appId)
            if entry.pinned { pinned.insert(key) } else { pinned.remove(key) }
            if entry.hidden { hidden.insert(key) } else { hidden.remove(key) }
        }
        settings.pinnedAppKeys = pinned.sorted()
        settings.hiddenAppKeys = hidden.sorted()
    }

    private func applyPersistedCatalogPreferences(forHostId hostId: String) {
        let pinned = Set(settings.pinnedAppKeys)
        let hidden = Set(settings.hiddenAppKeys)
        for idx in catalogApps.indices where catalogApps[idx].hostDeviceId == hostId {
            let key = Self.catalogPreferenceKey(
                hostDeviceId: catalogApps[idx].hostDeviceId,
                appId: catalogApps[idx].appId
            )
            if pinned.contains(key) { catalogApps[idx].pinned = true }
            if hidden.contains(key) { catalogApps[idx].hidden = true }
        }
    }

    func togglePinCatalogApp(_ entry: CatalogAppEntry) {
        CatalogFilterEngine.togglePin(
            appId: entry.appId,
            hostDeviceId: entry.hostDeviceId,
            in: &catalogApps
        )
        persistCatalogPreferences()
    }

    func setHiddenCatalogApp(_ entry: CatalogAppEntry, hidden: Bool) {
        CatalogFilterEngine.setHidden(
            hidden,
            appId: entry.appId,
            hostDeviceId: entry.hostDeviceId,
            in: &catalogApps
        )
        persistCatalogPreferences()
    }

    func refreshCatalog(targetDeviceId: String? = nil) {
        guard !isShuttingDown else { return }
        if isLoadingCatalog && targetDeviceId == nil {
            return
        }
        catalogRefreshTask?.cancel()
        catalogRefreshTask = Task { [weak self] in
            guard let self else { return }
            await self.performRefreshCatalog(targetDeviceId: targetDeviceId)
            self.catalogRefreshTask = nil
        }
    }

    private func performRefreshCatalog(targetDeviceId: String?) async {
        guard !guest, !isShuttingDown, !Task.isCancelled else { return }
        guard let cliPath = resolver.resolveQuickmoteCli() else {
            errorMessage = strings.binaryMissingWarning
            return
        }
        cliBinaryPath = cliPath

        let targets: [DeviceEntry]
        if let targetDeviceId, !targetDeviceId.isEmpty {
            if let matched = devices.first(where: { $0.deviceId == targetDeviceId && $0.paired }) {
                targets = [matched]
            } else {
                targets = []
            }
        } else {
            targets = devices.filter { $0.paired && $0.online }
        }

        guard !targets.isEmpty else {
            isLoadingCatalog = false
            return
        }

        isLoadingCatalog = true
        defer {
            self.isLoadingCatalog = false
        }
        let allowLoopbackSetting = settings.allowLoopback
        let language = settings.language
        let tracker = processTracker

        enum FetchOutcome: Sendable {
            case success(DeviceEntry, ParsedCatalogResult)
            case failure(DeviceEntry, String)
        }

        let outcomes: [FetchOutcome] = await withTaskGroup(of: FetchOutcome.self) { group in
            for device in targets {
                let isLoopback = device.address?.hasPrefix("127.0.0.1:") == true
                    || device.address?.hasPrefix("[::1]:") == true
                let args = CliCommandBuilder.appsCatalog(
                    target: device.deviceId,
                    allowLoopback: allowLoopbackSetting || isLoopback
                )
                group.addTask {
                    do {
                        let output = try await Self.executeProcess(
                            executable: cliPath,
                            arguments: args,
                            timeoutSeconds: 25.0,
                            tracker: tracker
                        )
                        if output.exitCode != 0 {
                            let errText = output.stderr.trimmingCharacters(in: .whitespacesAndNewlines)
                            let fallback = output.stdout.trimmingCharacters(in: .whitespacesAndNewlines)
                            let message = errText.isEmpty ? fallback : errText
                            return .failure(
                                device,
                                message.isEmpty ? "Command failed with exit code \(output.exitCode)." : message
                            )
                        }
                        let parsed = try CatalogResponseParser.parse(
                            data: Data(output.stdout.utf8),
                            fallbackHostId: device.deviceId,
                            fallbackHostName: device.name
                        )
                        return .success(device, parsed)
                    } catch {
                        return .failure(device, error.localizedDescription)
                    }
                }
            }

            var collected: [FetchOutcome] = []
            for await outcome in group {
                collected.append(outcome)
            }
            return collected
        }

        guard !Task.isCancelled, !isShuttingDown else { return }

        for outcome in outcomes {
            switch outcome {
            case .success(let device, let parsed):
                self.catalogApps = CatalogFilterEngine.mergeRemoteCatalog(
                    existing: self.catalogApps,
                    incoming: parsed.apps,
                    forHostId: device.deviceId
                )
                self.applyPersistedCatalogPreferences(forHostId: device.deviceId)
                if let caps = parsed.capabilities {
                    self.hostCapabilitiesByDeviceId[device.deviceId] = caps
                }
                self.catalogNoticesByDeviceId.removeValue(forKey: device.deviceId)
            case .failure(let device, let rawError):
                self.catalogNoticesByDeviceId[device.deviceId] = CatalogNoticeFormatter.format(
                    errorMessage: rawError,
                    language: language
                )
            }
        }
    }

    func launchCatalogApp(_ entry: CatalogAppEntry) {
        guard entry.isAccessible else { return }
        guard let cliPath = resolver.resolveQuickmoteCli() else {
            errorMessage = strings.binaryMissingWarning
            return
        }
        let device = devices.first(where: { $0.deviceId == entry.hostDeviceId })
        let target = device?.deviceId ?? entry.hostDeviceId
        let deviceIsLoopback = device?.address?.hasPrefix("127.0.0.1:") == true
            || device?.address?.hasPrefix("[::1]:") == true

        let args = CliCommandBuilder.appsLaunch(
            target: target,
            appId: entry.appId,
            render: "stdio-pipe",
            lang: settings.language,
            inputMode: settings.inputMode,
            allowLoopback: settings.allowLoopback || deviceIsLoopback
        )

        let sessionKey = "app::\(entry.hostDeviceId)::\(entry.appId)::\(UUID().uuidString)"
        let viewerLanguage: ViewerLanguage = (settings.language == .pl) ? .pl : .en
        let viewerOptions = ViewerCliOptions(
            language: viewerLanguage,
            windowTitle: "\(entry.name) — \(entry.hostName)",
            hudVisible: false,
            enableInput: true,
            inputModeLabel: settings.inputMode.rawValue,
            touchpadPassthrough: false,
            showLocalCursor: true,
            isAppWindow: true,
            deviceBadge: entry.hostName,
            enableCornerDwell: settings.enableCornerDwell,
            gameModeEnabled: settings.gameModeEnabled
        )

        startViewerSession(
            sessionKey: sessionKey,
            cliPath: cliPath,
            args: args,
            viewerOptions: viewerOptions,
            invitation: nil,
            isAppSession: true
        )
    }

    // MARK: - Workspaces CRUD, Membership & Launch

    private func persistWorkspaces() {
        settings.workspaces = workspaces
    }

    func workspaces(containing entry: CatalogAppEntry) -> [WorkspaceSummary] {
        WorkspaceEngine.workspaces(containing: entry, in: workspaces)
    }

    func isApp(_ entry: CatalogAppEntry, in workspace: WorkspaceSummary) -> Bool {
        WorkspaceEngine.contains(appId: entry.appId, hostDeviceId: entry.hostDeviceId, in: workspace)
    }

    @discardableResult
    func createWorkspace(name: String, targets: [WorkspaceTarget]) -> WorkspaceSummary? {
        guard let created = WorkspaceEngine.createWorkspace(name: name, targets: targets, in: &workspaces) else {
            return nil
        }
        persistWorkspaces()
        return created
    }

    @discardableResult
    func updateWorkspace(id: String, name: String, targets: [WorkspaceTarget]) -> WorkspaceSummary? {
        guard let updated = WorkspaceEngine.updateWorkspace(id: id, name: name, targets: targets, in: &workspaces) else {
            return nil
        }
        persistWorkspaces()
        return updated
    }

    func deleteWorkspace(id: String) {
        if WorkspaceEngine.deleteWorkspace(id: id, in: &workspaces) {
            persistWorkspaces()
        }
    }

    @discardableResult
    func toggleAppInWorkspace(_ entry: CatalogAppEntry, workspaceId: String) -> Bool {
        let isNowMember = WorkspaceEngine.toggleApp(entry, inWorkspaceId: workspaceId, workspaces: &workspaces)
        persistWorkspaces()
        return isNowMember
    }

    func evaluateWorkspaceTargets(
        _ workspace: WorkspaceSummary
    ) -> [(target: WorkspaceTarget, availability: WorkspaceTargetAvailability)] {
        WorkspaceEngine.evaluateTargets(of: workspace, devices: devices, catalogApps: catalogApps)
    }

    func resolvedHostName(for target: WorkspaceTarget) -> String {
        WorkspaceEngine.resolvedHostName(for: target, devices: devices, catalogApps: catalogApps)
    }

    func launchWorkspace(_ workspace: WorkspaceSummary) {
        if catalogApps.isEmpty && !isLoadingCatalog {
            Task { [weak self] in
                guard let self else { return }
                await self.performRefreshCatalog(targetDeviceId: nil)
                self.launchAvailableTargets(in: workspace)
            }
            return
        }
        launchAvailableTargets(in: workspace)
    }

    private func launchAvailableTargets(in workspace: WorkspaceSummary) {
        let evaluated = evaluateWorkspaceTargets(workspace)
        for item in evaluated {
            if case .available(let entry) = item.availability {
                launchCatalogApp(entry)
            }
        }
    }

    /// Returns `true` if `window` is a remote Seamless Apps or Desktop viewer window managed by Quickmote.
    func isRemoteViewerWindow(_ window: NSWindow?) -> Bool {
        guard let window else { return false }
        if activeViewers.values.contains(where: { $0.ownsWindow(window) }) {
            return true
        }
        return window.identifier?.rawValue.hasPrefix(ViewerSessionWindowController.remoteWindowIdentifierPrefix) == true
    }

    /// Closes ONLY the focused remote viewer window without terminating Quickmote, the host server,
    /// or any sibling remote windows.
    @discardableResult
    func closeFocusedRemoteViewerWindow(_ window: NSWindow?) -> Bool {
        guard let window else { return false }
        if let match = activeViewers.first(where: { $0.value.ownsWindow(window) }) {
            disconnect(deviceId: match.key)
            return true
        }
        if window.identifier?.rawValue.hasPrefix(ViewerSessionWindowController.remoteWindowIdentifierPrefix) == true {
            window.close()
            return true
        }
        return false
    }

    func startAutoRefresh(atLogin: Bool) {
        pendingLoginStart = atLogin && settings.shareAtLogin
        refreshAll()
        refreshTimer?.invalidate()
        refreshTimer = Timer.scheduledTimer(withTimeInterval: 15.0, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.refreshAll(silent: true, skipIfBusy: true)
            }
        }
    }

    func refreshAll(
        silent: Bool = false,
        alsoRefreshCatalog: Bool = false,
        catalogTargetDeviceId: String? = nil,
        skipIfBusy: Bool = false
    ) {
        guard !isShuttingDown else { return }

        if isRefreshInFlight {
            if skipIfBusy {
                return
            }
            if var existing = pendingRefresh {
                existing.silent = existing.silent && silent
                if alsoRefreshCatalog {
                    if !existing.alsoRefreshCatalog {
                        existing.alsoRefreshCatalog = true
                        existing.catalogTargetDeviceId = catalogTargetDeviceId
                    } else if catalogTargetDeviceId == nil {
                        existing.catalogTargetDeviceId = nil
                    }
                }
                pendingRefresh = existing
            } else {
                pendingRefresh = PendingRefreshRequest(
                    silent: silent,
                    alsoRefreshCatalog: alsoRefreshCatalog,
                    catalogTargetDeviceId: catalogTargetDeviceId
                )
            }
            if !silent {
                isRefreshing = true
            }
            return
        }

        cliBinaryPath = resolver.resolveQuickmoteCli()
        viewerBinaryPath = resolveEffectiveViewerBinary()
        refreshPermissions()

        isRefreshInFlight = true
        if !silent {
            isRefreshing = true
        }
        let tracker = processTracker
        refreshTask = Task { [weak self] in
            guard let self else { return }
            defer {
                self.isRefreshInFlight = false
                self.refreshTask = nil
                if !self.isShuttingDown, !Task.isCancelled, let next = self.pendingRefresh {
                    self.pendingRefresh = nil
                    self.refreshAll(
                        silent: next.silent,
                        alsoRefreshCatalog: next.alsoRefreshCatalog,
                        catalogTargetDeviceId: next.catalogTargetDeviceId,
                        skipIfBusy: false
                    )
                } else {
                    self.isRefreshing = false
                }
            }

            async let tsIpTask = Self.detectTailscaleIPv4(tracker: tracker)
            let detectedIp = await tsIpTask
            guard !Task.isCancelled, !self.isShuttingDown else { return }
            self.localTailscaleIp = detectedIp

            guard cliBinaryPath != nil else {
                if !silent {
                    self.errorMessage = strings.binaryMissingWarning
                }
                return
            }

            do {
                let wasGuest = guest
                async let devicesResult: DevicesListResponse = runCliJson(
                    CliCommandBuilder.devicesList(configDir: guest ? FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString).path : nil)
                )
                async let statusResult: StatusResponse = runCliJson(
                    CliCommandBuilder.status(portable: settings.portableMode)
                )
                async let diagResult: DiagnosticsResponse = runCliJson(
                    CliCommandBuilder.diagnostics()
                )
                let (d, s, diag) = try await (devicesResult, statusResult, diagResult)
                guard !Task.isCancelled, !self.isShuttingDown, wasGuest == guest else { return }
                self.devices = d.devices
                self.status = s
                if pendingLoginStart && settings.shouldStartSharing(
                    registered: SMAppService.mainApp.status == .enabled,
                    networkReady: s.tailscale.available && detectedIp != nil
                ) {
                    setHostEnabled(true)
                }
                self.diagnostics = diag
                if !silent {
                    self.errorMessage = nil
                }
                if alsoRefreshCatalog {
                    self.refreshCatalog(targetDeviceId: catalogTargetDeviceId)
                }
            } catch {
                if !silent && !Task.isCancelled && !self.isShuttingDown {
                    self.errorMessage = error.localizedDescription
                }
            }
        }
    }

    // MARK: - Host (`host --serve`) lifecycle

    func setHostEnabled(_ enabled: Bool) {
        pendingLoginStart = false
        if enabled {
            startHost()
        } else {
            stopHost()
        }
    }

    func toggleHost() {
        setHostEnabled(!hostState.isRunning)
    }

    private func startHost() {
        guard !isShuttingDown, !guest, !hostState.isRunning else { return }
        guard let cliPath = resolver.resolveQuickmoteCli() else {
            hostState = .error(strings.binaryMissingWarning)
            return
        }
        guard let bindIp = effectiveBindIp else {
            hostState = .error(QuickmoteEngineError.noBindAddress.localizedDescription)
            errorMessage = QuickmoteEngineError.noBindAddress.localizedDescription
            return
        }

        hostBindIp = bindIp
        hostStoppingIntentionally = false
        hostStderrLines = []
        hostNotice = nil
        errorMessage = nil
        hostState = .starting

        let bindAddress = "\(bindIp):\(settings.hostPort)"
        let args = CliCommandBuilder.hostServe(
            bindAddress: bindAddress,
            cursorMode: settings.cursorMode,
            appInputMode: settings.appInputMode,
            fps: settings.hostFps,
            allowLoopback: settings.allowLoopback,
            bitrateKbps: settings.maxBitrateKbps,
            qualityProfile: settings.qualityProfile,
            resolutionScale: settings.resolutionScale
        )

        let process = Process()
        process.executableURL = URL(fileURLWithPath: cliPath)
        process.arguments = args
        process.environment = ManagedProcessRunner.childEnvironment()

        let stderrPipe = Pipe()
        let stdoutPipe = Pipe()
        process.standardError = stderrPipe
        process.standardOutput = stdoutPipe

        let lineAccumulator = HostLineBuffer()
        stderrPipe.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let data = handle.availableData
            if data.isEmpty {
                handle.readabilityHandler = nil
                return
            }
            let lines = lineAccumulator.append(data)
            guard !lines.isEmpty else { return }
            Task { @MainActor [weak self] in
                guard let self else { return }
                for line in lines {
                    self.handleHostStderrLine(line)
                }
            }
        }

        // Drain stdout so the child process never blocks on a full pipe.
        stdoutPipe.fileHandleForReading.readabilityHandler = { handle in
            let data = handle.availableData
            if data.isEmpty {
                handle.readabilityHandler = nil
            }
        }

        process.terminationHandler = { [weak self] proc in
            stderrPipe.fileHandleForReading.readabilityHandler = nil
            stdoutPipe.fileHandleForReading.readabilityHandler = nil
            let remainingData = stderrPipe.fileHandleForReading.readDataToEndOfFile()
            var trailingLines = lineAccumulator.append(remainingData)
            trailingLines.append(contentsOf: lineAccumulator.flushRemaining())
            let exitCode = proc.terminationStatus
            let reason = proc.terminationReason
            Task { @MainActor [weak self] in
                guard let self else { return }
                for line in trailingLines {
                    self.handleHostStderrLine(line)
                }
                if self.hostProcess === proc {
                    self.hostProcess = nil
                }
                if self.hostStoppingIntentionally || (reason == .exit && exitCode == 0) {
                    self.hostState = .stopped
                } else {
                    let detail = self.hostStderrLines.isEmpty
                        ? "Host exited with code \(exitCode)"
                        : self.hostStderrLines.joined(separator: "\n")
                    self.hostState = .error(detail)
                }
            }
        }

        do {
            try process.run()
            self.hostProcess = process
        } catch {
            stderrPipe.fileHandleForReading.readabilityHandler = nil
            stdoutPipe.fileHandleForReading.readabilityHandler = nil
            hostState = .error(error.localizedDescription)
        }
    }

    func stopHost() {
        hostStoppingIntentionally = true
        hostNotice = nil
        if let proc = hostProcess {
            hostProcess = nil
            terminateLongLivedInBackground([proc], initialSignal: SIGINT, graceSeconds: 1.2)
        }
        hostState = .stopped
    }

    private func handleHostStderrLine(_ line: String) {
        let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }

        if let event = HostEventParser.parse(line: trimmed) {
            switch event {
            case .ready(let port, let fingerprint):
                hostState = .listening(address: "\(hostBindIp):\(port)", fingerprint: fingerprint)
            case .connected:
                let addr = hostState.listeningAddress ?? "\(hostBindIp):\(settings.hostPort)"
                let fp = hostState.fingerprint ?? status?.fingerprint ?? ""
                hostNotice = nil
                hostState = .clientConnected(address: addr, fingerprint: fp)
            case .disconnected:
                let addr = hostState.listeningAddress ?? "\(hostBindIp):\(settings.hostPort)"
                let fp = hostState.fingerprint ?? status?.fingerprint ?? ""
                hostState = .listening(address: addr, fingerprint: fp)
            case .rejected(let reason):
                hostNotice = HostNotice(rejectionReason: reason)
            case .paired(let peer):
                pairedPeer = peer
                hostNotice = .message("\(strings.hostPairedNotice): \(peer)")
                refreshAll()
            }
        } else {
            hostStderrLines.append(trimmed)
            if hostStderrLines.count > 12 {
                hostStderrLines.removeFirst(hostStderrLines.count - 12)
            }
        }
    }

    // MARK: - Outgoing remote viewer sessions (`connect` / `disconnect`)

    func isConnected(deviceId: String) -> Bool {
        activeSessionIds.contains(deviceId)
    }

    var guest: Bool { settings.portableMode && !settings.rememberPairing }

    private func detectPreferredDisplaySize() -> (width: Int, height: Int)? {
        guard let screen = NSApp?.keyWindow?.screen ?? NSScreen.main ?? NSScreen.screens.first else {
            return nil
        }
        let scale = screen.backingScaleFactor > 0 ? screen.backingScaleFactor : 1.0
        let width = Int((screen.frame.size.width * scale).rounded())
        let height = Int((screen.frame.size.height * scale).rounded())
        guard width > 0, height > 0 else {
            return nil
        }
        return (width, height)
    }

    func connect(to device: DeviceEntry, invitation: String? = nil, pin: String? = nil) {
        guard !guest || invitation != nil else { return }
        guard !activeSessionIds.contains(device.deviceId) else { return }
        guard let cliPath = resolver.resolveQuickmoteCli() else {
            errorMessage = strings.binaryMissingWarning
            return
        }

        let deviceIsLoopback = device.address?.hasPrefix("127.0.0.1:") == true
            || device.address?.hasPrefix("[::1]:") == true

        let preferredDisplaySize = detectPreferredDisplaySize()

        // Run the viewer window directly IN-PROCESS inside Quickmote.app via `--render stdio-pipe`
        // so CGEventTap executes inside the main LaunchServices `io.quickmote.app` process (which
        // holds Accessibility & Input Monitoring TCC permissions) without spawning a second Dock icon.
        let args = CliCommandBuilder.connect(
            target: invitation == nil ? device.deviceId : (device.address ?? ""),
            viewerBin: nil,
            language: settings.language,
            inputMode: settings.inputMode,
            reconnectWindowSecs: settings.reconnectWindowSecs,
            portable: settings.portableMode,
            rememberPairing: settings.rememberPairing,
            allowLoopback: settings.allowLoopback || deviceIsLoopback,
            useStdioPipe: true,
            pairOnConnect: invitation != nil,
            fingerprint: pin,
            preferredWidth: preferredDisplaySize?.width,
            preferredHeight: preferredDisplaySize?.height
        )

        let viewerLanguage: ViewerLanguage = (settings.language == .pl) ? .pl : .en
        let viewerOptions = ViewerCliOptions(
            language: viewerLanguage,
            windowTitle: device.name,
            hudVisible: false,
            enableInput: true,
            inputModeLabel: settings.inputMode.rawValue,
            touchpadPassthrough: true,
            showLocalCursor: settings.cursorMode == .local,
            isAppWindow: false,
            deviceBadge: device.name,
            enableCornerDwell: settings.enableCornerDwell,
            gameModeEnabled: settings.gameModeEnabled
        )

        startViewerSession(
            sessionKey: device.deviceId,
            cliPath: cliPath,
            args: args,
            viewerOptions: viewerOptions,
            invitation: invitation,
            isAppSession: false
        )
    }

    private func startViewerSession(
        sessionKey: String,
        cliPath: String,
        args: [String],
        viewerOptions: ViewerCliOptions,
        invitation: String?,
        isAppSession: Bool
    ) {
        guard !isShuttingDown else { return }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: cliPath)
        process.arguments = args
        process.environment = ManagedProcessRunner.childEnvironment()

        let videoPipe = Pipe()
        let inputPipe = Pipe()
        let stderrPipe = Pipe()
        process.standardOutput = videoPipe
        process.standardInput = inputPipe
        process.standardError = stderrPipe

        let viewerController = ViewerSessionWindowController(
            options: viewerOptions,
            videoReadHandle: videoPipe.fileHandleForReading,
            inputWriteHandle: inputPipe.fileHandleForWriting
        )
        viewerController.captureGestures = settings.captureGestures
        viewerController.onGesturePermissionChanged = { [weak self] in
            self?.updateGesturePermission()
        }
        viewerController.onWindowClosed = { [weak self] in
            self?.disconnect(deviceId: sessionKey)
        }

        let lineAccumulator = HostLineBuffer()
        let stderrCollector = TextCollector()
        stderrPipe.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let data = handle.availableData
            if data.isEmpty {
                handle.readabilityHandler = nil
                return
            }
            let lines = lineAccumulator.append(data)
            for line in lines {
                if let seconds = ClientEventParser.retryRemaining(line: line) {
                    Task { @MainActor [weak self] in
                        guard let self, self.activeConnections[sessionKey] === process else { return }
                        self.waitForFrame(sessionKey, state: .retry(seconds))
                        self.activeViewers[sessionKey]?.beginReconnecting(
                            reason: WaitingState.retry(seconds).label(self.setup)
                        )
                    }
                } else if let negotiated = ClientEventParser.parse(line: line) {
                    Task { @MainActor [weak self] in
                        guard let self, self.activeConnections[sessionKey] === process else { return }
                        if self.waiting[sessionKey] != nil {
                            self.waiting[sessionKey] = .ready
                        }
                        if !negotiated.inputEnabled {
                            self.hostNotice = .message(self.setup.negotiated(input: false))
                        }
                        self.activeViewers[sessionKey]?.applyNegotiatedFeatures(
                            inputEnabled: negotiated.inputEnabled,
                            touchpadPassthrough: negotiated.touchpadPassthrough,
                            showLocalCursor: negotiated.clientCursorEnabled,
                            appResizeEnabled: negotiated.appResizeEnabled
                        )
                    }
                } else {
                    stderrCollector.append(Data((line + "\n").utf8))
                }
            }
        }

        process.terminationHandler = { [weak self] proc in
            stderrPipe.fileHandleForReading.readabilityHandler = nil
            let remaining = lineAccumulator.flushRemaining()
            for line in remaining where ClientEventParser.parse(line: line) == nil {
                stderrCollector.append(Data((line + "\n").utf8))
            }
            let exitCode = proc.terminationStatus
            let reason = proc.terminationReason
            let errText = stderrCollector.snapshot()
            Task { @MainActor [weak self] in
                guard let self else { return }
                guard self.activeConnections[sessionKey] === proc else { return }
                self.waiting[sessionKey] = nil
                let wasIntentional = self.intentionallyDisconnectedIds.remove(sessionKey) != nil
                self.activeConnections.removeValue(forKey: sessionKey)
                self.activeSessionIds.remove(sessionKey)
                if let viewer = self.activeViewers.removeValue(forKey: sessionKey) {
                    viewer.onWindowClosed = nil
                    viewer.close()
                }
                if !wasIntentional && reason == .exit && exitCode != 0 && exitCode != 130 {
                    let trimmed = errText.trimmingCharacters(in: .whitespacesAndNewlines)
                    if isAppSession {
                        self.errorMessage = trimmed.isEmpty
                            ? self.setup.hostHelp
                            : CatalogNoticeFormatter.format(errorMessage: trimmed, language: self.settings.language)
                    } else {
                        self.errorMessage = invitation != nil && trimmed.contains("pair")
                            ? self.setup.failed
                            : self.setup.hostHelp
                    }
                }
                self.refreshAll(silent: true)
            }
        }

        do {
            intentionallyDisconnectedIds.remove(sessionKey)
            if let invitation {
                try inputPipe.fileHandleForWriting.write(contentsOf: Data((invitation + "\n").utf8))
            }
            try process.run()
            // Close the child-owned pipe ends in the parent so EOF propagates cleanly on exit.
            try? videoPipe.fileHandleForWriting.close()
            try? inputPipe.fileHandleForReading.close()
            activeConnections[sessionKey] = process
            activeViewers[sessionKey] = viewerController
            activeSessionIds.insert(sessionKey)
            waitForFrame(sessionKey, state: .connecting)
            errorMessage = nil
            viewerController.show()
        } catch {
            stderrPipe.fileHandleForReading.readabilityHandler = nil
            viewerController.cleanup()
            errorMessage = error.localizedDescription
        }
    }

    private func waitForFrame(_ deviceId: String, state: WaitingState) {
        guard let viewer = activeViewers[deviceId] else { return }
        waiting[deviceId] = state
        viewer.onNextFrame { [weak self] in self?.waiting[deviceId] = nil }
    }

    func disconnect(deviceId: String) {
        waiting[deviceId] = nil
        intentionallyDisconnectedIds.insert(deviceId)
        if let viewer = activeViewers.removeValue(forKey: deviceId) {
            viewer.onWindowClosed = nil
            viewer.close()
        }
        if let proc = activeConnections.removeValue(forKey: deviceId) {
            activeSessionIds.remove(deviceId)
            terminateLongLivedInBackground([proc], initialSignal: SIGINT, graceSeconds: 1.2)
            return
        }
        Task {
            _ = try? await runCliRaw(CliCommandBuilder.disconnect(target: deviceId))
            self.activeSessionIds.remove(deviceId)
            self.refreshAll(silent: true)
        }
    }

    // MARK: - Device & Pairing Mutations

    func addDevice(
        name: String,
        address: String,
        fingerprint: String,
        permissions: PermissionSet,
        favorite: Bool
    ) async throws {
        _ = try await runCliRaw(
            CliCommandBuilder.devicesAdd(
                name: name,
                address: address,
                fingerprint: fingerprint,
                permissions: permissions,
                favorite: favorite
            )
        )
        refreshAll(silent: true)
    }

    func updatePermissions(deviceId: String, permissions: PermissionSet) async throws {
        _ = try await runCliRaw(
            CliCommandBuilder.devicesSetPermissions(deviceId: deviceId, permissions: permissions)
        )
        refreshAll(silent: true)
    }

    func applyAccessPreset(
        deviceId: String,
        preset: PermissionPresetChoice,
        allowedAppIds: [String] = []
    ) async throws {
        _ = try await runCliRaw(
            CliCommandBuilder.accessSetPreset(
                deviceId: deviceId,
                preset: preset,
                allowedAppIds: allowedAppIds
            )
        )
        refreshAll(silent: true)
    }

    func toggleFavorite(device: DeviceEntry) {
        Task {
            do {
                _ = try await runCliRaw(
                    CliCommandBuilder.devicesSetFavorite(
                        deviceId: device.deviceId,
                        favorite: !device.favorite
                    )
                )
                self.refreshAll(silent: true)
            } catch {
                self.errorMessage = error.localizedDescription
            }
        }
    }

    func revoke(deviceId: String) {
        if activeSessionIds.contains(deviceId) {
            disconnect(deviceId: deviceId)
        }
        let appPrefix = "app::\(deviceId)::"
        for sessionKey in Array(activeSessionIds) where sessionKey.hasPrefix(appPrefix) {
            disconnect(deviceId: sessionKey)
        }
        catalogApps.removeAll { $0.hostDeviceId == deviceId }
        catalogNoticesByDeviceId.removeValue(forKey: deviceId)
        Task {
            do {
                _ = try await runCliRaw(CliCommandBuilder.devicesRevoke(deviceId: deviceId))
                self.refreshAll(silent: true)
            } catch {
                self.errorMessage = error.localizedDescription
            }
        }
    }

    func generatePairingCode() async throws -> PairGenerateResponse {
        guard canInvite, let addr = hostState.listeningAddress else { throw QuickmoteEngineError.noBindAddress }
        let response: PairGenerateResponse = try await runCliJson(
            CliCommandBuilder.pairGenerate(
                hostName: hostDisplayName,
                address: addr,
                ttlSecs: 300,
                requireApproval: true
            )
        )
        refreshAll(silent: true)
        return response
    }

    func approveInvitation(_ code: String) async throws {
        guard canInvite else { throw QuickmoteEngineError.noBindAddress }
        _ = try await runCliRaw(["pair", "--approve-stdin"], input: code)
    }

    func acceptPairing(
        code: String,
        peerName: String,
        peerFingerprint: String,
        permissions: PermissionSet
    ) async throws -> PairAcceptResponse {
        let response: PairAcceptResponse = try await runCliJson(
            CliCommandBuilder.pairAccept(
                code: code,
                peerName: peerName,
                peerFingerprint: peerFingerprint,
                permissions: permissions
            )
        )
        refreshAll(silent: true)
        return response
    }

    func pairRemote(
        remoteAddress: String,
        code: String,
        peerName: String? = nil,
        expectedFingerprint: String? = nil,
        favorite: Bool = false
    ) async -> Bool {
        do {
            if guest {
                let address = CliCommandBuilder.normalizeRemoteAddress(remoteAddress)
                let device = DeviceEntry(deviceId: address, name: peerName ?? address, address: address,
                                         paired: false, favorite: false, online: true, connectionType: "manual",
                                         permissions: nil, canConnect: false, canWake: false)
                connect(to: device, invitation: code, pin: expectedFingerprint)
                return activeSessionIds.contains(address)
            }
            let paired: PairRemoteResponse = try await runCliJson(
                CliCommandBuilder.pairRemote(
                    remoteAddress: remoteAddress,
                    code: code,
                    clientName: hostDisplayName,
                    peerName: peerName,
                    expectedFingerprint: expectedFingerprint,
                    favorite: favorite,
                    allowLoopback: settings.allowLoopback
                ),
                timeoutSeconds: 25.0
            )
            guard !Task.isCancelled, !guest else { return false }
            let device = DeviceEntry(deviceId: paired.hostDeviceId, name: paired.hostName,
                                     address: paired.address, paired: true, favorite: favorite, online: true,
                                     connectionType: "manual", permissions: paired.permissions,
                                     canConnect: true, canWake: false)
            connect(to: device)
            refreshAll(silent: true)
            return true
        } catch {
            errorMessage = setup.failed
            return false
        }
    }

    func shutdownAllProcesses() {
        isShuttingDown = true
        pendingRefresh = nil

        refreshTimer?.invalidate()
        refreshTimer = nil

        refreshTask?.cancel()
        refreshTask = nil
        catalogRefreshTask?.cancel()
        catalogRefreshTask = nil

        hostStoppingIntentionally = true
        var allLongLived: [Process] = []
        if let hostProc = hostProcess {
            allLongLived.append(hostProc)
        }
        hostProcess = nil
        hostState = .stopped

        for (_, viewer) in activeViewers {
            viewer.onWindowClosed = nil
            viewer.cleanup()
        }
        activeViewers.removeAll()
        waiting.removeAll()

        for (deviceId, proc) in activeConnections {
            intentionallyDisconnectedIds.insert(deviceId)
            allLongLived.append(proc)
        }
        activeConnections.removeAll()
        activeSessionIds.removeAll()

        allLongLived.append(contentsOf: longLivedTeardownTracker.drainProcesses(closeTracker: true))

        // Terminate and reap all tracked in-flight short-lived CLI processes first.
        processTracker.terminateAllAndClose(graceSeconds: 0.4)

        // Gracefully terminate, escalate if needed, and reap host + viewer connection processes.
        ManagedProcessRunner.terminateGracefully(
            allLongLived,
            initialSignal: SIGINT,
            graceSeconds: 1.2
        )
    }

    private func terminateLongLivedInBackground(
        _ processes: [Process],
        initialSignal: Int32 = SIGINT,
        graceSeconds: TimeInterval = 1.2
    ) {
        let launched = processes.filter { $0.processIdentifier > 0 }
        guard !launched.isEmpty else { return }
        let tracker = longLivedTeardownTracker
        for proc in launched {
            tracker.register(proc)
        }
        DispatchQueue.global(qos: .userInitiated).async {
            ManagedProcessRunner.terminateGracefully(
                launched,
                initialSignal: initialSignal,
                graceSeconds: graceSeconds
            )
            for proc in launched {
                tracker.unregister(proc)
            }
        }
    }

    func copyToPasteboard(_ text: String) {
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString(text, forType: .string)
    }

    // MARK: - Async Process Execution Helpers

    private func runCliJson<T: Decodable & Sendable>(
        _ arguments: [String],
        timeoutSeconds: TimeInterval = 15.0
    ) async throws -> T {
        let output = try await runCliRaw(arguments, timeoutSeconds: timeoutSeconds)
        do {
            return try JSONDecoder().decode(T.self, from: Data(output.stdout.utf8))
        } catch {
            throw QuickmoteEngineError.invalidJson(error.localizedDescription)
        }
    }

    private func runCliRaw(
        _ arguments: [String],
        input: String? = nil,
        timeoutSeconds: TimeInterval = 15.0
    ) async throws -> ProcessOutput {
        guard !isShuttingDown else {
            throw ManagedProcessError.cancelled(executable: cliBinaryPath ?? "quickmote-cli")
        }
        guard let cliPath = resolver.resolveQuickmoteCli() else {
            throw QuickmoteEngineError.cliNotFound(settings.language)
        }
        let output = try await Self.executeProcess(
            executable: cliPath,
            arguments: arguments,
            input: input,
            timeoutSeconds: timeoutSeconds,
            tracker: processTracker
        )
        if output.exitCode != 0 {
            let errText = output.stderr.isEmpty ? output.stdout : output.stderr
            throw QuickmoteEngineError.commandFailed(status: output.exitCode, message: errText)
        }
        return output
    }

    private nonisolated static func detectTailscaleIPv4(tracker: ManagedProcessTracker) async -> String? {
        let candidates = [
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            "/opt/homebrew/bin/tailscale",
            "/usr/local/bin/tailscale",
            "/usr/bin/tailscale",
        ]
        // Tailscale.app's binary is dual-mode (GUI + CLI). When launched from a GUI app
        // without a terminal environment, it attempts to launch the Tailscale GUI and exits 0
        // with an error message on stdout unless TAILSCALE_BE_CLI=1 is set.
        let cliEnv = ["TAILSCALE_BE_CLI": "1"]
        for binary in candidates where FileManager.default.isExecutableFile(atPath: binary) {
            if let result = try? await executeProcess(
                executable: binary,
                arguments: ["ip", "-4"],
                extraEnvironment: cliEnv,
                timeoutSeconds: 10.0,
                tracker: tracker
            ),
               result.exitCode == 0,
               let ip = TailscaleOutputParser.firstIPv4(in: result.stdout)
            {
                return ip
            }
        }
        return nil
    }

    private nonisolated static func executeProcess(
        executable: String,
        arguments: [String],
        input: String? = nil,
        extraEnvironment: [String: String]? = nil,
        timeoutSeconds: TimeInterval = 15.0,
        tracker: ManagedProcessTracker
    ) async throws -> ProcessOutput {
        if Task.isCancelled {
            throw CancellationError()
        }
        return try await withCheckedThrowingContinuation { continuation in
            DispatchQueue.global(qos: .userInitiated).async {
                do {
                    let result = try ManagedProcessRunner.runSynchronously(
                        executable: executable,
                        arguments: arguments,
                        input: input,
                        extraEnvironment: extraEnvironment,
                        timeoutSeconds: timeoutSeconds,
                        tracker: tracker
                    )
                    continuation.resume(returning: result)
                } catch {
                    continuation.resume(throwing: error)
                }
            }
        }
    }
}

/// Thread-safe incremental UTF-8 line buffer for streaming child process stderr.
private final class HostLineBuffer: @unchecked Sendable {
    private let lock = NSLock()
    private var buffer = Data()

    func append(_ data: Data) -> [String] {
        lock.lock()
        defer { lock.unlock() }
        buffer.append(data)
        var lines: [String] = []
        while let newlineIndex = buffer.firstIndex(of: 0x0A) {
            let lineData = buffer[..<newlineIndex]
            buffer.removeSubrange(...newlineIndex)
            lines.append(String(decoding: lineData, as: UTF8.self))
        }
        return lines
    }

    func flushRemaining() -> [String] {
        lock.lock()
        defer { lock.unlock() }
        guard !buffer.isEmpty else { return [] }
        let trailing = String(decoding: buffer, as: UTF8.self)
        buffer.removeAll()
        return trailing.isEmpty ? [] : [trailing]
    }
}

/// Thread-safe bounded text collector for child process stderr error capture.
private final class TextCollector: @unchecked Sendable {
    private let lock = NSLock()
    private var text = ""

    func append(_ data: Data) {
        lock.lock()
        defer { lock.unlock() }
        if text.count < 8192 {
            text.append(String(decoding: data, as: UTF8.self))
        }
    }

    func snapshot() -> String {
        lock.lock()
        defer { lock.unlock() }
        return text
    }
}

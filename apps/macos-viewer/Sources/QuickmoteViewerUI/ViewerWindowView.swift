import QuickmoteViewerCore
import SwiftUI

/// Main viewer UI combining the live CALayer video surface, auto-hiding top toolbar,
/// and toggleable EN/PL diagnostics HUD overlay.
struct ViewerWindowView: View {
    @ObservedObject var state: ViewerState

    @State private var toolbarVisible = true
    @State private var hoveringToolbar = false
    @State private var hideTask: Task<Void, Never>?

    var body: some View {
        let strings = state.strings

        ZStack {
            Color.black.ignoresSafeArea()

            // Live video canvas
            VideoSurfaceView(
                inputEnabled: state.inputEnabled && state.inputCaptureActive,
                touchpadPassthrough: state.touchpadPassthroughEnabled,
                hideLocalCursor: !state.showLocalCursor
                    && state.inputEnabled
                    && state.inputCaptureActive
                    && !hoveringToolbar
                    && state.hasActiveFrame,
                videoResolution: state.currentResolution,
                onAttachView: { view in
                    state.attachVideoView(view)
                },
                onPointerMove: { xNorm, yNorm in
                    state.emitPointerMove(xNorm: xNorm, yNorm: yNorm)
                },
                onMouseButton: { button, buttonState, xNorm, yNorm in
                    state.emitMouseButton(
                        button: button,
                        state: buttonState,
                        xNorm: xNorm,
                        yNorm: yNorm
                    )
                },
                onMouseScroll: { dx120, dy120 in
                    state.emitMouseScroll(dx120: dx120, dy120: dy120)
                },
                onTouchpadTouches: { touches in
                    state.onTrackpadTouches?(touches)
                }
            )
            .ignoresSafeArea()

            // Empty / waiting / error placeholder when no video frame is displayed yet
            if !state.hasActiveFrame {
                placeholderView(strings: strings)
            }

            // Diagnostics HUD overlay (top-left)
            if state.hudVisible {
                VStack {
                    HStack {
                        DiagnosticsHudCard(
                            strings: strings,
                            telemetry: state.telemetry,
                            resolution: state.currentResolution,
                            renderStats: state.renderStats,
                            localDecodeStats: state.localDecodeStats,
                            coalescedFrames: state.coalescedFrames,
                            streamPhase: state.streamPhase,
                            inputEnabled: state.inputEnabled,
                            inputCaptureActive: state.inputCaptureActive,
                            inputEventsEmitted: state.inputEventsEmitted,
                            inputModeLabel: state.inputModeLabel,
                            gestureInterception: state.gestureInterception
                        )
                        Spacer()
                    }
                    Spacer()
                }
                .padding(.top, hudTopPadding)
                .padding(.leading, 16)
                .animation(.easeInOut(duration: 0.18), value: hudTopPadding)
            }

            // Auto-hiding top toolbar + optional macOS gesture-permission banner
            VStack(spacing: 0) {
                topToolbar(strings: strings)
                    .opacity(shouldShowToolbar ? 1.0 : 0.0)
                    .allowsHitTesting(shouldShowToolbar)
                    .animation(.easeInOut(duration: 0.2), value: shouldShowToolbar)
                    .onHover { inside in
                        hoveringToolbar = inside
                        if inside {
                            revealToolbarTemporarily()
                        } else {
                            scheduleToolbarHide()
                        }
                    }

                if shouldShowGestureBanner {
                    gesturePermissionBanner(strings: strings)
                }

                // Thin top reveal strip when toolbar is hidden
                Color.clear
                    .frame(height: 24)
                    .contentShape(Rectangle())
                    .onHover { inside in
                        if inside {
                            revealToolbarTemporarily()
                        }
                    }

                Spacer()
            }
        }
        .frame(minWidth: 640, minHeight: 360)
        .onHover { inside in
            if inside {
                revealToolbarTemporarily()
            }
        }
        .onAppear {
            scheduleToolbarHide()
        }
        .onDisappear {
            hideTask?.cancel()
        }
    }

    private var shouldShowGestureBanner: Bool {
        state.inputEnabled
            && !state.gestureInterception.isBlockingMacOsGestures
            && !state.gestureBannerDismissed
    }

    private var hudTopPadding: CGFloat {
        let base: CGFloat = shouldShowToolbar ? 56 : 16
        return shouldShowGestureBanner ? base + 56 : base
    }

    private var shouldShowToolbar: Bool {
        if hoveringToolbar || !state.hasActiveFrame || shouldShowGestureBanner {
            return true
        }
        if case .ended = state.streamPhase {
            return true
        }
        if case .error = state.streamPhase {
            return true
        }
        return toolbarVisible
    }

    @ViewBuilder
    private func gesturePermissionBanner(strings: LocalizedStrings) -> some View {
        HStack(spacing: 10) {
            Image(systemName: "hand.draw.fill")
                .foregroundColor(.orange)
            Text(strings.gesturePermissionBannerText)
                .font(.system(size: 12, weight: .medium))
                .foregroundColor(.white)
                .lineLimit(2)

            Spacer(minLength: 8)

            Button(strings.grantAccessibilityButton) {
                state.onRequestAccessibilityPermission?()
            }
            .buttonStyle(.borderedProminent)
            .tint(.orange)
            .controlSize(.small)

            Button(strings.inputMonitoringButton) {
                state.onOpenInputMonitoringSettings?()
            }
            .buttonStyle(.bordered)
            .controlSize(.small)

            Button {
                state.gestureBannerDismissed = true
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundColor(.white.opacity(0.75))
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(Color.orange.opacity(0.24))
        .background(.ultraThinMaterial)
        .overlay(
            Rectangle()
                .frame(height: 1)
                .foregroundColor(.orange.opacity(0.45)),
            alignment: .bottom
        )
    }

    @ViewBuilder
    private func topToolbar(strings: LocalizedStrings) -> some View {
        HStack(spacing: 12) {
            statusBadge(strings: strings)

            Spacer()

            if state.inputEnabled {
                Button(action: { state.toggleInputCapture() }) {
                    HStack(spacing: 6) {
                        Circle()
                            .fill(state.inputCaptureActive ? Color.green : Color.orange)
                            .frame(width: 7, height: 7)
                        Text(state.inputCaptureActive ? strings.releaseKeyboard : strings.captureKeyboard)
                            .font(.system(size: 12, weight: .medium))
                    }
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }

            Button(action: { state.toggleLanguage() }) {
                Text(state.language == .en ? "EN" : "PL")
                    .font(.system(size: 11, weight: .semibold, design: .monospaced))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
            }
            .buttonStyle(.bordered)
            .controlSize(.small)

            Button(action: { state.toggleHud() }) {
                Text(state.hudVisible ? strings.hideDiagnostics : strings.showDiagnostics)
                    .font(.system(size: 12, weight: .medium))
            }
            .buttonStyle(.bordered)
            .controlSize(.small)

            Button(action: { state.requestClose() }) {
                Text(strings.close)
                    .font(.system(size: 12, weight: .medium))
            }
            .buttonStyle(.borderedProminent)
            .tint(.red.opacity(0.85))
            .controlSize(.small)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(.ultraThinMaterial)
        .overlay(
            Rectangle()
                .frame(height: 1)
                .foregroundColor(.white.opacity(0.12)),
            alignment: .bottom
        )
    }

    @ViewBuilder
    private func statusBadge(strings: LocalizedStrings) -> some View {
        let (dotColor, label): (Color, String) = {
            switch state.streamPhase {
            case .waiting:
                return (.orange, strings.waitingForVideoStream)
            case .streaming:
                return (.green, state.telemetry?.statusText ?? state.effectiveWindowTitle)
            case .ended:
                return (.gray, strings.streamEnded)
            case .error(let msg):
                return (.red, "\(strings.streamError): \(msg)")
            }
        }()

        HStack(spacing: 8) {
            Circle()
                .fill(dotColor)
                .frame(width: 8, height: 8)
            Text(label)
                .font(.system(size: 12, weight: .medium))
                .foregroundColor(.white)
                .lineLimit(1)
        }
    }

    @ViewBuilder
    private func placeholderView(strings: LocalizedStrings) -> some View {
        VStack(spacing: 12) {
            switch state.streamPhase {
            case .waiting:
                ProgressView()
                    .controlSize(.regular)
                    .tint(.white)
                Text(strings.waitingForVideoStream)
                    .font(.system(size: 15, weight: .medium))
                    .foregroundColor(.white.opacity(0.85))
            case .streaming:
                Text(strings.waitingForVideoStream)
                    .font(.system(size: 15, weight: .medium))
                    .foregroundColor(.white.opacity(0.85))
            case .ended:
                Text(strings.streamEnded)
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundColor(.white.opacity(0.9))
            case .error(let detail):
                Text(strings.streamError)
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundColor(.red)
                Text(detail)
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundColor(.white.opacity(0.75))
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 480)
            }

            Text(strings.toggleDiagnosticsHint)
                .font(.system(size: 12))
                .foregroundColor(.white.opacity(0.55))
        }
        .padding(24)
    }

    private func revealToolbarTemporarily() {
        toolbarVisible = true
        scheduleToolbarHide()
    }

    private func scheduleToolbarHide() {
        hideTask?.cancel()
        hideTask = Task {
            try? await Task.sleep(nanoseconds: 2_500_000_000)
            if !Task.isCancelled && !hoveringToolbar {
                toolbarVisible = false
            }
        }
    }
}

/// Translucent diagnostics HUD displaying structured stream, pipeline, and input metrics in EN/PL.
private struct DiagnosticsHudCard: View {
    let strings: LocalizedStrings
    let telemetry: TelemetrySnapshot?
    let resolution: (width: UInt32, height: UInt32)?
    let renderStats: RenderLatencyStats?
    let localDecodeStats: RenderLatencyStats?
    let coalescedFrames: UInt64
    let streamPhase: StreamPhase
    let inputEnabled: Bool
    let inputCaptureActive: Bool
    let inputEventsEmitted: UInt64
    let inputModeLabel: String
    let gestureInterception: GestureInterceptionState

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(strings.diagnosticsTitle)
                .font(.system(size: 12, weight: .bold))
                .foregroundColor(.white)
                .padding(.bottom, 2)

            metricRow(strings.status, formattedStatus)

            sectionHeader(strings.sectionStream)
            metricRow(strings.resolution, formattedResolutionAndFps)
            if let presentFps = formattedPresentFps {
                metricRow(strings.presentFpsLabel, presentFps)
            }
            metricRow(strings.codec, telemetry?.codec ?? "—")
            metricRow(strings.encoderBackend, formattedEncoder)
            metricRow(strings.decoderBackend, formattedDecoder)
            metricRow(strings.bitrate, formattedBitrate)
            if let qualityMode = telemetry?.qualityMode, !qualityMode.isEmpty {
                metricRow(strings.qualityModeLabel, qualityMode)
            }
            if let contentMode = telemetry?.contentMode, !contentMode.isEmpty {
                metricRow(strings.contentModeLabel, contentMode)
            }

            sectionHeader(strings.sectionPipeline)
            metricRow(strings.captureLatency, formattedMs(telemetry?.captureP50Ms))
            metricRow(strings.encodeLatency, formattedMs(telemetry?.encodeP50Ms))
            metricRow(strings.rtt, formattedMs(telemetry?.rttMs))
            metricRow(strings.decodeLatency, formattedDecodeLatency)
            if let queueWait = telemetry?.queueWaitP50Ms {
                metricRow(strings.queueWaitLatency, formattedQueueLatency(queueWait))
            }
            metricRow(strings.renderLatency, formattedRenderLatency)
            if let frameInterval = formattedFrameInterval {
                metricRow(strings.frameIntervalLabel, frameInterval)
            }
            if let stutters = formattedStutters100Ms {
                metricRow(strings.stutters100MsLabel, stutters)
            }
            metricRow(strings.renderedFrames, "\(renderStats?.renderedFrameCount ?? 0)")

            sectionHeader(strings.sectionTransport)
            metricRow(strings.connectionLabel, formattedConnection)
            metricRow(strings.droppedFrames, formattedDroppedFrames)
            if let keyframes = telemetry?.keyframeRequests, keyframes > 0 {
                metricRow(strings.keyframeRequestsLabel, "\(keyframes)")
            }
            if let recovery = formattedRecoveryNackFec {
                metricRow(recovery.label, recovery.value)
            }
            metricRow(strings.inputControl, formattedInputControl)
            if inputEnabled {
                metricRow(strings.trackpadGesturesLabel, formattedGestureInterception)
            }
            if let clickP50 = telemetry?.clickToDisplayP50Ms {
                metricRow(strings.clickToDisplayLatency, formattedMs(clickP50))
            }

            Divider()
                .background(Color.white.opacity(0.2))
                .padding(.vertical, 2)

            if inputEnabled && inputCaptureActive {
                Text(strings.releaseCaptureHint)
                    .font(.system(size: 10))
                    .foregroundColor(.white.opacity(0.65))
            } else {
                Text(strings.toggleDiagnosticsHint)
                    .font(.system(size: 10))
                    .foregroundColor(.white.opacity(0.65))
            }
        }
        .padding(12)
        .frame(width: 356, alignment: .leading)
        .background(Color.black.opacity(0.75))
        .cornerRadius(10)
        .overlay(
            RoundedRectangle(cornerRadius: 10)
                .stroke(Color.white.opacity(0.16), lineWidth: 1)
        )
    }

    private func sectionHeader(_ title: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Divider()
                .background(Color.white.opacity(0.15))
                .padding(.top, 2)
            Text(title.uppercased())
                .font(.system(size: 9, weight: .semibold))
                .foregroundColor(.white.opacity(0.55))
        }
    }

    private func metricRow(_ label: String, _ value: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(label)
                .font(.system(size: 11))
                .foregroundColor(.white.opacity(0.72))
            Spacer(minLength: 8)
            Text(value)
                .font(.system(size: 11, weight: .medium, design: .monospaced))
                .foregroundColor(.white)
                .lineLimit(1)
        }
    }

    private var formattedInputControl: String {
        guard inputEnabled else {
            return strings.inputDisabled
        }
        let stateLabel = inputCaptureActive ? strings.inputActive : strings.inputReleased
        let eventCount = max(inputEventsEmitted, telemetry?.inputEventsSent ?? 0)
        if eventCount > 0 {
            return "\(stateLabel) (\(inputModeLabel), \(eventCount))"
        }
        return "\(stateLabel) (\(inputModeLabel))"
    }

    private var formattedGestureInterception: String {
        switch gestureInterception {
        case .hidTap:
            return strings.gesturesExclusiveHid
        case .sessionTap:
            return strings.gesturesExclusiveSession
        case .unavailable:
            return strings.gesturesSharedNeedsAccessibility
        }
    }

    private var formattedStatus: String {
        switch streamPhase {
        case .waiting:
            return telemetry?.statusText ?? strings.waitingForVideoStream
        case .streaming:
            return telemetry?.statusText ?? "Streaming"
        case .ended:
            return strings.streamEnded
        case .error(let msg):
            return "\(strings.streamError): \(msg)"
        }
    }

    private var formattedResolutionAndFps: String {
        let resText: String
        if let w = telemetry?.width, let h = telemetry?.height, w > 0, h > 0 {
            resText = "\(w)x\(h)"
        } else if let res = resolution {
            resText = "\(res.width)x\(res.height)"
        } else {
            resText = "—"
        }
        if let fps = telemetry?.fps {
            return String(format: "%@ @ %.1f FPS", resText, fps)
        }
        return resText
    }

    private var formattedEncoder: String {
        formattedBackendWithAcceleration(
            backend: telemetry?.encoderBackend,
            hardwareAccelerated: telemetry?.encoderHardwareAccelerated
        )
    }

    private var formattedDecoder: String {
        formattedBackendWithAcceleration(
            backend: telemetry?.decoderBackend,
            hardwareAccelerated: telemetry?.hardwareAccelerated
        )
    }

    private func formattedBackendWithAcceleration(
        backend: String?,
        hardwareAccelerated: Bool?
    ) -> String {
        let trimmed = backend?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let accelTag = hardwareAccelerated.map { $0 ? "HW" : "SW" }
        if !trimmed.isEmpty, let accelTag {
            return "\(trimmed) (\(accelTag))"
        }
        if !trimmed.isEmpty {
            return trimmed
        }
        if let accelTag {
            return accelTag
        }
        return "—"
    }

    private var formattedConnection: String {
        guard let rawPath = telemetry?.networkPath?.trimmingCharacters(in: .whitespacesAndNewlines),
              !rawPath.isEmpty
        else {
            return "—"
        }
        let lower = rawPath.lowercased()
        if lower == "direct" {
            return strings.connectionDirect
        }
        if lower == "derp" || lower == "relayed" || lower == "relay" {
            return strings.connectionRelayed
        }
        if lower.contains("derp") || lower.contains("relay") {
            return "\(strings.connectionRelayed) · \(rawPath)"
        }
        if lower.hasPrefix("direct") {
            let suffix = rawPath.dropFirst("direct".count).trimmingCharacters(in: .whitespaces)
            return suffix.isEmpty ? strings.connectionDirect : "\(strings.connectionDirect) \(suffix)"
        }
        return rawPath
    }

    private var formattedBitrate: String {
        guard let kbps = telemetry?.bitrateKbps else { return "—" }
        if kbps >= 1_000.0 {
            return String(format: "%.2f Mbps", kbps / 1_000.0)
        }
        return String(format: "%.0f kbps", kbps)
    }

    private var formattedPresentFps: String? {
        guard let fps = renderStats?.presentFps else { return nil }
        return String(format: "%.1f FPS", fps)
    }

    private var formattedFrameInterval: String? {
        if let p95 = renderStats?.presentIntervalP95Ms,
           let p99 = renderStats?.presentIntervalP99Ms
        {
            return String(format: "%.1f / %.1f ms", p95, p99)
        }
        if let p95 = telemetry?.frameIntervalP95Ms,
           let p99 = telemetry?.frameIntervalP99Ms
        {
            return String(format: "%.1f / %.1f ms", p95, p99)
        }
        if let p95 = telemetry?.frameIntervalP95Ms {
            return String(format: "%.1f ms", p95)
        }
        return nil
    }

    private var formattedStutters100Ms: String? {
        let localReady = renderStats?.presentIntervalP95Ms != nil
        guard localReady || telemetry?.stutterCount100Ms != nil else { return nil }
        let count = max(telemetry?.stutterCount100Ms ?? 0, renderStats?.stutterCount100Ms ?? 0)
        return "\(count)"
    }

    private var formattedDroppedFrames: String {
        if telemetry?.networkDroppedFrames != nil
            || telemetry?.dependencyDroppedFrames != nil
            || telemetry?.renderSkippedFrames != nil
        {
            let net = telemetry?.networkDroppedFrames ?? 0
            let dep = telemetry?.dependencyDroppedFrames ?? 0
            let skip = max(telemetry?.renderSkippedFrames ?? 0, coalescedFrames)
            let total = net + dep + skip
            return "\(total) (\(strings.droppedNetworkShort) \(net) / \(strings.droppedDependencyShort) \(dep) / \(strings.droppedRenderSkipShort) \(skip))"
        }
        let remoteDropped = telemetry?.droppedFrames ?? 0
        if coalescedFrames > 0 {
            return "\(remoteDropped) (+\(coalescedFrames))"
        }
        return "\(remoteDropped)"
    }

    private var formattedRecoveryNackFec: (label: String, value: String)? {
        guard telemetry?.nackRequestsSent != nil
            || telemetry?.nackRecoveredFrames != nil
            || telemetry?.fecRecoveredFrames != nil
        else {
            return nil
        }
        let nackSent = telemetry?.nackRequestsSent ?? 0
        let fec = telemetry?.fecRecoveredFrames ?? 0
        if let nackOk = telemetry?.nackRecoveredFrames {
            return (strings.recoveryNackOkSentFecLabel, "\(nackOk)/\(nackSent) / \(fec)")
        }
        return (strings.recoveryNackFecLabel, "\(nackSent) / \(fec)")
    }

    private var formattedDecodeLatency: String {
        if let stats = localDecodeStats {
            return String(format: "%.2f ms (p95 %.2f)", stats.p50Ms, stats.p95Ms)
        }
        if let decodeMs = telemetry?.decodeP50Ms {
            let base = formattedMs(decodeMs)
            if telemetry?.passthroughHandoff == true {
                return "\(base) (\(strings.passthroughHandoffNote))"
            }
            return base
        }
        if telemetry?.passthroughHandoff == true {
            return strings.passthroughHandoffNote
        }
        return "—"
    }

    private func formattedQueueLatency(_ value: Double) -> String {
        let base = formattedMs(value)
        if telemetry?.passthroughHandoff == true {
            return "\(base) (\(strings.passthroughHandoffNote))"
        }
        return base
    }

    private var formattedRenderLatency: String {
        if let stats = renderStats {
            return String(format: "%.2f ms (p95 %.2f)", stats.p50Ms, stats.p95Ms)
        }
        return formattedMs(telemetry?.renderP50Ms)
    }

    private func formattedMs(_ value: Double?) -> String {
        guard let value else { return "—" }
        return String(format: "%.2f ms", value)
    }
}

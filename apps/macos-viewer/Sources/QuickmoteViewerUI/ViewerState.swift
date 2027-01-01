import AppKit
import CoreGraphics
import Dispatch
import Foundation
import QuickmoteViewerCore

/// Current lifecycle phase of the viewer's stdin video stream.
enum StreamPhase: Equatable {
    case waiting
    case streaming
    case ended
    case error(String)
}

/// Sendable wrapper for `CALayer.contents` (either a zero-copy `IOSurface` or a `CGImage`)
/// that keeps any backing `CVPixelBuffer` retained while displayed on screen to prevent
/// premature `CVPixelBufferPool` recycling.
struct PresentedFrameContents: @unchecked Sendable {
    let contents: Any
    let width: UInt32
    let height: UInt32
    private let retainedPixelBuffer: AnyObject?

    init(
        contents: Any,
        width: UInt32,
        height: UInt32,
        retainedPixelBuffer: AnyObject? = nil
    ) {
        self.contents = contents
        self.width = width
        self.height = height
        self.retainedPixelBuffer = retainedPixelBuffer
    }
}

/// Main-actor observable view model connecting the background stdin pipe reader
/// and stdout input pipe writer to the SwiftUI window, video surface, and diagnostics HUD.
@MainActor
final class ViewerState: ObservableObject {
    @Published var language: ViewerLanguage
    @Published var hudVisible: Bool
    @Published var inputEnabled: Bool
    @Published var inputCaptureActive: Bool
    @Published private(set) var inputEventsEmitted: UInt64 = 0
    @Published private(set) var streamPhase: StreamPhase = .waiting
    @Published private(set) var hasActiveFrame: Bool = false
    @Published private(set) var currentResolution: (width: UInt32, height: UInt32)?
    @Published private(set) var telemetry: TelemetrySnapshot?
    @Published private(set) var renderStats: RenderLatencyStats?
    @Published private(set) var localDecodeStats: RenderLatencyStats?
    @Published private(set) var coalescedFrames: UInt64 = 0
    @Published var gestureInterception: GestureInterceptionState = .unavailable
    @Published var touchpadPassthroughEnabled: Bool
    @Published var showLocalCursor: Bool
    @Published var isAppWindow: Bool
    @Published var deviceBadge: String?
    @Published var enableCornerDwell: Bool
    @Published var gameModeEnabled: Bool
    @Published var audioMuted: Bool = false
    @Published private(set) var reconnectState: ReconnectOverlayState = .active

    /// Per-window touch identity mapper shared between `VideoLayerNSView` and the window controller.
    let touchIdentityMapper = TrackpadTouchIdentityMapper()

    /// Optional restored-window identity required to match before clearing reconnect dimming.
    private(set) var expectedWindowIdentity: String?

    /// Corner dwell is automatically suppressed whenever Game Mode relative pointer capture is active.
    var isCornerDwellEffective: Bool {
        enableCornerDwell && !gameModeEnabled
    }

    /// Dimming opacity applied over the canvas (`0.0` = full 100% brightness).
    var overlayDimmingOpacity: Double {
        reconnectState.dimmingOpacity
    }

    /// Latest presented frame kept outside `@Published` so steady-state 60/120 FPS frames
    /// render directly onto `CALayer.contents` without re-evaluating SwiftUI.
    private(set) var lastPresentedFrame: PresentedFrameContents?
    private(set) var lastPresentedSequence: UInt64 = 0

    let customTitle: String?
    let inputModeLabel: String
    var localShortcuts: LocalShortcutProfile = .default
    var onRequestClose: (() -> Void)?
    var onToggleFullscreen: (() -> Void)?
    var onTrackpadTouches: (([RawTrackpadTouch]) -> Void)?
    var onInputCaptureChanged: (() -> Void)?
    var onRetryGestureCapture: (() -> Void)?

    private weak var videoView: VideoLayerNSView?
    private let mailbox = LatestFrameMailbox()
    private let videoReadHandle: FileHandle?
    private let videoReadFd: Int32
    private let inputWriter: InputPipeWriter?
    let audioPlayer: RemoteAudioPlayer
    private var latencyTracker = RenderLatencyTracker()
    private var lastStatsPublishNs: UInt64 = 0
    private var pendingCoalescedFrames: UInt64 = 0
    private var rawInputEventsEmitted: UInt64 = 0
    private var lastPointerCountPublishNs: UInt64 = 0
    private var readerStarted = false
    private let stopFlag = AtomicFlag()
    private let readerQueue = DispatchQueue(
        label: "quickmote.viewer.stdin-reader",
        qos: .userInteractive
    )

    var strings: LocalizedStrings {
        LocalizedStrings.forLanguage(language)
    }

    var gestureStatus: String {
        guard inputEnabled else { return strings.inputDisabled }
        guard inputCaptureActive else { return strings.inputReleased }
        let filter: String
        switch gestureInterception {
        case .disabled: return strings.gesturesDisabled
        case .hidTap: filter = strings.gesturesExclusiveHid
        case .sessionTap: filter = strings.gesturesExclusiveSession
        case .needsPermission(.accessibility): filter = strings.gesturesSharedNeedsAccessibility
        case .needsPermission(.inputMonitoring): filter = strings.gesturesSharedNeedsMonitoring
        case .unavailable: filter = strings.gesturesUnavailable
        }
        return (touchpadPassthroughEnabled ? "Multitouch" : strings.gesturesShortcuts) + " · " + filter
    }

    var effectiveWindowTitle: String {
        if let customTitle, !customTitle.isEmpty {
            return customTitle
        }
        return strings.windowTitle
    }

    init(
        options: ViewerCliOptions,
        videoReadHandle: FileHandle? = nil,
        inputWriteHandle: FileHandle? = nil,
        audioPlayer: RemoteAudioPlayer = RemoteAudioPlayer()
    ) {
        self.language = options.language
        self.hudVisible = options.hudVisible
        self.customTitle = options.windowTitle
        self.inputEnabled = options.enableInput
        self.inputCaptureActive = options.enableInput
        self.inputModeLabel = options.inputModeLabel
        self.touchpadPassthroughEnabled = options.touchpadPassthrough
        self.showLocalCursor = options.showLocalCursor
        self.isAppWindow = options.isAppWindow
        self.deviceBadge = options.deviceBadge
        self.enableCornerDwell = options.enableCornerDwell
        self.gameModeEnabled = options.gameModeEnabled
        self.audioPlayer = audioPlayer
        self.audioMuted = audioPlayer.isMuted
        self.videoReadHandle = videoReadHandle
        self.videoReadFd = videoReadHandle?.fileDescriptor ?? STDIN_FILENO
        if options.enableInput {
            if let inputWriteHandle {
                self.inputWriter = InputPipeWriter(fileHandle: inputWriteHandle)
            } else {
                self.inputWriter = InputPipeWriter(fileDescriptor: STDOUT_FILENO)
            }
        } else {
            self.inputWriter = nil
        }
    }

    func toggleHud() {
        hudVisible.toggle()
    }

    func toggleLanguage() {
        language = (language == .en) ? .pl : .en
    }

    func toggleAudioMute() {
        setAudioMuted(!audioMuted)
    }

    func setAudioMuted(_ muted: Bool) {
        guard audioMuted != muted else { return }
        audioMuted = muted
        audioPlayer.setMuted(muted)
    }

    func toggleInputCapture() {
        guard inputEnabled else { return }
        if inputCaptureActive {
            inputCaptureActive = false
            emitReleaseAll()
        } else {
            inputCaptureActive = true
        }
        onInputCaptureChanged?()
    }

    func requestToggleFullscreen() {
        onToggleFullscreen?()
    }

    func requestClose() {
        emitReleaseAll()
        stopPipeReader()
        onRequestClose?()
    }

    func setExpectedWindowIdentity(_ identity: String?) {
        expectedWindowIdentity = identity
    }

    func beginReconnecting(reason: String) {
        guard reconnectState.allowsRetry || reconnectState == .active else { return }
        reconnectState = .dimmedReconnecting(reason: reason)
        emitReleaseAll()
    }

    func handleFreshFrame(windowIdentity: String? = nil) {
        guard case .dimmedReconnecting = reconnectState else { return }
        if let expected = expectedWindowIdentity, let actual = windowIdentity, expected != actual {
            return
        }
        reconnectState = .active
    }

    func cancelReconnect() {
        requestClose()
    }

    func markHostLocked() {
        reconnectState = .hostLocked
        emitReleaseAll()
        clearStaleFrame()
    }

    func markRevoked() {
        reconnectState = .revoked
        emitReleaseAll()
        clearStaleFrame()
    }

    func markProcessExited() {
        reconnectState = .processExited
        emitReleaseAll()
        clearStaleFrame()
    }

    func clearStaleFrame() {
        lastPresentedFrame = nil
        lastPresentedSequence = 0
        hasActiveFrame = false
        videoView?.present(frame: nil, sequence: 0) { _ in }
    }

    func toggleGameMode() {
        gameModeEnabled.toggle()
    }

    func toggleCornerDwell() {
        enableCornerDwell.toggle()
    }

    // MARK: - M3 Input Emission (stdout QM3P / QM3I)

    func emitPointerMove(xNorm: UInt16, yNorm: UInt16) {
        guard inputEnabled, inputCaptureActive, !reconnectState.blocksInput, let writer = inputWriter else { return }
        let ts = Self.monotonicTimestampUs()
        writer.enqueuePointer(.pointer(xNorm: xNorm, yNorm: yNorm, clientTsUs: ts))
        rawInputEventsEmitted &+= 1
        let nowNs = DispatchTime.now().uptimeNanoseconds
        if rawInputEventsEmitted == 1 || (nowNs &- lastPointerCountPublishNs) >= 100_000_000 {
            lastPointerCountPublishNs = nowNs
            inputEventsEmitted = rawInputEventsEmitted
        }
    }

    func emitMouseButton(
        button: InputMouseButton,
        state: InputButtonState,
        xNorm: UInt16,
        yNorm: UInt16
    ) {
        guard inputEnabled, inputCaptureActive, !reconnectState.blocksInput, let writer = inputWriter else { return }
        let ts = Self.monotonicTimestampUs()
        writer.enqueueDiscrete(
            .mouseButton(
                button: button,
                state: state,
                xNorm: xNorm,
                yNorm: yNorm,
                clientTsUs: ts
            )
        )
        rawInputEventsEmitted &+= 1
        inputEventsEmitted = rawInputEventsEmitted
    }

    func emitMouseScroll(dx120: Int32, dy120: Int32) {
        guard inputEnabled, inputCaptureActive, !reconnectState.blocksInput, let writer = inputWriter else { return }
        guard dx120 != 0 || dy120 != 0 else { return }
        let ts = Self.monotonicTimestampUs()
        writer.enqueueDiscrete(.mouseScroll(dx120: dx120, dy120: dy120, clientTsUs: ts))
        rawInputEventsEmitted &+= 1
        inputEventsEmitted = rawInputEventsEmitted
    }

    func emitKeyEvent(
        macKeycode: UInt16,
        state: InputKeyState,
        modifiers: InputModifiers,
        characters: String?
    ) {
        guard inputEnabled, inputCaptureActive, !reconnectState.blocksInput, let writer = inputWriter else { return }
        let ts = Self.monotonicTimestampUs()
        writer.enqueueDiscrete(
            .key(
                macKeycode: macKeycode,
                state: state,
                modifiers: modifiers,
                characters: characters,
                clientTsUs: ts
            )
        )
        rawInputEventsEmitted &+= 1
        inputEventsEmitted = rawInputEventsEmitted
    }

    func emitUnicodeText(_ text: String) {
        guard inputEnabled, inputCaptureActive, !reconnectState.blocksInput, !text.isEmpty, let writer = inputWriter else { return }
        let ts = Self.monotonicTimestampUs()
        writer.enqueueDiscrete(.unicodeText(text: text, clientTsUs: ts))
        rawInputEventsEmitted &+= 1
        inputEventsEmitted = rawInputEventsEmitted
    }

    func emitAppResize(width: UInt16, height: UInt16) {
        guard isAppWindow, inputEnabled, !reconnectState.blocksInput, let writer = inputWriter else { return }
        writer.enqueueDiscrete(.appResize(width: width, height: height, clientTsUs: Self.monotonicTimestampUs()))
    }

    func emitAppClose() {
        guard isAppWindow, inputEnabled, let writer = inputWriter else { return }
        writer.enqueueDiscrete(.appClose(clientTsUs: Self.monotonicTimestampUs()))
    }

    func emitReleaseAll() {
        guard inputEnabled, let writer = inputWriter else { return }
        let ts = Self.monotonicTimestampUs()
        writer.enqueueDiscrete(.releaseAll(clientTsUs: ts))
        rawInputEventsEmitted &+= 1
        inputEventsEmitted = rawInputEventsEmitted
    }

    func emitTouchpadFrame(contacts: [TouchpadContact]) {
        guard inputEnabled, touchpadPassthroughEnabled, let writer = inputWriter else { return }
        if !contacts.isEmpty && (!inputCaptureActive || reconnectState.blocksInput) {
            return
        }
        let ts = Self.monotonicTimestampUs()
        writer.enqueueDiscrete(.touchpadFrame(contacts: contacts, clientTsUs: ts))
        rawInputEventsEmitted &+= 1
        let nowNs = DispatchTime.now().uptimeNanoseconds
        if contacts.isEmpty || rawInputEventsEmitted == 1 || (nowNs &- lastPointerCountPublishNs) >= 100_000_000 {
            lastPointerCountPublishNs = nowNs
            inputEventsEmitted = rawInputEventsEmitted
        }
    }

    private static func monotonicTimestampUs() -> UInt64 {
        DispatchTime.now().uptimeNanoseconds / 1_000
    }

    // MARK: - Video Surface Attachment, Render Stats & Stdin Pipe Reader

    func attachVideoView(_ view: VideoLayerNSView) {
        videoView = view
        guard let frame = lastPresentedFrame else { return }
        view.present(frame: frame, sequence: lastPresentedSequence) { [weak self] durationUs in
            // Defer @Published stats refresh out of SwiftUI's makeNSView pass.
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    self?.recordRenderCommit(durationUs: durationUs)
                }
            }
        }
    }

    var onNextFrame: (() -> Void)?

    func recordRenderCommit(durationUs: UInt64) {
        if let callback = onNextFrame {
            onNextFrame = nil
            callback()
        }
        latencyTracker.record(durationUs: durationUs)
        let nowNs = DispatchTime.now().uptimeNanoseconds
        // Publish immediately on the first frame, then throttle HUD refreshes to ~10 Hz.
        if latencyTracker.renderedFrameCount == 1 || (nowNs &- lastStatsPublishNs) >= 100_000_000 {
            lastStatsPublishNs = nowNs
            renderStats = latencyTracker.stats()
            syncCoalescedFrames()
        }
    }

    private func syncCoalescedFrames() {
        if coalescedFrames != pendingCoalescedFrames {
            coalescedFrames = pendingCoalescedFrames
        }
    }

    func startPipeReader() {
        guard !readerStarted else { return }
        readerStarted = true

        let mailbox = self.mailbox
        let stopFlag = self.stopFlag
        let readFd = self.videoReadFd
        let retainedReadHandle = self.videoReadHandle
        let audioPlayer = self.audioPlayer

        readerQueue.async { [weak self] in
            defer {
                audioPlayer.stop()
                if let retainedReadHandle {
                    try? retainedReadHandle.close()
                }
            }
            var decoder = PipeFrameDecoder()
            let vtDecoder = VideoToolboxH264Decoder()
            defer { vtDecoder.invalidate() }
            var decodeLatencyTracker = RenderLatencyTracker()
            var lastDecodeStatsPublishNs: UInt64 = 0
            var readBuffer = [UInt8](repeating: 0, count: 65_536)

            while !stopFlag.isSet {
                let bytesRead = readBuffer.withUnsafeMutableBytes { rawBuf -> Int in
                    guard let base = rawBuf.baseAddress else { return 0 }
                    return Darwin.read(readFd, base, rawBuf.count)
                }

                if bytesRead > 0 {
                    do {
                        let messages = try readBuffer.withUnsafeBytes { rawBuf -> [PipeMessage] in
                            let slice = UnsafeRawBufferPointer(start: rawBuf.baseAddress, count: bytesRead)
                            return try decoder.append(slice)
                        }
                        for message in messages {
                            switch message {
                            case .frame(let packet):
                                let result = mailbox.store(packet)
                                if result.needsSchedule {
                                    DispatchQueue.main.async { [weak self] in
                                        MainActor.assumeIsolated {
                                            self?.drainLatestFrame()
                                        }
                                    }
                                }
                            case .h264Frame(let packet):
                                let decoded: DecodedVideoSurface?
                                do {
                                    decoded = try vtDecoder.decodeSurface(packet)
                                } catch VideoToolboxDecoderError.decodeFailed(let status) {
                                    // Invalidate any poisoned hardware session while keeping cached
                                    // VPS/SPS/PPS so the next IDR/IRAP recovers cleanly.
                                    fputs("WARN videotoolbox decodeFailed (OSStatus \(status)); waiting for next keyframe\n", stderr)
                                    vtDecoder.resetSessionForRecovery()
                                    continue
                                } catch let err as VideoToolboxDecoderError {
                                    // Recover cleanly if encoder restarted or SPS/PPS changed mid-stream.
                                    fputs("WARN videotoolbox error (\(err)); resetting decoder\n", stderr)
                                    vtDecoder.invalidate()
                                    continue
                                }
                                if let decoded {
                                    decodeLatencyTracker.record(durationUs: decoded.decodeDurationUs)
                                    let nowNs = DispatchTime.now().uptimeNanoseconds
                                    let shouldPublishStats =
                                        decodeLatencyTracker.renderedFrameCount == 1
                                        || (nowNs &- lastDecodeStatsPublishNs) >= 100_000_000
                                    let statsSnapshot: RenderLatencyStats? = shouldPublishStats
                                        ? decodeLatencyTracker.stats()
                                        : nil
                                    if shouldPublishStats {
                                        lastDecodeStatsPublishNs = nowNs
                                    }

                                    let result = mailbox.store(decoded)
                                    if result.needsSchedule || statsSnapshot != nil {
                                        DispatchQueue.main.async { [weak self] in
                                            MainActor.assumeIsolated {
                                                guard let self else { return }
                                                if let statsSnapshot {
                                                    self.localDecodeStats = statsSnapshot
                                                }
                                                if result.needsSchedule {
                                                    self.drainLatestFrame()
                                                }
                                            }
                                        }
                                    }
                                }
                            case .audio(let packet):
                                audioPlayer.enqueue(packet)
                            case .telemetry(let snapshot):
                                DispatchQueue.main.async { [weak self] in
                                    MainActor.assumeIsolated {
                                        guard let self else { return }
                                        if self.telemetry != snapshot {
                                            self.telemetry = snapshot
                                        }
                                    }
                                }
                            case .endOfStream:
                                let finalDecodeStats = decodeLatencyTracker.stats()
                                stopFlag.set()
                                DispatchQueue.main.async { [weak self] in
                                    MainActor.assumeIsolated {
                                        guard let self else { return }
                                        if let finalDecodeStats {
                                            self.localDecodeStats = finalDecodeStats
                                        }
                                        self.drainLatestFrame()
                                        self.syncCoalescedFrames()
                                        self.streamPhase = .ended
                                    }
                                }
                                return
                            }
                        }
                    } catch {
                        let message = String(describing: error)
                        stopFlag.set()
                        DispatchQueue.main.async { [weak self] in
                            MainActor.assumeIsolated {
                                self?.streamPhase = .error(message)
                            }
                        }
                        return
                    }
                } else if bytesRead == 0 {
                    // Graceful EOF on stdin.
                    let finalDecodeStats = decodeLatencyTracker.stats()
                    DispatchQueue.main.async { [weak self] in
                        MainActor.assumeIsolated {
                            guard let self else { return }
                            if let finalDecodeStats {
                                self.localDecodeStats = finalDecodeStats
                            }
                            self.drainLatestFrame()
                            self.syncCoalescedFrames()
                            if case .error = self.streamPhase {
                                return
                            }
                            self.streamPhase = .ended
                        }
                    }
                    return
                } else {
                    if errno == EINTR {
                        continue
                    }
                    let errMsg = String(cString: strerror(errno))
                    DispatchQueue.main.async { [weak self] in
                        MainActor.assumeIsolated {
                            self?.streamPhase = .error(errMsg)
                        }
                    }
                    return
                }
            }
        }
    }

    func stopPipeReader() {
        stopFlag.set()
        audioPlayer.stop()
        inputWriter?.close()
    }

    private func drainLatestFrame() {
        guard let entry = mailbox.takeLatest() else { return }
        pendingCoalescedFrames = mailbox.totalCoalescedFrames

        guard let layerContents = entry.resolveLayerContents() else {
            return
        }

        let retainedPixelBuffer: AnyObject?
        if case .decodedSurface(let surface) = entry {
            retainedPixelBuffer = surface.pixelBuffer
        } else {
            retainedPixelBuffer = nil
        }

        let presented = PresentedFrameContents(
            contents: layerContents,
            width: entry.width,
            height: entry.height,
            retainedPixelBuffer: retainedPixelBuffer
        )
        let sequence = entry.sequence
        lastPresentedFrame = presented
        lastPresentedSequence = sequence

        // Direct Core Animation hot path: bypass SwiftUI diffing on steady-state frames.
        videoView?.present(frame: presented, sequence: sequence) { durationUs in
            recordRenderCommit(durationUs: durationUs)
        }

        // First fresh frame clears transient reconnect dimming back to 100% brightness immediately.
        handleFreshFrame(windowIdentity: expectedWindowIdentity)

        // Only update @Published SwiftUI state when UI-visible transitions occur.
        if !hasActiveFrame {
            hasActiveFrame = true
        }
        if currentResolution?.width != entry.width || currentResolution?.height != entry.height {
            currentResolution = (entry.width, entry.height)
        }
        if case .ended = streamPhase {
            // Keep ended status if final frame drained alongside EOF/QM2E.
        } else if streamPhase != .streaming {
            streamPhase = .streaming
        }
    }
}

/// Thread-safe serial stdout writer for `QM3P` / `QM3I` input frames.
///
/// Coalesces consecutive pointer-move frames under backpressure (latest-wins) while
/// preserving strict ordering ahead of discrete input events (clicks, keys, scrolls, release_all).
final class InputPipeWriter: @unchecked Sendable {
    private let fileDescriptor: Int32
    private let retainedHandle: FileHandle?
    private let lock = NSLock()
    private let writerQueue = DispatchQueue(
        label: "quickmote.viewer.stdout-input-writer",
        qos: .userInteractive
    )
    private var discreteQueue: [InputPipeMessage] = []
    private var pendingPointer: InputPipeMessage?
    private var drainScheduled = false
    private var isClosed = false

    init(fileDescriptor: Int32 = STDOUT_FILENO) {
        self.fileDescriptor = fileDescriptor
        self.retainedHandle = nil
        // Prevent SIGPIPE from terminating the viewer if the parent closes stdout.
        _ = Darwin.signal(SIGPIPE, SIG_IGN)
    }

    init(fileHandle: FileHandle) {
        self.fileDescriptor = fileHandle.fileDescriptor
        self.retainedHandle = fileHandle
        _ = Darwin.signal(SIGPIPE, SIG_IGN)
    }

    func close() {
        lock.lock()
        let alreadyClosed = isClosed
        isClosed = true
        discreteQueue.removeAll(keepingCapacity: false)
        pendingPointer = nil
        lock.unlock()

        if !alreadyClosed, let handle = retainedHandle {
            writerQueue.async {
                try? handle.close()
            }
        }
    }

    func enqueuePointer(_ message: InputPipeMessage) {
        let shouldSchedule: Bool
        lock.lock()
        if isClosed {
            lock.unlock()
            return
        }
        pendingPointer = message
        shouldSchedule = !drainScheduled
        if shouldSchedule {
            drainScheduled = true
        }
        lock.unlock()

        if shouldSchedule {
            scheduleDrain()
        }
    }

    func enqueueDiscrete(_ message: InputPipeMessage) {
        let shouldSchedule: Bool
        lock.lock()
        if isClosed {
            lock.unlock()
            return
        }
        // Flush any queued latest pointer move before this discrete event to preserve ordering.
        if let pointer = pendingPointer {
            discreteQueue.append(pointer)
            pendingPointer = nil
        }
        discreteQueue.append(message)
        shouldSchedule = !drainScheduled
        if shouldSchedule {
            drainScheduled = true
        }
        lock.unlock()

        if shouldSchedule {
            scheduleDrain()
        }
    }

    private func scheduleDrain() {
        writerQueue.async { [weak self] in
            self?.drainLoop()
        }
    }

    private func drainLoop() {
        while true {
            let nextMessage: InputPipeMessage?
            lock.lock()
            if isClosed {
                discreteQueue.removeAll(keepingCapacity: false)
                pendingPointer = nil
                drainScheduled = false
                lock.unlock()
                return
            }
            if !discreteQueue.isEmpty {
                nextMessage = discreteQueue.removeFirst()
            } else if let pointer = pendingPointer {
                pendingPointer = nil
                nextMessage = pointer
            } else {
                drainScheduled = false
                nextMessage = nil
            }
            lock.unlock()

            guard let message = nextMessage else {
                return
            }

            guard let wireBytes = try? InputPipeEncoder.encode(message) else {
                continue
            }

            if !writeAll(wireBytes) {
                lock.lock()
                isClosed = true
                discreteQueue.removeAll(keepingCapacity: false)
                pendingPointer = nil
                drainScheduled = false
                lock.unlock()
                return
            }
        }
    }

    private func writeAll(_ data: Data) -> Bool {
        data.withUnsafeBytes { rawBuffer -> Bool in
            guard let baseAddress = rawBuffer.baseAddress else { return true }
            var totalWritten = 0
            let totalCount = rawBuffer.count

            while totalWritten < totalCount {
                let ptr = baseAddress.advanced(by: totalWritten)
                let written = Darwin.write(fileDescriptor, ptr, totalCount - totalWritten)
                if written > 0 {
                    totalWritten += written
                } else if written < 0 {
                    if errno == EINTR {
                        continue
                    }
                    return false
                } else {
                    return false
                }
            }
            return true
        }
    }
}

/// Simple lock-protected boolean flag for clean cross-thread shutdown.
private final class AtomicFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var flag = false

    var isSet: Bool {
        lock.lock()
        defer { lock.unlock() }
        return flag
    }

    func set() {
        lock.lock()
        flag = true
        lock.unlock()
    }
}

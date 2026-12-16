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
    @Published private(set) var currentFrameContents: PresentedFrameContents?
    @Published private(set) var currentFrameSequence: UInt64 = 0
    @Published private(set) var currentResolution: (width: UInt32, height: UInt32)?
    @Published private(set) var telemetry: TelemetrySnapshot?
    @Published private(set) var renderStats: RenderLatencyStats?
    @Published private(set) var localDecodeStats: RenderLatencyStats?
    @Published private(set) var coalescedFrames: UInt64 = 0

    var hasActiveFrame: Bool {
        currentFrameContents != nil
    }

    let customTitle: String?
    let inputModeLabel: String
    var localShortcuts: LocalShortcutProfile = .default
    var onRequestClose: (() -> Void)?
    var onToggleFullscreen: (() -> Void)?

    private let mailbox = LatestFrameMailbox()
    private let inputWriter: InputPipeWriter?
    private var latencyTracker = RenderLatencyTracker()
    private var lastStatsPublishNs: UInt64 = 0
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

    var effectiveWindowTitle: String {
        if let customTitle, !customTitle.isEmpty {
            return customTitle
        }
        return strings.windowTitle
    }

    init(options: ViewerCliOptions) {
        self.language = options.language
        self.hudVisible = options.hudVisible
        self.customTitle = options.windowTitle
        self.inputEnabled = options.enableInput
        self.inputCaptureActive = options.enableInput
        self.inputModeLabel = options.inputModeLabel
        self.inputWriter = options.enableInput ? InputPipeWriter(fileDescriptor: STDOUT_FILENO) : nil
    }

    func toggleHud() {
        hudVisible.toggle()
    }

    func toggleLanguage() {
        language = (language == .en) ? .pl : .en
    }

    func toggleInputCapture() {
        guard inputEnabled else { return }
        if inputCaptureActive {
            inputCaptureActive = false
            emitReleaseAll()
        } else {
            inputCaptureActive = true
        }
    }

    func requestToggleFullscreen() {
        onToggleFullscreen?()
    }

    func requestClose() {
        emitReleaseAll()
        stopPipeReader()
        onRequestClose?()
    }

    // MARK: - M3 Input Emission (stdout QM3P / QM3I)

    func emitPointerMove(xNorm: UInt16, yNorm: UInt16) {
        guard inputEnabled, inputCaptureActive, let writer = inputWriter else { return }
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
        guard inputEnabled, inputCaptureActive, let writer = inputWriter else { return }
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
        guard inputEnabled, inputCaptureActive, let writer = inputWriter else { return }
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
        guard inputEnabled, inputCaptureActive, let writer = inputWriter else { return }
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
        guard inputEnabled, inputCaptureActive, !text.isEmpty, let writer = inputWriter else { return }
        let ts = Self.monotonicTimestampUs()
        writer.enqueueDiscrete(.unicodeText(text: text, clientTsUs: ts))
        rawInputEventsEmitted &+= 1
        inputEventsEmitted = rawInputEventsEmitted
    }

    func emitReleaseAll() {
        guard inputEnabled, let writer = inputWriter else { return }
        let ts = Self.monotonicTimestampUs()
        writer.enqueueDiscrete(.releaseAll(clientTsUs: ts))
        rawInputEventsEmitted &+= 1
        inputEventsEmitted = rawInputEventsEmitted
    }

    private static func monotonicTimestampUs() -> UInt64 {
        DispatchTime.now().uptimeNanoseconds / 1_000
    }

    // MARK: - Video Render Stats & Stdin Pipe Reader

    func recordRenderCommit(durationUs: UInt64) {
        latencyTracker.record(durationUs: durationUs)
        let nowNs = DispatchTime.now().uptimeNanoseconds
        // Publish immediately on the first frame, then throttle HUD refreshes to ~10 Hz.
        if latencyTracker.renderedFrameCount == 1 || (nowNs &- lastStatsPublishNs) >= 100_000_000 {
            lastStatsPublishNs = nowNs
            renderStats = latencyTracker.stats()
        }
    }

    func startPipeReader() {
        guard !readerStarted else { return }
        readerStarted = true

        let mailbox = self.mailbox
        let stopFlag = self.stopFlag

        readerQueue.async { [weak self] in
            var decoder = PipeFrameDecoder()
            let vtDecoder = VideoToolboxH264Decoder()
            defer { vtDecoder.invalidate() }
            var decodeLatencyTracker = RenderLatencyTracker()
            var lastDecodeStatsPublishNs: UInt64 = 0
            var readBuffer = [UInt8](repeating: 0, count: 65_536)

            while !stopFlag.isSet {
                let bytesRead = readBuffer.withUnsafeMutableBytes { rawBuf -> Int in
                    guard let base = rawBuf.baseAddress else { return 0 }
                    return Darwin.read(STDIN_FILENO, base, rawBuf.count)
                }

                if bytesRead > 0 {
                    let chunk = Data(readBuffer[0..<bytesRead])
                    do {
                        let messages = try decoder.append(chunk)
                        for message in messages {
                            switch message {
                            case .frame(let packet):
                                let result = mailbox.store(packet)
                                if result.needsSchedule {
                                    Task { @MainActor [weak self] in
                                        self?.drainLatestFrame()
                                    }
                                }
                            case .h264Frame(let packet):
                                let decoded: DecodedVideoSurface?
                                do {
                                    decoded = try vtDecoder.decodeSurface(packet)
                                } catch VideoToolboxDecoderError.decodeFailed {
                                    // Recover cleanly on the next IDR if an upstream frame was lost.
                                    vtDecoder.resetKeyframeState()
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
                                        Task { @MainActor [weak self] in
                                            if let statsSnapshot {
                                                self?.localDecodeStats = statsSnapshot
                                            }
                                            if result.needsSchedule {
                                                self?.drainLatestFrame()
                                            }
                                        }
                                    }
                                }
                            case .telemetry(let snapshot):
                                Task { @MainActor [weak self] in
                                    self?.telemetry = snapshot
                                }
                            case .endOfStream:
                                let finalDecodeStats = decodeLatencyTracker.stats()
                                stopFlag.set()
                                Task { @MainActor [weak self] in
                                    if let finalDecodeStats {
                                        self?.localDecodeStats = finalDecodeStats
                                    }
                                    self?.drainLatestFrame()
                                    self?.streamPhase = .ended
                                }
                                return
                            }
                        }
                    } catch {
                        let message = String(describing: error)
                        stopFlag.set()
                        Task { @MainActor [weak self] in
                            self?.streamPhase = .error(message)
                        }
                        return
                    }
                } else if bytesRead == 0 {
                    // Graceful EOF on stdin.
                    let finalDecodeStats = decodeLatencyTracker.stats()
                    Task { @MainActor [weak self] in
                        if let finalDecodeStats {
                            self?.localDecodeStats = finalDecodeStats
                        }
                        self?.drainLatestFrame()
                        if let self, case .error = self.streamPhase {
                            return
                        }
                        self?.streamPhase = .ended
                    }
                    return
                } else {
                    if errno == EINTR {
                        continue
                    }
                    let errMsg = String(cString: strerror(errno))
                    Task { @MainActor [weak self] in
                        self?.streamPhase = .error(errMsg)
                    }
                    return
                }
            }
        }
    }

    func stopPipeReader() {
        stopFlag.set()
    }

    private func drainLatestFrame() {
        guard let entry = mailbox.takeLatest() else { return }
        coalescedFrames = mailbox.totalCoalescedFrames

        guard let layerContents = entry.resolveLayerContents() else {
            return
        }

        let retainedPixelBuffer: AnyObject?
        if case .decodedSurface(let surface) = entry {
            retainedPixelBuffer = surface.pixelBuffer
        } else {
            retainedPixelBuffer = nil
        }

        currentFrameContents = PresentedFrameContents(
            contents: layerContents,
            width: entry.width,
            height: entry.height,
            retainedPixelBuffer: retainedPixelBuffer
        )
        currentFrameSequence = entry.sequence
        currentResolution = (entry.width, entry.height)
        if case .waiting = streamPhase {
            streamPhase = .streaming
        } else if case .ended = streamPhase {
            // Keep ended status if final frame drained alongside EOF/QM2E.
        } else {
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
        // Prevent SIGPIPE from terminating the viewer if the parent closes stdout.
        _ = Darwin.signal(SIGPIPE, SIG_IGN)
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

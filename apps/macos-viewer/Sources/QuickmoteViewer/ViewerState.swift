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

/// Main-actor observable view model connecting the background stdin pipe reader
/// to the SwiftUI window, high-performance video surface, and diagnostics HUD.
@MainActor
final class ViewerState: ObservableObject {
    @Published var language: ViewerLanguage
    @Published var hudVisible: Bool
    @Published private(set) var streamPhase: StreamPhase = .waiting
    @Published private(set) var currentImage: CGImage?
    @Published private(set) var currentFrameSequence: UInt64 = 0
    @Published private(set) var currentResolution: (width: UInt32, height: UInt32)?
    @Published private(set) var telemetry: TelemetrySnapshot?
    @Published private(set) var renderStats: RenderLatencyStats?
    @Published private(set) var coalescedFrames: UInt64 = 0

    let customTitle: String?
    var onRequestClose: (() -> Void)?

    private let mailbox = LatestFrameMailbox()
    private var latencyTracker = RenderLatencyTracker()
    private var lastStatsPublishNs: UInt64 = 0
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
    }

    func toggleHud() {
        hudVisible.toggle()
    }

    func toggleLanguage() {
        language = (language == .en) ? .pl : .en
    }

    func requestClose() {
        stopPipeReader()
        onRequestClose?()
    }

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
                            case .telemetry(let snapshot):
                                Task { @MainActor [weak self] in
                                    self?.telemetry = snapshot
                                }
                            case .endOfStream:
                                stopFlag.set()
                                Task { @MainActor [weak self] in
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
                    Task { @MainActor [weak self] in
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
        guard let packet = mailbox.takeLatest() else { return }
        coalescedFrames = mailbox.totalCoalescedFrames

        guard let cgImage = packet.makeCGImage() else {
            return
        }

        currentImage = cgImage
        currentFrameSequence = packet.sequence
        currentResolution = (packet.width, packet.height)
        if case .waiting = streamPhase {
            streamPhase = .streaming
        } else if case .ended = streamPhase {
            // Keep ended status if final frame drained alongside EOF/QM2E.
        } else {
            streamPhase = .streaming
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

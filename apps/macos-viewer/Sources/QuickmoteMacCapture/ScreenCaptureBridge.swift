import AppKit
import ApplicationServices
import CoreGraphics
import CoreMedia
import CoreVideo
import Darwin
import Foundation
import QuickmoteMacCaptureCore
import ScreenCaptureKit
import VideoToolbox

/// Monotonic microsecond clock used for `QMMC` capture timestamps and latency measurements.
func monotonicNowUs() -> UInt64 {
    clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1_000
}

/// Writes an entire buffer to a POSIX file descriptor, handling partial writes and `EINTR`.
/// Returns `false` if the peer closed the pipe (`EPIPE` or other fatal write error).
func writeAll(fd: Int32, data: Data) -> Bool {
    data.withUnsafeBytes { rawBuffer in
        guard let base = rawBuffer.baseAddress else { return true }
        var written = 0
        let total = rawBuffer.count
        while written < total {
            let result = Darwin.write(fd, base.advanced(by: written), total - written)
            if result > 0 {
                written += result
            } else if result < 0 && errno == EINTR {
                continue
            } else {
                return false
            }
        }
        return true
    }
}

/// Writes a single control line to `stderr` and flushes immediately.
func writeStderrLine(_ line: String) {
    let payload = Data((line + "\n").utf8)
    _ = writeAll(fd: STDERR_FILENO, data: payload)
}

/// Writes a single line to `stdout` and flushes immediately.
func writeStdoutLine(_ line: String) {
    let payload = Data((line + "\n").utf8)
    _ = writeAll(fd: STDOUT_FILENO, data: payload)
}

/// Checks whether the current macOS graphical session screen is locked.
func detectScreenLocked() -> Bool? {
    guard let sessionDict = CGSessionCopyCurrentDictionary() as? [String: Any] else {
        return nil
    }
    if let lockedBool = sessionDict["CGSSessionScreenIsLocked"] as? Bool {
        return lockedBool
    }
    if let lockedNum = sessionDict["CGSSessionScreenIsLocked"] as? NSNumber {
        return lockedNum.boolValue
    }
    return false
}

/// Runs a non-destructive macOS system utility and returns its combined stdout text, or `nil` on failure.
func runReadOnlyCommand(executablePath: String, arguments: [String]) -> String? {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: executablePath)
    process.arguments = arguments
    let outPipe = Pipe()
    let errPipe = Pipe()
    process.standardOutput = outPipe
    process.standardError = errPipe

    do {
        try process.run()
    } catch {
        return nil
    }

    let data = outPipe.fileHandleForReading.readDataToEndOfFile()
    process.waitUntilExit()
    return String(data: data, encoding: .utf8)
}

/// Builds a [`DisplayDescriptor`] from a live `SCDisplay` and CoreGraphics display mode metadata.
func makeDisplayDescriptor(from scDisplay: SCDisplay, mainDisplayId: CGDirectDisplayID) -> DisplayDescriptor {
    let displayId = scDisplay.displayID
    let mode = CGDisplayCopyDisplayMode(displayId)
    let pixelWidth = mode?.pixelWidth ?? scDisplay.width
    let pixelHeight = mode?.pixelHeight ?? scDisplay.height
    let scaleFactor: Double
    if let mode, mode.width > 0 {
        scaleFactor = Double(mode.pixelWidth) / Double(mode.width)
    } else {
        scaleFactor = 1.0
    }
    return DisplayDescriptor(
        displayId: displayId,
        width: pixelWidth,
        height: pixelHeight,
        scaleFactor: scaleFactor,
        isPrimary: displayId == mainDisplayId
    )
}

/// Packs a locked CoreVideo pixel buffer into tight BGRA8 or NV12 bytes.
func packPixelBuffer(
    _ pixelBuffer: CVPixelBuffer,
    pixelFormat: MacCapturePixelFormat
) throws -> (width: UInt32, height: UInt32, payload: Data) {
    let lockStatus = CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
    guard lockStatus == kCVReturnSuccess else {
        throw PixelPackError.bufferTooSmall(expectedMin: 1, actual: 0)
    }
    defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }

    let width = CVPixelBufferGetWidth(pixelBuffer)
    let height = CVPixelBufferGetHeight(pixelBuffer)

    switch pixelFormat {
    case .bgra8:
        guard let base = CVPixelBufferGetBaseAddress(pixelBuffer) else {
            throw PixelPackError.bufferTooSmall(expectedMin: width * height * 4, actual: 0)
        }
        let bytesPerRow = CVPixelBufferGetBytesPerRow(pixelBuffer)
        let bufferSize = CVPixelBufferGetDataSize(pixelBuffer)
        let raw = UnsafeRawBufferPointer(start: base, count: bufferSize)
        let packed = try PixelBufferPacker.packBgra8(
            source: raw,
            width: width,
            height: height,
            bytesPerRow: bytesPerRow
        )
        return (UInt32(width), UInt32(height), packed)

    case .nv12:
        guard CVPixelBufferGetPlaneCount(pixelBuffer) >= 2,
              let yBase = CVPixelBufferGetBaseAddressOfPlane(pixelBuffer, 0),
              let uvBase = CVPixelBufferGetBaseAddressOfPlane(pixelBuffer, 1)
        else {
            throw PixelPackError.bufferTooSmall(expectedMin: width * height * 3 / 2, actual: 0)
        }
        let yBytesPerRow = CVPixelBufferGetBytesPerRowOfPlane(pixelBuffer, 0)
        let yHeight = CVPixelBufferGetHeightOfPlane(pixelBuffer, 0)
        let uvBytesPerRow = CVPixelBufferGetBytesPerRowOfPlane(pixelBuffer, 1)
        let uvHeight = CVPixelBufferGetHeightOfPlane(pixelBuffer, 1)

        let yRaw = UnsafeRawBufferPointer(start: yBase, count: yBytesPerRow * yHeight)
        let uvRaw = UnsafeRawBufferPointer(start: uvBase, count: uvBytesPerRow * uvHeight)
        let packed = try PixelBufferPacker.packNv12(
            yPlane: yRaw,
            yBytesPerRow: yBytesPerRow,
            uvPlane: uvRaw,
            uvBytesPerRow: uvBytesPerRow,
            width: width,
            height: height
        )
        return (UInt32(width), UInt32(height), packed)
    }
}

/// Checks whether an `SCStream` sample buffer represents a complete rendered video frame.
func isCompleteFrameSampleBuffer(_ sampleBuffer: CMSampleBuffer) -> Bool {
    guard let attachmentsArray = CMSampleBufferGetSampleAttachmentsArray(
        sampleBuffer,
        createIfNecessary: false
    ) as? [[SCStreamFrameInfo: Any]],
          let attachments = attachmentsArray.first
    else {
        return false
    }

    guard let rawStatus = attachments[SCStreamFrameInfo.status] as? Int,
          let status = SCFrameStatus(rawValue: rawStatus)
    else {
        return false
    }
    return status == .complete
}

/// Configures a ScreenCaptureKit `SCStreamConfiguration` for raw frame delivery.
func makeStreamConfiguration(
    width: UInt32,
    height: UInt32,
    fps: UInt32,
    pixelFormat: MacCapturePixelFormat,
    showsCursor: Bool = true,
    singleWindowMode: Bool = false,
    capturesAudio: Bool = false
) -> SCStreamConfiguration {
    let config = SCStreamConfiguration()
    config.width = Int(width)
    config.height = Int(height)
    config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(max(1, fps)))
    config.queueDepth = 5
    config.showsCursor = showsCursor
    config.scalesToFit = true
    if singleWindowMode {
        if #available(macOS 14.2, *) {
            config.includeChildWindows = true
            config.ignoreShadowsSingleWindow = true
        }
    }
    if capturesAudio {
        config.capturesAudio = true
        config.sampleRate = 48_000
        config.channelCount = 2
        config.excludesCurrentProcessAudio = true
    }
    switch pixelFormat {
    case .nv12:
        // Use VideoRange (`420v`) so ScreenCaptureKit's IOSurface pixel buffers match
        // VideoToolbox's expected YCbCr range without color-range conversion or washed blacks.
        config.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
    case .bgra8:
        config.pixelFormat = kCVPixelFormatType_32BGRA
    }
    return config
}

private struct ResolvedCaptureTarget {
    let filter: SCContentFilter
    let width: UInt32
    let height: UInt32
    let displayId: UInt32
    let displayCount: Int
    let scale: Double
    let isSingleWindow: Bool
    let ownerPid: pid_t?
}

private struct CaptureTargetError: Error {
    let code: QmmcErrorCode
    let detail: String
    let exitCode: Int32
}

/// Resolves an `SCContentFilter` and output dimensions for either a single window (`--window-id`,
/// gated on macOS 14.2+ and excluding Quickmote's own bundle ID) or a display.
private func resolveCaptureTarget(
    content: SCShareableContent,
    options: MacCaptureCliOptions,
    pixelFormat: MacCapturePixelFormat
) -> Result<ResolvedCaptureTarget, CaptureTargetError> {
    let mainId = CGMainDisplayID()
    let descriptors = content.displays.map { makeDisplayDescriptor(from: $0, mainDisplayId: mainId) }

    if let requestedWindowId = options.windowId {
        let caps = MacOsHostCapabilities.current
        guard caps.seamlessAppsHostSupported else {
            return .failure(CaptureTargetError(
                code: .backendUnavailable,
                detail: "Single-window Seamless Apps host capture requires macOS 14.2+ (detected \(caps.osVersion.formattedString)); Remote Desktop remains available on macOS 13.0+",
                exitCode: 1
            ))
        }
        let shareableWindows = content.windows.filter { window in
            !MacOsHostCapabilities.shouldExcludeWindow(
                bundleIdentifier: window.owningApplication?.bundleIdentifier
            )
        }
        guard let targetWindow = shareableWindows.first(where: { $0.windowID == requestedWindowId }) else {
            return .failure(CaptureTargetError(
                code: .noDisplay,
                detail: "requested window_id \(requestedWindowId) was not found or is excluded",
                exitCode: 1
            ))
        }
        let filter = SCContentFilter(desktopIndependentWindow: targetWindow)
        let scale: Double
        if #available(macOS 14.2, *) {
            scale = max(1, Double(filter.pointPixelScale))
        } else {
            scale = descriptors.first(where: { $0.isPrimary })?.scaleFactor ?? 2.0
        }
        let maxDim: Double = options.codec == .h264 ? 4096.0 : 5120.0
        let dims = AppWindowSelection.singleWindowCaptureDimensions(
            frameWidth: targetWindow.frame.width,
            frameHeight: targetWindow.frame.height,
            scale: scale,
            requestedWidth: options.width,
            requestedHeight: options.height,
            maxDimension: maxDim,
            requireEven: pixelFormat == .nv12
        )
        return .success(ResolvedCaptureTarget(
            filter: filter,
            width: dims.width,
            height: dims.height,
            displayId: requestedWindowId,
            displayCount: max(1, content.displays.count),
            scale: scale,
            isSingleWindow: true,
            ownerPid: targetWindow.owningApplication?.processID
        ))
    }

    let plan: SelectedDisplayPlan
    do {
        plan = try DisplaySelection.select(
            displays: descriptors,
            requestedDisplayId: options.displayId,
            requestedWidth: options.width,
            requestedHeight: options.height,
            pixelFormat: pixelFormat,
            scalePercent: options.scalePercent,
            fitHeightUltrawide: options.fitHeightUltrawide
        )
    } catch let error as DisplaySelectionError {
        switch error {
        case .noDisplay, .displayNotFound:
            return .failure(CaptureTargetError(code: .noDisplay, detail: error.description, exitCode: 1))
        case .invalidDimensions:
            return .failure(CaptureTargetError(code: .invalidConfig, detail: error.description, exitCode: 2))
        }
    } catch {
        return .failure(CaptureTargetError(code: .backendUnavailable, detail: "\(error)", exitCode: 1))
    }

    guard let targetScDisplay = content.displays.first(where: { $0.displayID == plan.display.displayId }) else {
        return .failure(CaptureTargetError(
            code: .noDisplay,
            detail: "selected display \(plan.display.displayId) disappeared before stream start",
            exitCode: 1
        ))
    }

    let filter = SCContentFilter(display: targetScDisplay, excludingWindows: [])
    return .success(ResolvedCaptureTarget(
        filter: filter,
        width: plan.outputWidth,
        height: plan.outputHeight,
        displayId: plan.display.displayId,
        displayCount: plan.displayCount,
        scale: plan.display.scaleFactor,
        isSingleWindow: false,
        ownerPid: nil
    ))
}

/// `SCStreamOutput` & `SCStreamDelegate` implementation for bounded probe capture.
final class ProbeStreamCollector: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    private let targetFrames: UInt32
    private let pixelFormat: MacCapturePixelFormat
    private let startUs: UInt64
    private let lock = NSLock()
    private let finishedSemaphore = DispatchSemaphore(value: 0)

    private var completed = false
    private(set) var framesCaptured: UInt64 = 0
    private(set) var nonZeroFrames: UInt64 = 0
    private(set) var captureDurationsMs: [Double] = []
    private(set) var firstFrameMs: Double?
    private(set) var streamError: String?

    init(targetFrames: UInt32, pixelFormat: MacCapturePixelFormat) {
        self.targetFrames = max(1, targetFrames)
        self.pixelFormat = pixelFormat
        self.startUs = monotonicNowUs()
        super.init()
    }

    func wait(timeoutSeconds: Double) {
        _ = finishedSemaphore.wait(timeout: .now() + timeoutSeconds)
    }

    func snapshot() -> (
        framesCaptured: UInt64,
        nonZeroFrames: UInt64,
        captureP50Ms: Double?,
        firstFrameMs: Double?,
        error: String?
    ) {
        lock.lock()
        defer { lock.unlock() }
        return (
            framesCaptured,
            nonZeroFrames,
            HostProbeParsers.medianMs(captureDurationsMs),
            firstFrameMs,
            streamError
        )
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen, isCompleteFrameSampleBuffer(sampleBuffer) else {
            return
        }
        guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else {
            return
        }

        let frameStartUs = monotonicNowUs()
        do {
            let (_, _, payload) = try packPixelBuffer(pixelBuffer, pixelFormat: pixelFormat)
            let frameDoneUs = monotonicNowUs()
            let nonZero = payload.contains(where: { $0 != 0 })
            let durationMs = Double(frameDoneUs >= frameStartUs ? frameDoneUs - frameStartUs : 0) / 1_000.0
            let elapsedSinceStartMs = Double(frameDoneUs >= startUs ? frameDoneUs - startUs : 0) / 1_000.0

            lock.lock()
            if !completed {
                framesCaptured += 1
                if nonZero {
                    nonZeroFrames += 1
                }
                captureDurationsMs.append(durationMs)
                if firstFrameMs == nil {
                    firstFrameMs = elapsedSinceStartMs
                }
                if framesCaptured >= UInt64(targetFrames) {
                    completed = true
                    finishedSemaphore.signal()
                }
            }
            lock.unlock()
        } catch {
            lock.lock()
            if streamError == nil {
                streamError = "frame packing error: \(error)"
            }
            if !completed {
                completed = true
                finishedSemaphore.signal()
            }
            lock.unlock()
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        lock.lock()
        if streamError == nil {
            streamError = "SCStream stopped with error: \(error.localizedDescription)"
        }
        if !completed {
            completed = true
            finishedSemaphore.signal()
        }
        lock.unlock()
    }
}

/// Runs a bounded live ScreenCaptureKit probe session and stops the stream cleanly before returning.
func runSingleProbeSession(
    display: SCDisplay,
    width: UInt32,
    height: UInt32,
    fps: UInt32,
    targetFrames: UInt32,
    timeoutSeconds: Double
) async -> (
    framesCaptured: UInt64,
    nonZeroFrames: UInt64,
    captureP50Ms: Double?,
    firstFrameMs: Double?,
    error: String?
) {
    let filter = SCContentFilter(display: display, excludingWindows: [])
    let config = makeStreamConfiguration(width: width, height: height, fps: fps, pixelFormat: .nv12)
    let collector = ProbeStreamCollector(targetFrames: targetFrames, pixelFormat: .nv12)
    let queue = DispatchQueue(label: "quickmote.maccapture.probe", qos: .userInteractive)
    let stream = SCStream(filter: filter, configuration: config, delegate: collector)

    do {
        try stream.addStreamOutput(collector, type: .screen, sampleHandlerQueue: queue)
        try await stream.startCapture()
    } catch {
        return (0, 0, nil, nil, "failed to start SCStream: \(error.localizedDescription)")
    }

    await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
        DispatchQueue.global(qos: .userInitiated).async {
            collector.wait(timeoutSeconds: timeoutSeconds)
            continuation.resume()
        }
    }

    do {
        try await stream.stopCapture()
    } catch {
        // Ignore stop error if stream already ended cleanly.
    }

    return collector.snapshot()
}

/// Runs `--probe-json`, emitting a single sanitized JSON object describing macOS capture readiness.
func runProbeJson(probeFrames: UInt32) async -> Int32 {
    let screenRecordingGranted = CGPreflightScreenCaptureAccess()
    let accessibilityTrusted = AXIsProcessTrusted()
    let screenLocked = detectScreenLocked()
    let fileVaultOutput = runReadOnlyCommand(executablePath: "/usr/bin/fdesetup", arguments: ["status"])
    let fileVaultEnabled = fileVaultOutput.flatMap(HostProbeParsers.parseFileVaultStatus)
    let pmsetOutput = runReadOnlyCommand(executablePath: "/usr/bin/pmset", arguments: ["-g"])
    let wakeOnNetwork = pmsetOutput.flatMap(HostProbeParsers.parseWakeOnNetwork)

    var displayDicts: [[String: Any]] = []
    var liveCaptureOk = false
    var framesCaptured: UInt64 = 0
    var nonZeroFrames: UInt64 = 0
    var captureP50Ms: Double?
    var firstFrameMs: Double?
    var reconnectWithoutPickerOk = false
    var captureError: String?

    if screenRecordingGranted {
        do {
            let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
            let mainId = CGMainDisplayID()
            let descriptors = content.displays.map { makeDisplayDescriptor(from: $0, mainDisplayId: mainId) }

            for desc in descriptors {
                displayDicts.append([
                    "display_id": desc.displayId,
                    "width": desc.width,
                    "height": desc.height,
                    "scale_factor": desc.scaleFactor,
                ])
            }

            if probeFrames > 0, let primaryScDisplay = content.displays.first(where: { $0.displayID == mainId }) ?? content.displays.first {
                let primaryDesc = makeDisplayDescriptor(from: primaryScDisplay, mainDisplayId: mainId)
                let probeWidth = max(2, min(primaryDesc.width, 1280) & ~1)
                let probeHeight = max(2, min(primaryDesc.height, 720) & ~1)

                let firstRun = await runSingleProbeSession(
                    display: primaryScDisplay,
                    width: UInt32(probeWidth),
                    height: UInt32(probeHeight),
                    fps: 60,
                    targetFrames: probeFrames,
                    timeoutSeconds: 5.0
                )
                framesCaptured = firstRun.framesCaptured
                nonZeroFrames = firstRun.nonZeroFrames
                captureP50Ms = firstRun.captureP50Ms
                firstFrameMs = firstRun.firstFrameMs
                captureError = firstRun.error
                liveCaptureOk = firstRun.framesCaptured > 0 && firstRun.nonZeroFrames > 0

                if liveCaptureOk {
                    let reconnectRun = await runSingleProbeSession(
                        display: primaryScDisplay,
                        width: UInt32(probeWidth),
                        height: UInt32(probeHeight),
                        fps: 60,
                        targetFrames: 1,
                        timeoutSeconds: 5.0
                    )
                    reconnectWithoutPickerOk = reconnectRun.framesCaptured > 0 && reconnectRun.nonZeroFrames > 0
                    if !reconnectWithoutPickerOk, captureError == nil {
                        captureError = reconnectRun.error ?? "second SCStream reconnect yielded 0 frames"
                    }
                } else if captureError == nil {
                    captureError = "live SCStream probe captured 0 non-zero frames within timeout"
                }
            }
        } catch {
            captureError = "SCShareableContent failed: \(error.localizedDescription)"
        }
    } else {
        captureError = "Screen Recording permission is not granted"
    }

    let hostCaps = MacOsHostCapabilities.current
    var jsonObject: [String: Any] = [
        "screen_recording_granted": screenRecordingGranted,
        "accessibility_trusted": accessibilityTrusted,
        "screen_locked": screenLocked ?? NSNull(),
        "filevault_enabled": fileVaultEnabled ?? NSNull(),
        "wake_on_network": wakeOnNetwork ?? NSNull(),
        "macos_os_version": hostCaps.osVersion.formattedString,
        "macos_apps_host_supported": hostCaps.seamlessAppsHostSupported,
        "displays": displayDicts,
        "live_capture_ok": liveCaptureOk,
        "frames_captured": framesCaptured,
        "non_zero_frames": nonZeroFrames,
        "capture_p50_ms": captureP50Ms ?? NSNull(),
        "first_frame_ms": firstFrameMs ?? NSNull(),
        "reconnect_without_picker_ok": reconnectWithoutPickerOk,
        "error": captureError ?? NSNull(),
    ]

    // Ensure capture_p50_ms and first_frame_ms are finite numbers if present.
    if let p50 = captureP50Ms, !p50.isFinite {
        jsonObject["capture_p50_ms"] = NSNull()
    }
    if let first = firstFrameMs, !first.isFinite {
        jsonObject["first_frame_ms"] = NSNull()
    }

    do {
        let jsonData = try JSONSerialization.data(
            withJSONObject: jsonObject,
            options: [.sortedKeys]
        )
        if let jsonString = String(data: jsonData, encoding: .utf8) {
            writeStdoutLine(jsonString)
            return 0
        }
    } catch {
        writeStderrLine(
            QmmcFrameCodec.formatErrorLine(
                code: .backendUnavailable,
                detail: "failed to serialize probe JSON: \(error.localizedDescription)"
            )
        )
        return 1
    }
    return 1
}

/// `SCStreamOutput` & `SCStreamDelegate` for live `QMMC` binary streaming to `stdout`.
final class LiveQmmcStreamWriter: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    private let pixelFormat: MacCapturePixelFormat
    private let maxFrames: UInt64
    private let lock = NSLock()
    private let doneSemaphore = DispatchSemaphore(value: 0)

    private var sequence: UInt64 = 0
    private var finished = false
    private(set) var exitCode: Int32 = 0

    init(pixelFormat: MacCapturePixelFormat, maxFrames: UInt64) {
        self.pixelFormat = pixelFormat
        self.maxFrames = maxFrames
        super.init()
    }

    func requestStop(exitCode: Int32 = 0) {
        lock.lock()
        if !finished {
            self.exitCode = exitCode
            finished = true
            doneSemaphore.signal()
        }
        lock.unlock()
    }

    func waitUntilFinished() -> Int32 {
        doneSemaphore.wait()
        lock.lock()
        defer { lock.unlock() }
        return exitCode
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen, isCompleteFrameSampleBuffer(sampleBuffer) else {
            return
        }
        guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else {
            return
        }

        lock.lock()
        if finished {
            lock.unlock()
            return
        }
        let currentSeq = sequence
        lock.unlock()

        let startUs = monotonicNowUs()
        do {
            let (width, height, payload) = try packPixelBuffer(pixelBuffer, pixelFormat: pixelFormat)
            let doneUs = monotonicNowUs()
            let packet = QmmcFramePacket(
                sequence: currentSeq,
                width: width,
                height: height,
                pixelFormat: pixelFormat,
                captureStartUs: startUs,
                captureDoneUs: doneUs,
                payload: payload
            )
            let encoded = try QmmcFrameCodec.encode(packet)
            if !writeAll(fd: STDOUT_FILENO, data: encoded) {
                requestStop(exitCode: 0)
                return
            }

            lock.lock()
            sequence += 1
            if maxFrames > 0 && sequence >= maxFrames && !finished {
                finished = true
                exitCode = 0
                doneSemaphore.signal()
            }
            lock.unlock()
        } catch {
            requestStop(exitCode: 1)
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        requestStop(exitCode: 1)
    }
}

/// Runs live `QMMC` capture streaming mode.
func runLiveStreaming(options: MacCaptureCliOptions) async -> Int32 {
    if detectScreenLocked() == true {
        writeStderrLine(
            QmmcFrameCodec.formatErrorLine(
                code: .sessionLocked,
                detail: "macOS desktop session screen is locked"
            )
        )
        return 1
    }

    if !CGPreflightScreenCaptureAccess() {
        writeStderrLine(
            QmmcFrameCodec.formatErrorLine(
                code: .permissionDenied,
                detail: "Screen Recording permission is not granted"
            )
        )
        return 1
    }

    let content: SCShareableContent
    do {
        content = try await SCShareableContent.excludingDesktopWindows(
            false,
            onScreenWindowsOnly: options.windowId == nil
        )
    } catch {
        writeStderrLine(
            QmmcFrameCodec.formatErrorLine(
                code: .backendUnavailable,
                detail: "SCShareableContent query failed: \(error.localizedDescription)"
            )
        )
        return 1
    }

    let resolved: ResolvedCaptureTarget
    switch resolveCaptureTarget(content: content, options: options, pixelFormat: options.pixelFormat) {
    case .success(let target):
        resolved = target
    case .failure(let err):
        writeStderrLine(QmmcFrameCodec.formatErrorLine(code: err.code, detail: err.detail))
        return err.exitCode
    }

    let filter = resolved.filter
    let config = makeStreamConfiguration(
        width: resolved.width,
        height: resolved.height,
        fps: options.fps,
        pixelFormat: options.pixelFormat,
        showsCursor: !options.hideCursor,
        singleWindowMode: resolved.isSingleWindow
    )
    let writer = LiveQmmcStreamWriter(pixelFormat: options.pixelFormat, maxFrames: options.frames)
    let queue = DispatchQueue(label: "quickmote.maccapture.stream", qos: .userInteractive)
    let stream = SCStream(filter: filter, configuration: config, delegate: writer)

    do {
        try stream.addStreamOutput(writer, type: .screen, sampleHandlerQueue: queue)
        try await stream.startCapture()
    } catch {
        writeStderrLine(
            QmmcFrameCodec.formatErrorLine(
                code: .backendUnavailable,
                detail: "failed to start ScreenCaptureKit stream: \(error.localizedDescription)"
            )
        )
        return 1
    }

    // Install clean signal handlers for SIGINT / SIGTERM.
    signal(SIGINT, SIG_IGN)
    signal(SIGTERM, SIG_IGN)
    let sigintSource = DispatchSource.makeSignalSource(signal: SIGINT, queue: .global(qos: .utility))
    sigintSource.setEventHandler { writer.requestStop(exitCode: 0) }
    sigintSource.resume()

    let sigtermSource = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .global(qos: .utility))
    sigtermSource.setEventHandler { writer.requestStop(exitCode: 0) }
    sigtermSource.resume()

    // Watch stdin EOF when launched by quickmote-cli over a pipe so a SIGKILLed parent never
    // leaves an orphaned QuickmoteMacCapture process holding ScreenCaptureKit open.
    if isatty(STDIN_FILENO) == 0 {
        DispatchQueue.global(qos: .utility).async {
            var buf = [UInt8](repeating: 0, count: 64)
            while true {
                let n = read(STDIN_FILENO, &buf, buf.count)
                if n <= 0 {
                    writer.requestStop(exitCode: 0)
                    return
                }
            }
        }
    }

    // Emit READY handshake on stderr now that ScreenCaptureKit is active.
    let readyLine = QmmcFrameCodec.formatReadyLine(
        width: resolved.width,
        height: resolved.height,
        fps: options.fps,
        pixelFormat: options.pixelFormat,
        displayId: resolved.displayId,
        displays: resolved.displayCount,
        scale: resolved.scale
    )
    writeStderrLine(readyLine)

    let exitCode = await withCheckedContinuation { (continuation: CheckedContinuation<Int32, Never>) in
        DispatchQueue.global(qos: .userInitiated).async {
            let code = writer.waitUntilFinished()
            continuation.resume(returning: code)
        }
    }

    sigintSource.cancel()
    sigtermSource.cancel()

    do {
        try await stream.stopCapture()
    } catch {
        // Ignore stop errors during shutdown.
    }

    return exitCode
}

// MARK: - Direct ScreenCaptureKit -> VideoToolbox QMEH Encoded Streaming

/// Per-frame timing context passed through `VTCompressionSessionEncodeFrame`'s `sourceFrameRefcon`.
private final class EncodedFrameTimingContext {
    let captureUs: UInt64
    let encodeStartUs: UInt64

    init(captureUs: UInt64, encodeStartUs: UInt64) {
        self.captureUs = captureUs
        self.encodeStartUs = encodeStartUs
    }
}

/// Errors thrown while initializing or configuring the in-process VideoToolbox compression session.
private enum VideoToolboxInitError: Error, CustomStringConvertible {
    case createFailed(codec: String, status: OSStatus)
    case prepareFailed(status: OSStatus)

    var description: String {
        switch self {
        case .createFailed(let codec, let status):
            return "VTCompressionSessionCreate(\(codec)) failed with OSStatus \(status)"
        case .prepareFailed(let status):
            return "VTCompressionSessionPrepareToEncodeFrames failed with OSStatus \(status)"
        }
    }
}

/// Queries whether the active `VTCompressionSession` selected hardware video encoding.
private func queryHardwareAccelerated(_ session: VTCompressionSession) -> Bool {
    var rawValue: Unmanaged<CFTypeRef>?
    let status = withUnsafeMutablePointer(to: &rawValue) { ptr in
        VTSessionCopyProperty(
            session,
            key: kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
            allocator: kCFAllocatorDefault,
            valueOut: UnsafeMutableRawPointer(ptr)
        )
    }
    guard status == noErr, let cfVal = rawValue?.takeRetainedValue() else {
        return false
    }
    if let boolVal = cfVal as? Bool {
        return boolVal
    }
    if let numVal = cfVal as? NSNumber {
        return numVal.boolValue
    }
    return false
}

/// Applies `AverageBitRate` plus `DataRateLimits` (`bytesPerSec * 5 / 4` cap over a 0.5s window,
/// falling back to 1.0s).
///
/// VideoToolbox `ConstantBitRate` is intentionally avoided because it pads static-screen frames
/// with large 0xFF filler NAL units to force constant bit output.
private func applyVideoToolboxBitrate(
    session: VTCompressionSession,
    bitrateKbps: UInt32
) {
    let bitrateBps = max(1_000, Int64(bitrateKbps) * 1_000)

    _ = VTSessionSetProperty(
        session,
        key: kVTCompressionPropertyKey_AverageBitRate,
        value: NSNumber(value: bitrateBps)
    )

    // Cap short-window bursts at 1.25x target bitrate over a 0.5s window (with 1.0s fallback).
    let bytesPerSec = max(1, bitrateBps / 8)
    let bytesPerHalfSec = max(1, (bytesPerSec * 5) / 8)
    let halfSecLimits: [NSNumber] = [NSNumber(value: bytesPerHalfSec), NSNumber(value: 0.5)]
    let limitStatus = VTSessionSetProperty(
        session,
        key: kVTCompressionPropertyKey_DataRateLimits,
        value: halfSecLimits as CFArray
    )
    if limitStatus != noErr {
        let oneSecBytes = max(1, (bytesPerSec * 5) / 4)
        let oneSecLimits: [NSNumber] = [NSNumber(value: oneSecBytes), NSNumber(value: 1.0)]
        _ = VTSessionSetProperty(
            session,
            key: kVTCompressionPropertyKey_DataRateLimits,
            value: oneSecLimits as CFArray
        )
    }
}

/// Checks whether a VideoToolbox compressed `CMSampleBuffer` is marked as a sync (keyframe) sample.
///
/// Returns `false` when the sample attachments array is absent or empty so the caller falls back
/// to inspecting the AVCC/HVCC NAL unit types rather than mis-tagging P-frames as keyframes.
private func isEncodedSampleKeyframe(_ sampleBuffer: CMSampleBuffer) -> Bool {
    guard let attachments = CMSampleBufferGetSampleAttachmentsArray(
        sampleBuffer,
        createIfNecessary: false
    ) as? [[CFString: Any]],
          let first = attachments.first
    else {
        return false
    }
    if let notSync = first[kCMSampleAttachmentKey_NotSync] as? Bool {
        return !notSync
    }
    if let notSyncNum = first[kCMSampleAttachmentKey_NotSync] as? NSNumber {
        return !notSyncNum.boolValue
    }
    return true
}

/// Scans a 4-byte length-prefixed AVCC/HVCC sample buffer for an IDR (H.264) or IRAP (HEVC) slice.
private func lengthPrefixedContainsKeyframe(_ data: Data, isHevc: Bool) -> Bool {
    let start = data.startIndex
    let total = data.count
    var offset = 0
    while offset + 4 <= total {
        let idx = start + offset
        let nalLen = Int(
            (UInt32(data[idx]) << 24)
                | (UInt32(data[idx + 1]) << 16)
                | (UInt32(data[idx + 2]) << 8)
                | UInt32(data[idx + 3])
        )
        offset += 4
        if nalLen <= 0 || offset + nalLen > total {
            break
        }
        let headerByte = data[start + offset]
        if isHevc {
            let nalType = (headerByte >> 1) & 0x3F
            if (16...21).contains(nalType) {
                return true
            }
        } else {
            let nalType = headerByte & 0x1F
            if nalType == 5 {
                return true
            }
        }
        offset += nalLen
    }
    return false
}

/// Extracts VPS/SPS/PPS parameter sets from an HEVC `CMFormatDescription`.
private func extractHevcParameterSets(from formatDesc: CMFormatDescription) -> [Data] {
    var sets: [Data] = []
    var count: Int = 0
    let countStatus = CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        formatDesc,
        parameterSetIndex: 0,
        parameterSetPointerOut: nil,
        parameterSetSizeOut: nil,
        parameterSetCountOut: &count,
        nalUnitHeaderLengthOut: nil
    )
    guard countStatus == noErr, count > 0 else {
        return sets
    }
    sets.reserveCapacity(count)
    for index in 0..<count {
        var ptr: UnsafePointer<UInt8>?
        var size: Int = 0
        let status = CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
            formatDesc,
            parameterSetIndex: index,
            parameterSetPointerOut: &ptr,
            parameterSetSizeOut: &size,
            parameterSetCountOut: nil,
            nalUnitHeaderLengthOut: nil
        )
        if status == noErr, let ptr, size > 0 {
            sets.append(Data(bytes: ptr, count: size))
        }
    }
    return sets
}

/// Extracts SPS/PPS parameter sets from an H.264 `CMFormatDescription`.
private func extractH264ParameterSets(from formatDesc: CMFormatDescription) -> [Data] {
    var sets: [Data] = []
    var count: Int = 0
    let countStatus = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        formatDesc,
        parameterSetIndex: 0,
        parameterSetPointerOut: nil,
        parameterSetSizeOut: nil,
        parameterSetCountOut: &count,
        nalUnitHeaderLengthOut: nil
    )
    guard countStatus == noErr, count > 0 else {
        return sets
    }
    sets.reserveCapacity(count)
    for index in 0..<count {
        var ptr: UnsafePointer<UInt8>?
        var size: Int = 0
        let status = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            formatDesc,
            parameterSetIndex: index,
            parameterSetPointerOut: &ptr,
            parameterSetSizeOut: &size,
            parameterSetCountOut: nil,
            nalUnitHeaderLengthOut: nil
        )
        if status == noErr, let ptr, size > 0 {
            sets.append(Data(bytes: ptr, count: size))
        }
    }
    return sets
}

/// C-compatible VideoToolbox compression output callback forwarding into [`LiveQmehEncodedWriter`].
private let vtCompressionOutputCallback: VTCompressionOutputCallback = {
    outputCallbackRefCon, sourceFrameRefCon, status, infoFlags, sampleBuffer in
    let timingContext: EncodedFrameTimingContext? = sourceFrameRefCon.map {
        Unmanaged<EncodedFrameTimingContext>.fromOpaque($0).takeRetainedValue()
    }
    guard let outputCallbackRefCon else {
        return
    }
    let writer = Unmanaged<LiveQmehEncodedWriter>.fromOpaque(outputCallbackRefCon).takeUnretainedValue()
    writer.handleEncodedSample(
        status: status,
        infoFlags: infoFlags,
        sampleBuffer: sampleBuffer,
        timingContext: timingContext
    )
}

/// `SCStreamOutput` & `SCStreamDelegate` that feeds `ScreenCaptureKit` `CVPixelBuffer` frames
/// directly into Apple `VideoToolbox` with zero CPU pixel copies and writes `QMEH` packets to
/// `stdout`.
final class LiveQmehEncodedWriter: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    let codecName: String
    let isHevc: Bool
    private(set) var hardwareAccelerated: Bool = false

    private let fps: UInt32
    private let gopSize: UInt32
    private let maxFrames: UInt64
    private let encodeQueue: DispatchQueue
    private let keyframeFallbackDelayMs: Int = 25

    // Lock discipline:
    // - `sessionLock` protects `session`, `sessionInvalidated`, `forceNextKeyframe`,
    //   `encodedFrameIndex`, `currentWidth`, `currentHeight`, `currentBitrateKbps`,
    //   `lastPixelBuffer`, `outputEnabled`, `firstFrameSignaled`, `keyframeRequestGeneration`.
    // - `audioLock` serializes `audioEncoder` access independently of video encoding.
    // - `writeLock` serializes `QMEH` and `QMEA` packet writes to `STDOUT_FILENO`.
    // - `stateLock` is a leaf lock protecting `emittedFrames`, `finished`, `exitCode`.
    // `handleEncodedSample` MUST NOT acquire `sessionLock` because VideoToolbox may invoke the
    // callback synchronously inside `VTCompressionSessionEncodeFrame`.
    private let sessionLock = NSLock()
    private let audioLock = NSLock()
    private let writeLock = NSLock()
    private let stateLock = NSLock()
    private let doneSemaphore = DispatchSemaphore(value: 0)
    private let firstFrameSemaphore = DispatchSemaphore(value: 0)

    private let audioEncoder: OpusAudioEncoder?
    var audioEnabled: Bool { audioEncoder != nil }

    private var session: VTCompressionSession?
    private var sessionInvalidated = false
    private var forceNextKeyframe = true
    private var encodedFrameIndex: Int64 = 0
    private var currentWidth: UInt32
    private var currentHeight: UInt32
    private var currentBitrateKbps: UInt32
    private var lastPixelBuffer: CVPixelBuffer?
    private var outputEnabled: Bool
    private var firstFrameSignaled = false
    private var keyframeRequestGeneration: UInt64 = 0
    private var emittedFrames: UInt64 = 0
    private var finished = false
    private var exitCode: Int32 = 0

    init(
        width: UInt32,
        height: UInt32,
        fps: UInt32,
        requestedCodec: MacCaptureVideoCodec,
        bitrateKbps: UInt32,
        gopSize: UInt32,
        maxFrames: UInt64,
        capturesAudio: Bool = false,
        encodeQueue: DispatchQueue,
        waitForFirstFrame: Bool = false
    ) throws {
        let initialIsHevc: Bool
        switch requestedCodec {
        case .auto, .hevc:
            initialIsHevc = true
        case .h264:
            initialIsHevc = false
        }

        self.fps = max(1, fps)
        self.gopSize = max(1, gopSize)
        self.maxFrames = maxFrames
        self.encodeQueue = encodeQueue
        self.outputEnabled = !waitForFirstFrame
        self.isHevc = initialIsHevc
        self.codecName = initialIsHevc ? "hevc" : "h264"
        self.currentWidth = width
        self.currentHeight = height
        self.currentBitrateKbps = max(1, bitrateKbps)
        if capturesAudio {
            do {
                self.audioEncoder = try OpusAudioEncoder()
            } catch {
                writeStderrLine("WARN audio_encoder_unavailable: \(error)")
                self.audioEncoder = nil
            }
        } else {
            self.audioEncoder = nil
        }
        super.init()

        let vtSession = try createCompressionSession(
            width: width,
            height: height,
            bitrateKbps: self.currentBitrateKbps
        )
        self.session = vtSession
        self.hardwareAccelerated = queryHardwareAccelerated(vtSession)
    }

    private func createCompressionSession(
        width: UInt32,
        height: UInt32,
        bitrateKbps: UInt32
    ) throws -> VTCompressionSession {
        let encoderSpec: [CFString: Any] = [
            kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: kCFBooleanTrue as Any,
        ]
        let cmCodecType: CMVideoCodecType = isHevc ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264
        let selfRef = Unmanaged.passUnretained(self).toOpaque()

        var createdSession: VTCompressionSession?
        let createStatus = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: Int32(width),
            height: Int32(height),
            codecType: cmCodecType,
            encoderSpecification: encoderSpec as CFDictionary,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: vtCompressionOutputCallback,
            refcon: selfRef,
            compressionSessionOut: &createdSession
        )
        guard createStatus == noErr, let vtSession = createdSession else {
            throw VideoToolboxInitError.createFailed(codec: codecName, status: createStatus)
        }

        _ = VTSessionSetProperty(
            vtSession,
            key: kVTCompressionPropertyKey_RealTime,
            value: kCFBooleanTrue
        )
        _ = VTSessionSetProperty(
            vtSession,
            key: kVTCompressionPropertyKey_AllowFrameReordering,
            value: kCFBooleanFalse
        )
        _ = VTSessionSetProperty(
            vtSession,
            key: kVTCompressionPropertyKey_MaxFrameDelayCount,
            value: NSNumber(value: 0)
        )
        _ = VTSessionSetProperty(
            vtSession,
            key: kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
            value: kCFBooleanTrue
        )
        _ = VTSessionSetProperty(
            vtSession,
            key: kVTCompressionPropertyKey_MaxKeyFrameInterval,
            value: NSNumber(value: Int32(clamping: gopSize))
        )
        _ = VTSessionSetProperty(
            vtSession,
            key: kVTCompressionPropertyKey_ExpectedFrameRate,
            value: NSNumber(value: Int32(clamping: self.fps))
        )
        if isHevc {
            _ = VTSessionSetProperty(
                vtSession,
                key: kVTCompressionPropertyKey_ProfileLevel,
                value: kVTProfileLevel_HEVC_Main_AutoLevel
            )
        } else {
            let mainStatus = VTSessionSetProperty(
                vtSession,
                key: kVTCompressionPropertyKey_ProfileLevel,
                value: kVTProfileLevel_H264_Main_AutoLevel
            )
            if mainStatus != noErr {
                _ = VTSessionSetProperty(
                    vtSession,
                    key: kVTCompressionPropertyKey_ProfileLevel,
                    value: kVTProfileLevel_H264_Baseline_AutoLevel
                )
            }
        }

        applyVideoToolboxBitrate(
            session: vtSession,
            bitrateKbps: bitrateKbps
        )

        let prepStatus = VTCompressionSessionPrepareToEncodeFrames(vtSession)
        guard prepStatus == noErr else {
            VTCompressionSessionInvalidate(vtSession)
            throw VideoToolboxInitError.prepareFailed(status: prepStatus)
        }
        return vtSession
    }

    func reconfigure(width: UInt32, height: UInt32) -> Bool {
        guard width >= 2, height >= 2 else { return false }
        sessionLock.lock()
        if sessionInvalidated {
            sessionLock.unlock()
            return false
        }
        if width == currentWidth && height == currentHeight {
            forceNextKeyframe = true
            sessionLock.unlock()
            return true
        }
        let bitrate = currentBitrateKbps
        sessionLock.unlock()

        guard let newSession = try? createCompressionSession(
            width: width,
            height: height,
            bitrateKbps: bitrate
        ) else {
            return false
        }

        sessionLock.lock()
        if sessionInvalidated {
            sessionLock.unlock()
            VTCompressionSessionInvalidate(newSession)
            return false
        }
        let oldSession = session
        session = newSession
        currentWidth = width
        currentHeight = height
        lastPixelBuffer = nil
        forceNextKeyframe = true
        sessionLock.unlock()

        if let oldSession {
            _ = VTCompressionSessionCompleteFrames(oldSession, untilPresentationTimeStamp: .invalid)
            VTCompressionSessionInvalidate(oldSession)
        }
        return true
    }

    func currentDimensions() -> (UInt32, UInt32) {
        sessionLock.lock()
        defer { sessionLock.unlock() }
        return (currentWidth, currentHeight)
    }

    deinit {
        shutdownSession()
    }

    private func signalFirstFrameWaiter() {
        sessionLock.lock()
        if !firstFrameSignaled {
            firstFrameSignaled = true
            firstFrameSemaphore.signal()
        }
        sessionLock.unlock()
    }

    /// Blocks until the first complete video frame is captured (or the stream stops/times out).
    func waitForFirstFrame(timeoutSeconds: Double) -> Bool {
        _ = firstFrameSemaphore.wait(timeout: .now() + max(0.05, timeoutSeconds))
        if isFinished() {
            return false
        }
        sessionLock.lock()
        let ready = !sessionInvalidated && lastPixelBuffer != nil
        sessionLock.unlock()
        return ready
    }

    /// Enables stdout packet emission after `READY_ENCODED` has been written and schedules an
    /// immediate IDR encode of the captured initial buffer so even a static window emits Frame 0.
    func enableOutputAndEmitInitialKeyframe() {
        sessionLock.lock()
        outputEnabled = true
        forceNextKeyframe = true
        keyframeRequestGeneration &+= 1
        let targetGen = keyframeRequestGeneration
        let canEmit = !sessionInvalidated && lastPixelBuffer != nil
        sessionLock.unlock()

        guard canEmit else { return }
        encodeQueue.async { [weak self] in
            self?.reencodeLastFrameIfKeyframeStillPending(expectedGeneration: targetGen)
        }
    }

    func requestKeyframe() {
        sessionLock.lock()
        forceNextKeyframe = true
        keyframeRequestGeneration &+= 1
        let targetGen = keyframeRequestGeneration
        let canSchedule = !sessionInvalidated && outputEnabled
        sessionLock.unlock()

        guard canSchedule else { return }
        // If ScreenCaptureKit is idle on a static window and does not deliver a live callback
        // within 25 ms, re-encode the retained CVPixelBuffer immediately as an IDR keyframe.
        encodeQueue.asyncAfter(deadline: .now() + .milliseconds(keyframeFallbackDelayMs)) { [weak self] in
            self?.reencodeLastFrameIfKeyframeStillPending(expectedGeneration: targetGen)
        }
    }

    private func encodePixelBufferLocked(
        vtSession: VTCompressionSession,
        pixelBuffer: CVPixelBuffer,
        captureUs: UInt64,
        encodeStartUs: UInt64,
        forceKeyframe: Bool
    ) -> (status: OSStatus, refcon: UnsafeMutableRawPointer) {
        let duration = CMTime(value: 1, timescale: CMTimeScale(fps))

        // Feed a steady monotonic PTS based on frame index rather than raw wall-clock capture PTS
        // so idle gaps on a static screen do not cause VideoToolbox rate control to emit a huge
        // catch-up burst on the next frame.
        let frameIndex = encodedFrameIndex
        encodedFrameIndex += 1
        let encodePts = CMTime(value: frameIndex, timescale: CMTimeScale(fps))

        let frameProperties: CFDictionary? = forceKeyframe
            ? ([kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue as Any] as CFDictionary)
            : nil

        let timingCtx = EncodedFrameTimingContext(
            captureUs: captureUs,
            encodeStartUs: encodeStartUs
        )
        let frameRefcon = Unmanaged.passRetained(timingCtx).toOpaque()
        let encodeStatus = VTCompressionSessionEncodeFrame(
            vtSession,
            imageBuffer: pixelBuffer,
            presentationTimeStamp: encodePts,
            duration: duration,
            frameProperties: frameProperties,
            sourceFrameRefcon: frameRefcon,
            infoFlagsOut: nil
        )
        return (encodeStatus, frameRefcon)
    }

    private func reencodeLastFrameIfKeyframeStillPending(expectedGeneration: UInt64) {
        guard !isFinished() else {
            return
        }
        let encodeStartUs = monotonicNowUs()
        sessionLock.lock()
        guard !sessionInvalidated,
              outputEnabled,
              forceNextKeyframe,
              keyframeRequestGeneration == expectedGeneration,
              let vtSession = session,
              let pixelBuffer = lastPixelBuffer
        else {
            sessionLock.unlock()
            return
        }
        let pbWidth = UInt32(CVPixelBufferGetWidth(pixelBuffer))
        let pbHeight = UInt32(CVPixelBufferGetHeight(pixelBuffer))
        guard pbWidth == currentWidth && pbHeight == currentHeight else {
            sessionLock.unlock()
            return
        }
        forceNextKeyframe = false
        let (encodeStatus, frameRefcon) = encodePixelBufferLocked(
            vtSession: vtSession,
            pixelBuffer: pixelBuffer,
            captureUs: 0,
            encodeStartUs: encodeStartUs,
            forceKeyframe: true
        )
        sessionLock.unlock()

        if encodeStatus != noErr {
            Unmanaged<EncodedFrameTimingContext>.fromOpaque(frameRefcon).release()
            writeStderrLine(
                QmmcFrameCodec.formatErrorLine(
                    code: .backendUnavailable,
                    detail: "VTCompressionSessionEncodeFrame (keyframe refresh) failed with OSStatus \(encodeStatus)"
                )
            )
            requestStop(exitCode: 1)
        }
    }

    func setBitrateKbps(_ bitrateKbps: UInt32) {
        guard bitrateKbps > 0 else { return }
        sessionLock.lock()
        currentBitrateKbps = bitrateKbps
        if !sessionInvalidated, let vtSession = session {
            applyVideoToolboxBitrate(
                session: vtSession,
                bitrateKbps: bitrateKbps
            )
        }
        sessionLock.unlock()
    }

    func requestStop(exitCode: Int32 = 0) {
        stateLock.lock()
        if !finished {
            self.exitCode = exitCode
            finished = true
            doneSemaphore.signal()
        }
        stateLock.unlock()
        signalFirstFrameWaiter()
    }

    func waitUntilFinished() -> Int32 {
        doneSemaphore.wait()
        stateLock.lock()
        defer { stateLock.unlock() }
        return exitCode
    }

    func shutdownSession() {
        sessionLock.lock()
        sessionInvalidated = true
        lastPixelBuffer = nil
        let activeSession = session
        session = nil
        if !firstFrameSignaled {
            firstFrameSignaled = true
            firstFrameSemaphore.signal()
        }
        sessionLock.unlock()

        if let activeSession {
            _ = VTCompressionSessionCompleteFrames(activeSession, untilPresentationTimeStamp: .invalid)
            VTCompressionSessionInvalidate(activeSession)
        }
    }

    private func isFinished() -> Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        return finished
    }

    private func isOutputEnabled() -> Bool {
        sessionLock.lock()
        defer { sessionLock.unlock() }
        return outputEnabled && !sessionInvalidated
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        if type == .audio {
            guard isOutputEnabled() else {
                return
            }
            handleAudioSampleBuffer(sampleBuffer)
            return
        }
        guard type == .screen, isCompleteFrameSampleBuffer(sampleBuffer) else {
            return
        }
        guard !isFinished() else {
            return
        }
        guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else {
            return
        }

        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let nowHostTime = CMClockGetTime(CMClockGetHostTimeClock())
        let captureUs: UInt64
        if pts.isNumeric && nowHostTime.isNumeric {
            let deltaSec = CMTimeGetSeconds(CMTimeSubtract(nowHostTime, pts))
            if deltaSec.isFinite && deltaSec > 0 && deltaSec < 0.5 {
                captureUs = UInt64(deltaSec * 1_000_000.0)
            } else {
                captureUs = 0
            }
        } else {
            captureUs = 0
        }

        let encodeStartUs = monotonicNowUs()
        let pbWidth = UInt32(CVPixelBufferGetWidth(pixelBuffer))
        let pbHeight = UInt32(CVPixelBufferGetHeight(pixelBuffer))

        sessionLock.lock()
        guard !sessionInvalidated, let vtSession = session else {
            sessionLock.unlock()
            return
        }
        if pbWidth != currentWidth || pbHeight != currentHeight {
            sessionLock.unlock()
            return
        }
        lastPixelBuffer = pixelBuffer
        if !firstFrameSignaled {
            firstFrameSignaled = true
            firstFrameSemaphore.signal()
        }
        guard outputEnabled else {
            sessionLock.unlock()
            return
        }
        let shouldForceKeyframe = forceNextKeyframe
        forceNextKeyframe = false

        let (encodeStatus, frameRefcon) = encodePixelBufferLocked(
            vtSession: vtSession,
            pixelBuffer: pixelBuffer,
            captureUs: captureUs,
            encodeStartUs: encodeStartUs,
            forceKeyframe: shouldForceKeyframe
        )
        sessionLock.unlock()

        if encodeStatus != noErr {
            Unmanaged<EncodedFrameTimingContext>.fromOpaque(frameRefcon).release()
            writeStderrLine(
                QmmcFrameCodec.formatErrorLine(
                    code: .backendUnavailable,
                    detail: "VTCompressionSessionEncodeFrame failed with OSStatus \(encodeStatus)"
                )
            )
            requestStop(exitCode: 1)
        }
    }

    fileprivate func handleEncodedSample(
        status: OSStatus,
        infoFlags: VTEncodeInfoFlags,
        sampleBuffer: CMSampleBuffer?,
        timingContext: EncodedFrameTimingContext?
    ) {
        if isFinished() {
            return
        }
        guard status == noErr else {
            writeStderrLine(
                QmmcFrameCodec.formatErrorLine(
                    code: .backendUnavailable,
                    detail: "VideoToolbox output callback error (OSStatus \(status))"
                )
            )
            requestStop(exitCode: 1)
            return
        }
        if infoFlags.contains(.frameDropped) {
            return
        }
        guard let sampleBuffer,
              let dataBuffer = CMSampleBufferGetDataBuffer(sampleBuffer)
        else {
            return
        }

        let dataLength = CMBlockBufferGetDataLength(dataBuffer)
        guard dataLength > 0 else {
            return
        }

        var lengthPrefixed = Data(count: dataLength)
        let copyStatus = lengthPrefixed.withUnsafeMutableBytes { rawBuffer -> OSStatus in
            guard let base = rawBuffer.baseAddress else { return -1 }
            return CMBlockBufferCopyDataBytes(
                dataBuffer,
                atOffset: 0,
                dataLength: dataLength,
                destination: base
            )
        }
        guard copyStatus == kCMBlockBufferNoErr else {
            requestStop(exitCode: 1)
            return
        }

        let isKeyframe = isEncodedSampleKeyframe(sampleBuffer)
            || lengthPrefixedContainsKeyframe(lengthPrefixed, isHevc: isHevc)
        var parameterSets: [Data] = []
        if isKeyframe, let formatDesc = CMSampleBufferGetFormatDescription(sampleBuffer) {
            parameterSets = isHevc
                ? extractHevcParameterSets(from: formatDesc)
                : extractH264ParameterSets(from: formatDesc)
        }

        let encodeDoneUs = monotonicNowUs()
        let captureUs = timingContext?.captureUs ?? 0
        let encodeUs: UInt64
        if let startUs = timingContext?.encodeStartUs, encodeDoneUs >= startUs {
            encodeUs = encodeDoneUs - startUs
        } else {
            encodeUs = 0
        }

        do {
            let annexB = try QmehFrameCodec.convertLengthPrefixedToAnnexB(
                lengthPrefixed,
                parameterSets: parameterSets,
                isHevc: isHevc
            )
            guard !annexB.isEmpty else {
                return
            }
            let packet = QmehFramePacket(
                isKeyframe: isKeyframe,
                isHevc: isHevc,
                captureUs: captureUs,
                encodeUs: encodeUs,
                payload: annexB
            )
            let wireBytes = try QmehFrameCodec.encode(packet)

            writeLock.lock()
            let wroteOk = !isFinished() && writeAll(fd: STDOUT_FILENO, data: wireBytes)
            writeLock.unlock()

            if !wroteOk {
                requestStop(exitCode: 0)
                return
            }

            stateLock.lock()
            emittedFrames += 1
            if maxFrames > 0 && emittedFrames >= maxFrames && !finished {
                finished = true
                exitCode = 0
                doneSemaphore.signal()
            }
            stateLock.unlock()
        } catch {
            requestStop(exitCode: 1)
        }
    }

    private func handleAudioSampleBuffer(_ sampleBuffer: CMSampleBuffer) {
        guard !isFinished(), let encoder = audioEncoder else {
            return
        }

        audioLock.lock()
        let packets = encoder.encodeSampleBuffer(sampleBuffer)
        let sampleRateHz = encoder.outputSampleRateHz
        let channels = encoder.outputChannels
        audioLock.unlock()

        guard !packets.isEmpty else {
            return
        }

        for payload in packets {
            guard !payload.isEmpty, payload.count <= QmeaPacketEncoder.maxDatagramPayloadBytes else {
                continue
            }
            let wireBytes = QmeaPacketEncoder.encode(
                payload: payload,
                sampleRateHz: sampleRateHz,
                channels: channels
            )
            writeLock.lock()
            let wroteOk = !isFinished() && writeAll(fd: STDOUT_FILENO, data: wireBytes)
            writeLock.unlock()
            if !wroteOk {
                requestStop(exitCode: 0)
                return
            }
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        requestStop(exitCode: 1)
    }
}

/// Runs live direct `ScreenCaptureKit` -> `VideoToolbox` `QMEH` encoded streaming mode (`--encode`).
func runLiveEncodedStreaming(options: MacCaptureCliOptions) async -> Int32 {
    if detectScreenLocked() == true {
        writeStderrLine(
            QmmcFrameCodec.formatErrorLine(
                code: .sessionLocked,
                detail: "macOS desktop session screen is locked"
            )
        )
        return 1
    }

    if !CGPreflightScreenCaptureAccess() {
        writeStderrLine(
            QmmcFrameCodec.formatErrorLine(
                code: .permissionDenied,
                detail: "Screen Recording permission is not granted"
            )
        )
        return 1
    }

    let content: SCShareableContent
    do {
        content = try await SCShareableContent.excludingDesktopWindows(
            false,
            onScreenWindowsOnly: options.windowId == nil
        )
    } catch {
        writeStderrLine(
            QmmcFrameCodec.formatErrorLine(
                code: .backendUnavailable,
                detail: "SCShareableContent query failed: \(error.localizedDescription)"
            )
        )
        return 1
    }

    // Always use NV12 geometry rules (even width/height >= 2) for 4:2:0 VideoToolbox encoding.
    let resolved: ResolvedCaptureTarget
    switch resolveCaptureTarget(content: content, options: options, pixelFormat: .nv12) {
    case .success(let target):
        resolved = target
    case .failure(let err):
        writeStderrLine(QmmcFrameCodec.formatErrorLine(code: err.code, detail: err.detail))
        return err.exitCode
    }

    let queue = DispatchQueue(label: "quickmote.maccapture.encoded", qos: .userInteractive)
    let writer: LiveQmehEncodedWriter
    do {
        writer = try LiveQmehEncodedWriter(
            width: resolved.width,
            height: resolved.height,
            fps: options.fps,
            requestedCodec: options.codec,
            bitrateKbps: options.bitrateKbps,
            gopSize: options.gopSize,
            maxFrames: options.frames,
            capturesAudio: options.captureAudio,
            encodeQueue: queue,
            waitForFirstFrame: resolved.isSingleWindow
        )
    } catch {
        if options.codec == .auto && resolved.width <= 4096 && resolved.height <= 4096 {
            do {
                writer = try LiveQmehEncodedWriter(
                    width: resolved.width,
                    height: resolved.height,
                    fps: options.fps,
                    requestedCodec: .h264,
                    bitrateKbps: options.bitrateKbps,
                    gopSize: options.gopSize,
                    maxFrames: options.frames,
                    capturesAudio: options.captureAudio,
                    encodeQueue: queue,
                    waitForFirstFrame: resolved.isSingleWindow
                )
            } catch let fallbackError {
                writeStderrLine(
                    QmmcFrameCodec.formatErrorLine(
                        code: .backendUnavailable,
                        detail: "failed to initialize VideoToolbox encoder: \(fallbackError)"
                    )
                )
                return 1
            }
        } else {
            writeStderrLine(
                QmmcFrameCodec.formatErrorLine(
                    code: .backendUnavailable,
                    detail: "failed to initialize VideoToolbox encoder: \(error)"
                )
            )
            return 1
        }
    }

    let filter = resolved.filter
    let config = makeStreamConfiguration(
        width: resolved.width,
        height: resolved.height,
        fps: options.fps,
        pixelFormat: .nv12,
        showsCursor: !options.hideCursor,
        singleWindowMode: resolved.isSingleWindow,
        capturesAudio: writer.audioEnabled
    )
    let stream = SCStream(filter: filter, configuration: config, delegate: writer)

    var audioOutputActive = false
    do {
        try stream.addStreamOutput(writer, type: .screen, sampleHandlerQueue: queue)
        if options.captureAudio && writer.audioEnabled {
            let audioQueue = DispatchQueue(label: "quickmote.maccapture.audio", qos: .userInteractive)
            do {
                try stream.addStreamOutput(writer, type: .audio, sampleHandlerQueue: audioQueue)
                audioOutputActive = true
            } catch {
                writeStderrLine("WARN audio_stream_output_unavailable: \(error.localizedDescription)")
            }
        }
        try await stream.startCapture()
    } catch {
        writer.shutdownSession()
        writeStderrLine(
            QmmcFrameCodec.formatErrorLine(
                code: .backendUnavailable,
                detail: "failed to start ScreenCaptureKit encoded stream: \(error.localizedDescription)"
            )
        )
        return 1
    }

    // In single-window mode, verify ScreenCaptureKit actually delivers a complete frame before
    // advertising READY_ENCODED. Unordered AppKit phantom windows, minimized windows, and
    // transient splash windows accept startCapture() cleanly yet emit zero video frames forever.
    if resolved.isSingleWindow {
        let gotFirstFrame = await withCheckedContinuation { (continuation: CheckedContinuation<Bool, Never>) in
            DispatchQueue.global(qos: .userInitiated).async {
                continuation.resume(returning: writer.waitForFirstFrame(timeoutSeconds: 1.5))
            }
        }
        if !gotFirstFrame {
            do {
                try await stream.stopCapture()
            } catch {
                // Ignore stop errors if the window already closed.
            }
            writer.shutdownSession()
            writeStderrLine(
                QmmcFrameCodec.formatErrorLine(
                    code: .noDisplay,
                    detail: "window \(resolved.displayId) produced no video frames"
                )
            )
            return 1
        }
    }

    // Install clean signal handlers for SIGINT / SIGTERM.
    signal(SIGINT, SIG_IGN)
    signal(SIGTERM, SIG_IGN)
    let sigintSource = DispatchSource.makeSignalSource(signal: SIGINT, queue: .global(qos: .utility))
    sigintSource.setEventHandler { writer.requestStop(exitCode: 0) }
    sigintSource.resume()

    let sigtermSource = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .global(qos: .utility))
    sigtermSource.setEventHandler { writer.requestStop(exitCode: 0) }
    sigtermSource.resume()

    // Read live stdin control commands ("KEYFRAME\n", "BITRATE <kbps>\n", "RESIZE <w> <h>\n",
    // "STOP\n") and exit cleanly on stdin EOF when launched over a pipe.
    let resizeCoordinator = WindowResizeCoordinator(
        stream: stream,
        writer: writer,
        options: options,
        resolved: resolved,
        capturesAudio: audioOutputActive
    )
    if isatty(STDIN_FILENO) == 0 {
        DispatchQueue.global(qos: .userInteractive).async {
            var lineBuffer = Data()
            var chunk = [UInt8](repeating: 0, count: 256)
            while true {
                let n = Darwin.read(STDIN_FILENO, &chunk, chunk.count)
                if n < 0 && errno == EINTR {
                    continue
                }
                if n <= 0 {
                    writer.requestStop(exitCode: 0)
                    return
                }
                lineBuffer.append(contentsOf: chunk[0..<n])
                while let newlineIdx = lineBuffer.firstIndex(of: 0x0A) {
                    let lineData = Data(lineBuffer[lineBuffer.startIndex..<newlineIdx])
                    lineBuffer.removeSubrange(lineBuffer.startIndex...newlineIdx)
                    guard let rawLine = String(data: lineData, encoding: .utf8) else {
                        continue
                    }
                    let cmd = rawLine.trimmingCharacters(in: .whitespacesAndNewlines)
                    if cmd == "KEYFRAME" {
                        writer.requestKeyframe()
                    } else if cmd == "STOP" {
                        writer.requestStop(exitCode: 0)
                        return
                    } else if cmd.hasPrefix("BITRATE ") {
                        let arg = cmd.dropFirst("BITRATE ".count)
                            .trimmingCharacters(in: .whitespacesAndNewlines)
                        if let kbps = UInt32(arg), kbps > 0 {
                            writer.setBitrateKbps(kbps)
                        }
                    } else if cmd.hasPrefix("RESIZE ") {
                        let parts = cmd.dropFirst("RESIZE ".count)
                            .split(whereSeparator: { $0.isWhitespace })
                        if parts.count == 2,
                           let reqW = UInt32(parts[0]),
                           let reqH = UInt32(parts[1]),
                           reqW >= 64,
                           reqH >= 64
                        {
                            Task {
                                await resizeCoordinator.requestResize(width: reqW, height: reqH)
                            }
                        }
                    }
                }
            }
        }
    }

    // Emit READY_ENCODED handshake on stderr now that ScreenCaptureKit + VideoToolbox are active.
    let readyLine = QmehFrameCodec.formatReadyEncodedLine(
        width: resolved.width,
        height: resolved.height,
        fps: options.fps,
        codec: writer.codecName,
        displayId: resolved.displayId,
        displays: resolved.displayCount,
        scale: resolved.scale,
        hardwareAccelerated: writer.hardwareAccelerated
    )
    writeStderrLine(readyLine)
    if resolved.isSingleWindow {
        writer.enableOutputAndEmitInitialKeyframe()
    }

    let exitCode = await withCheckedContinuation { (continuation: CheckedContinuation<Int32, Never>) in
        DispatchQueue.global(qos: .userInitiated).async {
            let code = writer.waitUntilFinished()
            continuation.resume(returning: code)
        }
    }

    sigintSource.cancel()
    sigtermSource.cancel()

    do {
        try await stream.stopCapture()
    } catch {
        // Ignore stop errors during shutdown.
    }

    writer.shutdownSession()
    return exitCode
}

/// Serializes live Accessibility window resizes and ScreenCaptureKit/VideoToolbox reconfigurations
/// for single-window macOS Seamless Apps streams.
private actor WindowResizeCoordinator {
    private let stream: SCStream
    private let writer: LiveQmehEncodedWriter
    private let options: MacCaptureCliOptions
    private let resolved: ResolvedCaptureTarget
    private let capturesAudio: Bool

    init(
        stream: SCStream,
        writer: LiveQmehEncodedWriter,
        options: MacCaptureCliOptions,
        resolved: ResolvedCaptureTarget,
        capturesAudio: Bool
    ) {
        self.stream = stream
        self.writer = writer
        self.options = options
        self.resolved = resolved
        self.capturesAudio = capturesAudio
    }

    func requestResize(width: UInt32, height: UInt32) async {
        guard resolved.isSingleWindow,
              let windowId = options.windowId,
              let ownerPid = resolved.ownerPid,
              ownerPid > 0
        else {
            return
        }

        _ = resizeMacWindowViaAccessibility(
            ownerPid: ownerPid,
            windowId: CGWindowID(windowId),
            requestedWidth: Double(width),
            requestedHeight: Double(height)
        )

        try? await Task.sleep(nanoseconds: 50_000_000)

        guard let actualFrame = queryWindowBounds(windowId: CGWindowID(windowId)),
              actualFrame.width >= 50,
              actualFrame.height >= 50
        else {
            return
        }

        let maxDim: Double = writer.isHevc ? 5120.0 : 4096.0
        let maxSide = max(actualFrame.width, actualFrame.height, 1.0)
        let effectiveScale = min(resolved.scale, maxDim / maxSide)
        let evenW = UInt32(max(2, Int((actualFrame.width * effectiveScale).rounded()) & ~1))
        let evenH = UInt32(max(2, Int((actualFrame.height * effectiveScale).rounded()) & ~1))

        let (prevW, prevH) = writer.currentDimensions()
        guard writer.reconfigure(width: evenW, height: evenH) else {
            return
        }
        let updatedConfig = makeStreamConfiguration(
            width: evenW,
            height: evenH,
            fps: options.fps,
            pixelFormat: .nv12,
            showsCursor: !options.hideCursor,
            singleWindowMode: true,
            capturesAudio: capturesAudio
        )
        do {
            try await stream.updateConfiguration(updatedConfig)
            writer.requestKeyframe()
        } catch {
            // Roll back encoder dimensions if macOS rejects a transient update so incoming
            // SCStream frames at the previous resolution are not silently dropped.
            _ = writer.reconfigure(width: prevW, height: prevH)
        }
    }
}

private typealias AxGetWindowFn = @convention(c) (AXUIElement, UnsafeMutablePointer<CGWindowID>) -> AXError

private func queryWindowBounds(windowId: CGWindowID) -> CGRect? {
    guard let list = CGWindowListCopyWindowInfo([.optionIncludingWindow], windowId) as? [[String: Any]],
          let info = list.first,
          let boundsDict = info[kCGWindowBounds as String]
    else {
        return nil
    }
    var rect = CGRect.zero
    guard CGRectMakeWithDictionaryRepresentation(boundsDict as! CFDictionary, &rect) else {
        return nil
    }
    return rect
}

private func resizeMacWindowViaAccessibility(
    ownerPid: pid_t,
    windowId: CGWindowID,
    requestedWidth: Double,
    requestedHeight: Double
) -> Bool {
    guard AXIsProcessTrusted() else { return false }
    let currentBounds = queryWindowBounds(windowId: windowId)

    let displayId: CGDirectDisplayID = {
        if let rect = currentBounds {
            var matched: CGDirectDisplayID = 0
            var count: UInt32 = 0
            let center = CGPoint(x: rect.midX, y: rect.midY)
            if CGGetDisplaysWithPoint(center, 1, &matched, &count) == .success && count > 0 {
                return matched
            }
        }
        return CGMainDisplayID()
    }()
    let displayRect = CGDisplayBounds(displayId)
    let topMargin: Double = displayId == CGMainDisplayID() ? 32.0 : 0.0
    let maxW = max(320.0, displayRect.width)
    let maxH = max(240.0, displayRect.height - topMargin)
    let targetW = min(max(320.0, requestedWidth), maxW)
    let targetH = min(max(240.0, requestedHeight), maxH)

    let appEl = AXUIElementCreateApplication(ownerPid)
    var windowsRef: CFTypeRef?
    guard AXUIElementCopyAttributeValue(appEl, kAXWindowsAttribute as CFString, &windowsRef) == .success,
          let axWindows = windowsRef as? [AXUIElement],
          !axWindows.isEmpty
    else {
        return false
    }

    let getWindowSym = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "_AXUIElementGetWindow")
    let getWindowFn = getWindowSym.map { unsafeBitCast($0, to: AxGetWindowFn.self) }

    var matchedWindow: AXUIElement?
    if let getWindowFn {
        for candidate in axWindows {
            var candidateId: CGWindowID = 0
            if getWindowFn(candidate, &candidateId) == .success && candidateId == windowId {
                matchedWindow = candidate
                break
            }
        }
    }
    if matchedWindow == nil, let bounds = currentBounds {
        var bestDist = Double.greatestFiniteMagnitude
        for candidate in axWindows {
            var posRef: CFTypeRef?
            var sizeRef: CFTypeRef?
            guard AXUIElementCopyAttributeValue(candidate, kAXPositionAttribute as CFString, &posRef) == .success,
                  AXUIElementCopyAttributeValue(candidate, kAXSizeAttribute as CFString, &sizeRef) == .success,
                  let posVal = posRef,
                  let sizeVal = sizeRef
            else {
                continue
            }
            var pos = CGPoint.zero
            var size = CGSize.zero
            if AXValueGetValue(posVal as! AXValue, .cgPoint, &pos),
               AXValueGetValue(sizeVal as! AXValue, .cgSize, &size)
            {
                let dist = abs(pos.x - bounds.origin.x) + abs(pos.y - bounds.origin.y)
                    + abs(size.width - bounds.width) + abs(size.height - bounds.height)
                if dist < bestDist {
                    bestDist = dist
                    matchedWindow = candidate
                }
            }
        }
    }
    guard let targetAxWindow = matchedWindow ?? axWindows.first else {
        return false
    }

    if let rect = currentBounds {
        var newOrigin = rect.origin
        let minY = displayRect.minY + topMargin
        if newOrigin.x + targetW > displayRect.maxX {
            newOrigin.x = max(displayRect.minX, displayRect.maxX - targetW)
        }
        if newOrigin.y + targetH > displayRect.maxY {
            newOrigin.y = max(minY, displayRect.maxY - targetH)
        }
        if newOrigin != rect.origin {
            var mutableOrigin = newOrigin
            if let posValue = AXValueCreate(.cgPoint, &mutableOrigin) {
                _ = AXUIElementSetAttributeValue(targetAxWindow, kAXPositionAttribute as CFString, posValue)
            }
        }
    }

    var newSize = CGSize(width: targetW, height: targetH)
    guard let sizeValue = AXValueCreate(.cgSize, &newSize) else {
        return false
    }
    return AXUIElementSetAttributeValue(targetAxWindow, kAXSizeAttribute as CFString, sizeValue) == .success
}

/// Locates the primary window owned by the application matching `query` (bundle ID or
/// application name) via ScreenCaptureKit (including windows on other macOS Spaces),
/// filtering out invisible/tiny/off-display helper windows and strictly excluding Quickmote's own
/// windows.
func runFindWindowJson(query: String, excludedWindowIds: Set<UInt32> = []) async -> Int32 {
    let caps = MacOsHostCapabilities.current
    guard caps.seamlessAppsHostSupported else {
        writeStdoutLine("{\"found\":false,\"reason\":\"macos_version_below_14_2\"}")
        return 0
    }

    let content: SCShareableContent
    do {
        content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: false)
    } catch {
        writeStdoutLine("{\"found\":false,\"reason\":\"screen_recording_unavailable\"}")
        return 0
    }

    let cgList = (CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as? [[String: Any]]) ?? []
    var cgWindowInfoById: [CGWindowID: [String: Any]] = [:]
    cgWindowInfoById.reserveCapacity(cgList.count)
    for info in cgList {
        if let wid = info[kCGWindowNumber as String] as? UInt32 {
            cgWindowInfoById[wid] = info
        }
    }
    let displayFrames = content.displays.map(\.frame)

    let candidates: [AppWindowCandidate] = content.windows.compactMap { window in
        guard let owner = window.owningApplication, owner.processID > 0 else {
            return nil
        }
        let cgInfo = cgWindowInfoById[window.windowID]
        let alpha = (cgInfo?[kCGWindowAlpha as String] as? Double)
            ?? (cgInfo?[kCGWindowAlpha as String] as? NSNumber)?.doubleValue
            ?? 1.0
        let sharingState = (cgInfo?[kCGWindowSharingState as String] as? Int)
            ?? (cgInfo?[kCGWindowSharingState as String] as? NSNumber)?.intValue
            ?? 1
        let intersectsDisplay = displayFrames.isEmpty
            || displayFrames.contains { $0.intersects(window.frame) }

        return AppWindowCandidate(
            windowId: window.windowID,
            ownerPid: owner.processID,
            bundleIdentifier: owner.bundleIdentifier,
            applicationName: owner.applicationName,
            title: window.title,
            windowLayer: window.windowLayer,
            isOnScreen: window.isOnScreen,
            alpha: alpha,
            sharingState: sharingState,
            x: window.frame.origin.x,
            y: window.frame.origin.y,
            width: window.frame.size.width,
            height: window.frame.size.height,
            intersectsAnyDisplay: intersectsDisplay
        )
    }

    guard let best = AppWindowSelection.selectBest(
        candidates: candidates,
        query: query,
        excludedWindowIds: excludedWindowIds
    ) else {
        writeStdoutLine("{\"found\":false}")
        return 0
    }

    let payload: [String: Any] = [
        "found": true,
        "window_id": best.windowId,
        "owner_pid": best.ownerPid,
        "x": best.x,
        "y": best.y,
        "width": best.width,
        "height": best.height,
        "on_screen": best.isOnScreen,
        "has_title": best.hasNonEmptyTitle,
    ]
    if let data = try? JSONSerialization.data(withJSONObject: payload, options: [.sortedKeys]),
       let text = String(data: data, encoding: .utf8)
    {
        writeStdoutLine(text)
    } else {
        writeStdoutLine("{\"found\":false}")
    }
    return 0
}

func runCheckAppJson(query: String) -> Int32 {
    let normalizedQuery = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    let queryBase = normalizedQuery.hasSuffix(".app")
        ? String(normalizedQuery.dropLast(4))
        : normalizedQuery
    guard !queryBase.isEmpty else {
        writeStdoutLine("{\"pids\":[],\"running\":false,\"window_count\":0}")
        return 0
    }

    let ownBundle = Bundle.main.bundleIdentifier
    let matchingApps = NSWorkspace.shared.runningApplications.filter { app in
        guard !app.isTerminated, app.processIdentifier > 0 else { return false }
        let bundle = (app.bundleIdentifier ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        let name = (app.localizedName ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        if !bundle.isEmpty,
           MacOsHostCapabilities.shouldExcludeWindow(
               bundleIdentifier: bundle,
               ownBundleIdentifier: ownBundle
           )
        {
            return false
        }
        return (!bundle.isEmpty && bundle == normalizedQuery) || (!name.isEmpty && name == queryBase)
    }

    let matchingPids = Set(matchingApps.map(\.processIdentifier))
    var eligibleWindowCount = 0
    if !matchingPids.isEmpty,
       let cgList = CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as? [[String: Any]]
    {
        for info in cgList {
            let pid = (info[kCGWindowOwnerPID as String] as? Int32)
                ?? (info[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value
                ?? 0
            guard matchingPids.contains(pid) else { continue }
            let layer = (info[kCGWindowLayer as String] as? Int)
                ?? (info[kCGWindowLayer as String] as? NSNumber)?.intValue
                ?? -1
            guard layer == 0 else { continue }
            let alpha = (info[kCGWindowAlpha as String] as? Double)
                ?? (info[kCGWindowAlpha as String] as? NSNumber)?.doubleValue
                ?? 1.0
            guard alpha.isFinite, alpha > 0.0 else { continue }
            let sharingState = (info[kCGWindowSharingState as String] as? Int)
                ?? (info[kCGWindowSharingState as String] as? NSNumber)?.intValue
                ?? 1
            guard sharingState != 0 else { continue }
            guard let boundsDict = info[kCGWindowBounds as String] as? NSDictionary,
                  let bounds = CGRect(dictionaryRepresentation: boundsDict),
                  bounds.width >= AppWindowSelection.minimumWidth,
                  bounds.height >= AppWindowSelection.minimumHeight
            else {
                continue
            }
            let isOnScreen = (info[kCGWindowIsOnscreen as String] as? Bool)
                ?? ((info[kCGWindowIsOnscreen as String] as? NSNumber)?.boolValue ?? false)
            // Ignore hidden/ordered-out helper windows (e.g. Qt/Anki profile pickers or splash
            // windows) that remain titled off-screen while only one visible app window exists.
            if isOnScreen {
                eligibleWindowCount += 1
            }
        }
    }

    let payload: [String: Any] = [
        "running": !matchingPids.isEmpty,
        "pids": matchingPids.sorted(),
        "window_count": eligibleWindowCount,
    ]
    if let data = try? JSONSerialization.data(withJSONObject: payload, options: [.sortedKeys]),
       let text = String(data: data, encoding: .utf8)
    {
        writeStdoutLine(text)
    } else {
        writeStdoutLine("{\"pids\":[],\"running\":false,\"window_count\":0}")
    }
    return 0
}

func runTerminateAppPidJson(pid: Int32) -> Int32 {
    guard pid > 0, pid != ProcessInfo.processInfo.processIdentifier,
          let app = NSRunningApplication(processIdentifier: pid),
          !app.isTerminated
    else {
        writeStdoutLine("{\"terminated\":false}")
        return 0
    }
    let bundle = (app.bundleIdentifier ?? "")
        .trimmingCharacters(in: .whitespacesAndNewlines)
        .lowercased()
    if bundle == "com.apple.finder"
        || bundle.hasPrefix("io.quickmote.")
        || bundle.hasPrefix("dev.quickmote.")
    {
        writeStdoutLine("{\"terminated\":false}")
        return 0
    }
    let accepted = app.terminate()
    writeStdoutLine(accepted ? "{\"terminated\":true}" : "{\"terminated\":false}")
    return 0
}

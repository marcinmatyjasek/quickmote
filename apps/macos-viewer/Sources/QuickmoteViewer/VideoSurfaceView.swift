import AppKit
import CoreGraphics
import Dispatch
import QuartzCore
import QuickmoteViewerCore
import SwiftUI

/// Layer-backed `NSView` that renders zero-copy `IOSurface` or `CGImage` frames directly via
/// `CALayer.contents` with aspect-fit scaling, zero SwiftUI image-copy overhead, and optional M3
/// pointer, mouse-button, and scroll capture mapped through `VideoCoordinateMapper`.
final class VideoLayerNSView: NSView {
    private var lastCommittedSequence: UInt64 = 0
    private var lastFrameResolution: (width: UInt32, height: UInt32)?
    private var presentedFrame: PresentedFrameContents?
    private var trackingArea: NSTrackingArea?
    private var pointerInsideVideoRect: Bool = false
    private var isLocalCursorHidden: Bool = false

    var inputEnabled: Bool = false
    var hideLocalCursor: Bool = false {
        didSet {
            updateLocalCursorVisibility()
        }
    }
    var videoResolution: (width: UInt32, height: UInt32)?
    var onPointerMove: ((UInt16, UInt16) -> Void)?
    var onMouseButton: ((InputMouseButton, InputButtonState, UInt16, UInt16) -> Void)?
    var onMouseScroll: ((Int32, Int32) -> Void)?

    override var acceptsFirstResponder: Bool { true }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        configureLayer()
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        configureLayer()
    }

    private func configureLayer() {
        wantsLayer = true
        let targetLayer = CALayer()
        targetLayer.contentsGravity = .resizeAspect
        targetLayer.backgroundColor = NSColor.black.cgColor
        targetLayer.magnificationFilter = .linear
        targetLayer.minificationFilter = .linear
        targetLayer.drawsAsynchronously = true
        self.layer = targetLayer
    }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        super.viewWillMove(toWindow: newWindow)
        NotificationCenter.default.removeObserver(
            self,
            name: NSWindow.didResignKeyNotification,
            object: nil
        )
        NotificationCenter.default.removeObserver(
            self,
            name: NSWindow.willCloseNotification,
            object: nil
        )
        if newWindow == nil {
            pointerInsideVideoRect = false
            updateLocalCursorVisibility()
        }
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        window?.acceptsMouseMovedEvents = true
        guard let window else {
            pointerInsideVideoRect = false
            updateLocalCursorVisibility()
            return
        }
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleWindowInactiveOrClose),
            name: NSWindow.didResignKeyNotification,
            object: window
        )
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleWindowInactiveOrClose),
            name: NSWindow.willCloseNotification,
            object: window
        )
        updateLocalCursorVisibility()
    }

    @objc private func handleWindowInactiveOrClose() {
        pointerInsideVideoRect = false
        updateLocalCursorVisibility()
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let existing = trackingArea {
            removeTrackingArea(existing)
        }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseMoved, .mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        trackingArea = area
    }

    private func updateLocalCursorVisibility() {
        let shouldHide = hideLocalCursor
            && inputEnabled
            && pointerInsideVideoRect
            && (window?.isKeyWindow ?? false)
        if shouldHide != isLocalCursorHidden {
            if shouldHide {
                NSCursor.hide()
            } else {
                NSCursor.unhide()
            }
            isLocalCursorHidden = shouldHide
        }
    }

    private func updatePointerInsideState(for event: NSEvent) {
        guard let resolution = effectiveVideoResolution else {
            pointerInsideVideoRect = false
            updateLocalCursorVisibility()
            return
        }
        let localPoint = convert(event.locationInWindow, from: nil)
        let videoRect = VideoCoordinateMapper.renderedVideoRect(
            in: bounds.size,
            videoWidth: resolution.width,
            videoHeight: resolution.height
        )
        pointerInsideVideoRect = videoRect.contains(localPoint)
        updateLocalCursorVisibility()
    }

    override func mouseEntered(with event: NSEvent) {
        updatePointerInsideState(for: event)
        super.mouseEntered(with: event)
    }

    override func mouseExited(with event: NSEvent) {
        pointerInsideVideoRect = false
        updateLocalCursorVisibility()
        super.mouseExited(with: event)
    }

    func present(frame: PresentedFrameContents?, sequence: UInt64, onRenderCommit: (UInt64) -> Void) {
        if let frame {
            lastFrameResolution = (frame.width, frame.height)
        } else {
            lastFrameResolution = nil
        }

        guard let frame, sequence != lastCommittedSequence else {
            if frame == nil {
                presentedFrame = nil
                CATransaction.begin()
                CATransaction.setDisableActions(true)
                layer?.contents = nil
                CATransaction.commit()
            }
            return
        }

        lastCommittedSequence = sequence

        let startNs = DispatchTime.now().uptimeNanoseconds
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        layer?.contents = frame.contents
        CATransaction.commit()
        let elapsedNs = DispatchTime.now().uptimeNanoseconds &- startNs

        presentedFrame = frame

        let durationUs = max(1, elapsedNs / 1_000)
        onRenderCommit(durationUs)
    }

    // MARK: - Pointer, Mouse Button, and Scroll Capture

    override func mouseMoved(with event: NSEvent) {
        updatePointerInsideState(for: event)
        guard inputEnabled else {
            super.mouseMoved(with: event)
            return
        }
        if let coords = mappedNormalizedPoint(for: event) {
            onPointerMove?(coords.xNorm, coords.yNorm)
        }
    }

    override func mouseDragged(with event: NSEvent) {
        updatePointerInsideState(for: event)
        guard inputEnabled else {
            super.mouseDragged(with: event)
            return
        }
        if let coords = mappedNormalizedPoint(for: event) {
            onPointerMove?(coords.xNorm, coords.yNorm)
        }
    }

    override func rightMouseDragged(with event: NSEvent) {
        guard inputEnabled else {
            super.rightMouseDragged(with: event)
            return
        }
        if let coords = mappedNormalizedPoint(for: event) {
            onPointerMove?(coords.xNorm, coords.yNorm)
        }
    }

    override func otherMouseDragged(with event: NSEvent) {
        guard inputEnabled else {
            super.otherMouseDragged(with: event)
            return
        }
        if let coords = mappedNormalizedPoint(for: event) {
            onPointerMove?(coords.xNorm, coords.yNorm)
        }
    }

    override func mouseDown(with event: NSEvent) {
        guard inputEnabled else {
            super.mouseDown(with: event)
            return
        }
        window?.makeFirstResponder(self)
        if let coords = mappedNormalizedPoint(for: event) {
            onMouseButton?(.left, .pressed, coords.xNorm, coords.yNorm)
        }
    }

    override func mouseUp(with event: NSEvent) {
        guard inputEnabled else {
            super.mouseUp(with: event)
            return
        }
        if let coords = mappedNormalizedPoint(for: event) {
            onMouseButton?(.left, .released, coords.xNorm, coords.yNorm)
        }
    }

    override func rightMouseDown(with event: NSEvent) {
        guard inputEnabled else {
            super.rightMouseDown(with: event)
            return
        }
        window?.makeFirstResponder(self)
        if let coords = mappedNormalizedPoint(for: event) {
            onMouseButton?(.right, .pressed, coords.xNorm, coords.yNorm)
        }
    }

    override func rightMouseUp(with event: NSEvent) {
        guard inputEnabled else {
            super.rightMouseUp(with: event)
            return
        }
        if let coords = mappedNormalizedPoint(for: event) {
            onMouseButton?(.right, .released, coords.xNorm, coords.yNorm)
        }
    }

    override func otherMouseDown(with event: NSEvent) {
        guard inputEnabled else {
            super.otherMouseDown(with: event)
            return
        }
        window?.makeFirstResponder(self)
        if let button = mappedOtherMouseButton(event.buttonNumber),
           let coords = mappedNormalizedPoint(for: event)
        {
            onMouseButton?(button, .pressed, coords.xNorm, coords.yNorm)
        }
    }

    override func otherMouseUp(with event: NSEvent) {
        guard inputEnabled else {
            super.otherMouseUp(with: event)
            return
        }
        if let button = mappedOtherMouseButton(event.buttonNumber),
           let coords = mappedNormalizedPoint(for: event)
        {
            onMouseButton?(button, .released, coords.xNorm, coords.yNorm)
        }
    }

    override func scrollWheel(with event: NSEvent) {
        guard inputEnabled else {
            super.scrollWheel(with: event)
            return
        }
        let (dx120, dy120) = VideoCoordinateMapper.scaleScrollDeltaTo120(
            deltaX: event.scrollingDeltaX,
            deltaY: event.scrollingDeltaY,
            hasPreciseDeltas: event.hasPreciseScrollingDeltas
        )
        if dx120 != 0 || dy120 != 0 {
            onMouseScroll?(dx120, dy120)
        }
    }

    private var effectiveVideoResolution: (width: UInt32, height: UInt32)? {
        videoResolution ?? lastFrameResolution
    }

    private func mappedNormalizedPoint(for event: NSEvent) -> (xNorm: UInt16, yNorm: UInt16)? {
        guard let resolution = effectiveVideoResolution else { return nil }
        let localPoint = convert(event.locationInWindow, from: nil)
        return VideoCoordinateMapper.mapToNormalized(
            point: localPoint,
            in: bounds.size,
            videoWidth: resolution.width,
            videoHeight: resolution.height
        )
    }

    private func mappedOtherMouseButton(_ buttonNumber: Int) -> InputMouseButton? {
        switch buttonNumber {
        case 2:
            return .middle
        case 3:
            return .back
        case 4:
            return .forward
        default:
            return nil
        }
    }
}

/// SwiftUI bridge for `VideoLayerNSView`.
struct VideoSurfaceView: NSViewRepresentable {
    let frameContents: PresentedFrameContents?
    let sequence: UInt64
    let inputEnabled: Bool
    let hideLocalCursor: Bool
    let videoResolution: (width: UInt32, height: UInt32)?
    let onRenderCommit: (UInt64) -> Void
    let onPointerMove: ((UInt16, UInt16) -> Void)?
    let onMouseButton: ((InputMouseButton, InputButtonState, UInt16, UInt16) -> Void)?
    let onMouseScroll: ((Int32, Int32) -> Void)?

    init(
        frameContents: PresentedFrameContents?,
        sequence: UInt64,
        inputEnabled: Bool = false,
        hideLocalCursor: Bool = false,
        videoResolution: (width: UInt32, height: UInt32)? = nil,
        onRenderCommit: @escaping (UInt64) -> Void,
        onPointerMove: ((UInt16, UInt16) -> Void)? = nil,
        onMouseButton: ((InputMouseButton, InputButtonState, UInt16, UInt16) -> Void)? = nil,
        onMouseScroll: ((Int32, Int32) -> Void)? = nil
    ) {
        self.frameContents = frameContents
        self.sequence = sequence
        self.inputEnabled = inputEnabled
        self.hideLocalCursor = hideLocalCursor
        self.videoResolution = videoResolution
        self.onRenderCommit = onRenderCommit
        self.onPointerMove = onPointerMove
        self.onMouseButton = onMouseButton
        self.onMouseScroll = onMouseScroll
    }

    func makeNSView(context: Context) -> VideoLayerNSView {
        let view = VideoLayerNSView(frame: .zero)
        applyInputConfiguration(to: view)
        return view
    }

    func updateNSView(_ nsView: VideoLayerNSView, context: Context) {
        applyInputConfiguration(to: nsView)
        nsView.present(frame: frameContents, sequence: sequence, onRenderCommit: onRenderCommit)
    }

    private func applyInputConfiguration(to view: VideoLayerNSView) {
        view.inputEnabled = inputEnabled
        view.hideLocalCursor = hideLocalCursor
        view.videoResolution = videoResolution
        view.onPointerMove = onPointerMove
        view.onMouseButton = onMouseButton
        view.onMouseScroll = onMouseScroll
    }
}

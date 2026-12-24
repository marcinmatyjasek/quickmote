import AppKit
import CoreGraphics
import Dispatch
import QuartzCore
import QuickmoteViewerCore
import SwiftUI

/// Per-window main-actor mapper assigning stable integer IDs to `NSTouch.identity` objects across
/// both `VideoLayerNSView` (`NSTouch` responder callbacks) and `GestureEventTapCoordinator`
/// (`NSEvent(cgEvent:)`). Keeping one instance per window guarantees closing or defocusing one
/// remote window never resets active touches in sibling windows.
@MainActor
final class TrackpadTouchIdentityMapper {
    private var table = NSMapTable<AnyObject, NSNumber>(
        keyOptions: .strongMemory,
        valueOptions: .strongMemory
    )
    private var nextId: Int = 1

    init() {}

    func assignId(forIdentity identity: AnyObject) -> Int {
        if let existing = table.object(forKey: identity) {
            return existing.intValue
        }
        let assigned = nextId
        nextId &+= 1
        if nextId == 0 {
            nextId = 1
        }
        table.setObject(NSNumber(value: assigned), forKey: identity)
        return assigned
    }

    func existingId(forIdentity identity: AnyObject) -> Int? {
        table.object(forKey: identity)?.intValue
    }

    func mapIndirectTouches(_ touches: [NSTouch]) -> [RawTrackpadTouch] {
        let indirect = touches
            .filter { $0.type == .indirect }
            .sorted { lhs, rhs in
                if lhs.normalizedPosition.x != rhs.normalizedPosition.x {
                    return lhs.normalizedPosition.x < rhs.normalizedPosition.x
                }
                return lhs.normalizedPosition.y < rhs.normalizedPosition.y
            }

        if indirect.isEmpty {
            table.removeAllObjects()
            return []
        }

        let nextTable = NSMapTable<AnyObject, NSNumber>(
            keyOptions: .strongMemory,
            valueOptions: .strongMemory
        )
        var samples: [RawTrackpadTouch] = []
        samples.reserveCapacity(indirect.count)

        for touch in indirect {
            let key: AnyObject = touch.identity as AnyObject
            let id: Int
            if let existing = table.object(forKey: key) {
                id = existing.intValue
            } else if let alreadyAssigned = nextTable.object(forKey: key) {
                id = alreadyAssigned.intValue
            } else {
                id = nextId
                nextId &+= 1
                if nextId == 0 {
                    nextId = 1
                }
            }
            nextTable.setObject(NSNumber(value: id), forKey: key)
            let position = touch.normalizedPosition
            samples.append(
                RawTrackpadTouch(
                    id: id,
                    normalizedX: Double(position.x),
                    normalizedY: Double(position.y)
                )
            )
        }

        table = nextTable
        return samples
    }

    func reset() {
        table.removeAllObjects()
    }
}

/// Layer-backed `NSView` that renders zero-copy `IOSurface` or `CGImage` frames directly via
/// `CALayer.contents` with aspect-fit scaling, zero SwiftUI image-copy overhead, and optional M3
/// pointer, mouse-button, scroll, and native indirect trackpad touch capture.
final class VideoLayerNSView: NSView {
    private var lastCommittedSequence: UInt64?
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
    var onTouchpadTouches: (([RawTrackpadTouch]) -> Void)?
    var touchIdentityMapper: TrackpadTouchIdentityMapper = TrackpadTouchIdentityMapper()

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
        allowedTouchTypes = [.indirect]
        wantsRestingTouches = false
        let targetLayer = CALayer()
        targetLayer.contentsGravity = .resizeAspect
        targetLayer.backgroundColor = NSColor.black.cgColor
        targetLayer.magnificationFilter = .linear
        targetLayer.minificationFilter = .trilinear
        targetLayer.contentsScale = window?.backingScaleFactor
            ?? NSScreen.main?.backingScaleFactor
            ?? 2.0
        targetLayer.drawsAsynchronously = true
        self.layer = targetLayer
    }

    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        if let scale = window?.backingScaleFactor, scale > 0 {
            layer?.contentsScale = scale
        }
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
        if window.backingScaleFactor > 0 {
            layer?.contentsScale = window.backingScaleFactor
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

        guard let frame, lastCommittedSequence != sequence else {
            if frame == nil {
                lastCommittedSequence = nil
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

    // MARK: - Indirect Trackpad Multitouch Capture

    override func touchesBegan(with event: NSEvent) {
        guard inputEnabled, window?.isKeyWindow == true else {
            super.touchesBegan(with: event)
            return
        }
        forwardIndirectTouches(from: event)
    }

    override func touchesMoved(with event: NSEvent) {
        guard inputEnabled, window?.isKeyWindow == true else {
            super.touchesMoved(with: event)
            return
        }
        forwardIndirectTouches(from: event)
    }

    override func touchesEnded(with event: NSEvent) {
        guard inputEnabled, window?.isKeyWindow == true else {
            super.touchesEnded(with: event)
            return
        }
        forwardIndirectTouches(from: event)
    }

    override func touchesCancelled(with event: NSEvent) {
        guard inputEnabled, window?.isKeyWindow == true else {
            super.touchesCancelled(with: event)
            return
        }
        touchIdentityMapper.reset()
        onTouchpadTouches?([])
    }

    private func forwardIndirectTouches(from event: NSEvent) {
        let touching = event.touches(matching: .touching, in: self)
        let samples = touchIdentityMapper.mapIndirectTouches(Array(touching))
        onTouchpadTouches?(samples)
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
///
/// Video frames are presented directly onto the attached `VideoLayerNSView` via Core Animation
/// (`CALayer.contents`), avoiding SwiftUI view-tree diffing during steady-state 60/120 FPS streaming.
struct VideoSurfaceView: NSViewRepresentable {
    let inputEnabled: Bool
    let hideLocalCursor: Bool
    let videoResolution: (width: UInt32, height: UInt32)?
    let onAttachView: (VideoLayerNSView) -> Void
    let onPointerMove: ((UInt16, UInt16) -> Void)?
    let onMouseButton: ((InputMouseButton, InputButtonState, UInt16, UInt16) -> Void)?
    let onMouseScroll: ((Int32, Int32) -> Void)?
    let onTouchpadTouches: (([RawTrackpadTouch]) -> Void)?
    let touchIdentityMapper: TrackpadTouchIdentityMapper?

    init(
        inputEnabled: Bool = false,
        hideLocalCursor: Bool = false,
        videoResolution: (width: UInt32, height: UInt32)? = nil,
        touchIdentityMapper: TrackpadTouchIdentityMapper? = nil,
        onAttachView: @escaping (VideoLayerNSView) -> Void,
        onPointerMove: ((UInt16, UInt16) -> Void)? = nil,
        onMouseButton: ((InputMouseButton, InputButtonState, UInt16, UInt16) -> Void)? = nil,
        onMouseScroll: ((Int32, Int32) -> Void)? = nil,
        onTouchpadTouches: (([RawTrackpadTouch]) -> Void)? = nil
    ) {
        self.inputEnabled = inputEnabled
        self.hideLocalCursor = hideLocalCursor
        self.videoResolution = videoResolution
        self.touchIdentityMapper = touchIdentityMapper
        self.onAttachView = onAttachView
        self.onPointerMove = onPointerMove
        self.onMouseButton = onMouseButton
        self.onMouseScroll = onMouseScroll
        self.onTouchpadTouches = onTouchpadTouches
    }

    func makeNSView(context: Context) -> VideoLayerNSView {
        let view = VideoLayerNSView(frame: .zero)
        applyInputConfiguration(to: view)
        onAttachView(view)
        return view
    }

    func updateNSView(_ nsView: VideoLayerNSView, context: Context) {
        applyInputConfiguration(to: nsView)
    }

    private func applyInputConfiguration(to view: VideoLayerNSView) {
        view.inputEnabled = inputEnabled
        view.hideLocalCursor = hideLocalCursor
        view.videoResolution = videoResolution
        if let touchIdentityMapper {
            view.touchIdentityMapper = touchIdentityMapper
        }
        view.onPointerMove = onPointerMove
        view.onMouseButton = onMouseButton
        view.onMouseScroll = onMouseScroll
        view.onTouchpadTouches = onTouchpadTouches
    }
}

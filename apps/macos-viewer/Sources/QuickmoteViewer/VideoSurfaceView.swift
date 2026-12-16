import AppKit
import CoreGraphics
import Dispatch
import QuartzCore
import SwiftUI

/// Layer-backed `NSView` that renders `CGImage` frames directly via `CALayer.contents`
/// with aspect-fit scaling and zero SwiftUI image-copy overhead.
final class VideoLayerNSView: NSView {
    private var lastCommittedSequence: UInt64 = 0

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

    func present(image: CGImage?, sequence: UInt64, onRenderCommit: (UInt64) -> Void) {
        guard let image, sequence != lastCommittedSequence else {
            if image == nil {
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
        layer?.contents = image
        CATransaction.commit()
        let elapsedNs = DispatchTime.now().uptimeNanoseconds &- startNs

        let durationUs = max(1, elapsedNs / 1_000)
        onRenderCommit(durationUs)
    }
}

/// SwiftUI bridge for `VideoLayerNSView`.
struct VideoSurfaceView: NSViewRepresentable {
    let image: CGImage?
    let sequence: UInt64
    let onRenderCommit: (UInt64) -> Void

    func makeNSView(context: Context) -> VideoLayerNSView {
        VideoLayerNSView(frame: .zero)
    }

    func updateNSView(_ nsView: VideoLayerNSView, context: Context) {
        nsView.present(image: image, sequence: sequence, onRenderCommit: onRenderCommit)
    }
}

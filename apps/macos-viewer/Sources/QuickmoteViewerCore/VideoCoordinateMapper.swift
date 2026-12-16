import CoreGraphics
import Foundation

/// Pure coordinate mapper converting AppKit bottom-left view coordinates into
/// top-left normalized remote desktop coordinates (`0...65535`) matching
/// `CALayerContentsGravity.resizeAspect`, plus scroll-delta scaling to 1/120th units.
public enum VideoCoordinateMapper {
    /// Multiplier converting discrete mouse-wheel line/notch deltas into 1/120th wheel clicks.
    public static let discreteScrollScale: Double = 120.0

    /// Multiplier converting precise trackpad point deltas into 1/120th wheel clicks
    /// (15 points = 120 units = 1 discrete wheel click).
    public static let preciseScrollScale: Double = 8.0

    /// Computes the aspect-fit rectangle occupied by a video frame inside `viewSize`,
    /// matching `CALayerContentsGravity.resizeAspect`.
    ///
    /// Returns `.zero` if either `viewSize` or the video dimensions are zero/non-positive or non-finite.
    public static func renderedVideoRect(
        in viewSize: CGSize,
        videoWidth: UInt32,
        videoHeight: UInt32
    ) -> CGRect {
        guard viewSize.width > 0,
              viewSize.height > 0,
              viewSize.width.isFinite,
              viewSize.height.isFinite,
              videoWidth > 0,
              videoHeight > 0
        else {
            return .zero
        }

        let vw = Double(videoWidth)
        let vh = Double(videoHeight)
        let scale = min(Double(viewSize.width) / vw, Double(viewSize.height) / vh)
        let renderedWidth = vw * scale
        let renderedHeight = vh * scale
        let originX = (Double(viewSize.width) - renderedWidth) * 0.5
        let originY = (Double(viewSize.height) - renderedHeight) * 0.5

        return CGRect(x: originX, y: originY, width: renderedWidth, height: renderedHeight)
    }

    /// Maps an AppKit bottom-left `NSPoint` (`CGPoint`) in `viewSize` into top-left
    /// normalized remote coordinates `(xNorm, yNorm)` in `0...65535`.
    ///
    /// Points outside the rendered video rect (e.g. inside pillarbox or letterbox bars)
    /// are cleanly clamped to the edges of the video rect (`0` or `65535`).
    /// Returns `nil` when `viewSize` or video dimensions are zero/invalid.
    public static func mapToNormalized(
        point: NSPoint,
        in viewSize: CGSize,
        videoWidth: UInt32,
        videoHeight: UInt32
    ) -> (xNorm: UInt16, yNorm: UInt16)? {
        guard point.x.isFinite, point.y.isFinite else {
            return nil
        }

        let rect = renderedVideoRect(
            in: viewSize,
            videoWidth: videoWidth,
            videoHeight: videoHeight
        )
        guard rect.width > 0, rect.height > 0 else {
            return nil
        }

        let rawX = (Double(point.x) - Double(rect.minX)) / Double(rect.width)
        // Flip vertical axis from AppKit bottom-left origin to remote top-left origin.
        let rawY = (Double(rect.maxY) - Double(point.y)) / Double(rect.height)

        let clampedX = min(max(rawX, 0.0), 1.0)
        let clampedY = min(max(rawY, 0.0), 1.0)

        let xNorm = UInt16((clampedX * 65_535.0).rounded())
        let yNorm = UInt16((clampedY * 65_535.0).rounded())
        return (xNorm: xNorm, yNorm: yNorm)
    }

    /// Converts macOS scroll deltas into signed 1/120th wheel-click units (`dx_120`, `dy_120`).
    ///
    /// - Parameters:
    ///   - deltaX: Horizontal scroll delta (`NSEvent.scrollingDeltaX`).
    ///   - deltaY: Vertical scroll delta (`NSEvent.scrollingDeltaY`).
    ///   - hasPreciseDeltas: `true` for smooth trackpad/pixel deltas, `false` for discrete mouse wheels.
    public static func scaleScrollDeltaTo120(
        deltaX: Double,
        deltaY: Double,
        hasPreciseDeltas: Bool
    ) -> (dx120: Int32, dy120: Int32) {
        let factor = hasPreciseDeltas ? preciseScrollScale : discreteScrollScale
        return (
            dx120: scaleSingleAxis(deltaX, factor: factor),
            dy120: scaleSingleAxis(deltaY, factor: factor)
        )
    }

    private static func scaleSingleAxis(_ delta: Double, factor: Double) -> Int32 {
        guard delta.isFinite, delta != 0.0 else {
            return 0
        }
        let scaled = (delta * factor).rounded()
        if scaled >= Double(Int32.max) {
            return Int32.max
        }
        if scaled <= Double(Int32.min) {
            return Int32.min
        }
        return Int32(scaled)
    }
}

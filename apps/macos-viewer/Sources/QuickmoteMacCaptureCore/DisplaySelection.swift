import Foundation

/// Platform-independent snapshot of a macOS display available to ScreenCaptureKit.
public struct DisplayDescriptor: Equatable, Sendable {
    public let displayId: UInt32
    public let width: Int
    public let height: Int
    public let scaleFactor: Double
    public let isPrimary: Bool

    public init(
        displayId: UInt32,
        width: Int,
        height: Int,
        scaleFactor: Double,
        isPrimary: Bool
    ) {
        self.displayId = displayId
        self.width = width
        self.height = height
        self.scaleFactor = scaleFactor
        self.isPrimary = isPrimary
    }
}

/// Resolved target display and validated output frame geometry.
public struct SelectedDisplayPlan: Equatable, Sendable {
    public let display: DisplayDescriptor
    public let outputWidth: UInt32
    public let outputHeight: UInt32
    public let pixelFormat: MacCapturePixelFormat
    public let displayCount: Int

    public init(
        display: DisplayDescriptor,
        outputWidth: UInt32,
        outputHeight: UInt32,
        pixelFormat: MacCapturePixelFormat,
        displayCount: Int
    ) {
        self.display = display
        self.outputWidth = outputWidth
        self.outputHeight = outputHeight
        self.pixelFormat = pixelFormat
        self.displayCount = displayCount
    }
}

/// Errors returned when selecting a display and computing capture output geometry.
public enum DisplaySelectionError: Error, Equatable, CustomStringConvertible {
    case noDisplay
    case displayNotFound(UInt32)
    case invalidDimensions(width: Int, height: Int)

    public var description: String {
        switch self {
        case .noDisplay:
            return "no active macOS display available for capture"
        case .displayNotFound(let id):
            return "requested display_id \(id) was not found"
        case .invalidDimensions(let width, let height):
            return "invalid output dimensions \(width)x\(height)"
        }
    }
}

/// Deterministic display picker and output-dimension normalizer.
public enum DisplaySelection {
    /// Selects a display from `displays` and computes output dimensions compatible with `pixelFormat`.
    public static func select(
        displays: [DisplayDescriptor],
        requestedDisplayId: UInt32?,
        requestedWidth: UInt32,
        requestedHeight: UInt32,
        pixelFormat: MacCapturePixelFormat,
        scalePercent: UInt32 = 100
    ) throws -> SelectedDisplayPlan {
        guard !displays.isEmpty else {
            throw DisplaySelectionError.noDisplay
        }

        let target: DisplayDescriptor
        if let requestedDisplayId {
            guard let matched = displays.first(where: { $0.displayId == requestedDisplayId }) else {
                throw DisplaySelectionError.displayNotFound(requestedDisplayId)
            }
            target = matched
        } else {
            target = displays.first(where: { $0.isPrimary }) ?? displays[0]
        }

        let clampedPercent = max(50, min(100, scalePercent))
        let scaleFactorFromPercent = Double(clampedPercent) / 100.0

        let rawWidthDouble: Double
        let rawHeightDouble: Double
        if requestedWidth == 0 && requestedHeight == 0 {
            rawWidthDouble = Double(target.width) * scaleFactorFromPercent
            rawHeightDouble = Double(target.height) * scaleFactorFromPercent
        } else if requestedWidth > 0 && requestedHeight > 0 && target.width > 0 && target.height > 0 {
            // Preserve the display's native aspect ratio inside the requested bounds (without
            // upscaling above native) and apply `scalePercent` to the display's actual native
            // resolution so ScreenCaptureKit (`scalesToFit = true`) never bakes black bars into
            // the frame and normalized mouse coordinates remain 1:1 aligned.
            let boundScale = min(
                Double(requestedWidth) / Double(target.width),
                Double(requestedHeight) / Double(target.height)
            )
            let scale = min(scaleFactorFromPercent, min(1.0, boundScale))
            rawWidthDouble = Double(target.width) * scale
            rawHeightDouble = Double(target.height) * scale
        } else if requestedWidth > 0 && target.width > 0 && target.height > 0 {
            let scale = min(scaleFactorFromPercent, min(1.0, Double(requestedWidth) / Double(target.width)))
            rawWidthDouble = Double(target.width) * scale
            rawHeightDouble = Double(target.height) * scale
        } else if requestedHeight > 0 && target.width > 0 && target.height > 0 {
            let scale = min(scaleFactorFromPercent, min(1.0, Double(requestedHeight) / Double(target.height)))
            rawWidthDouble = Double(target.width) * scale
            rawHeightDouble = Double(target.height) * scale
        } else {
            rawWidthDouble = Double(requestedWidth == 0 ? target.width : Int(requestedWidth)) * scaleFactorFromPercent
            rawHeightDouble = Double(requestedHeight == 0 ? target.height : Int(requestedHeight)) * scaleFactorFromPercent
        }

        var rawWidth = Int(rawWidthDouble.rounded())
        var rawHeight = Int(rawHeightDouble.rounded())

        if pixelFormat == .nv12 {
            rawWidth &= ~1
            rawHeight &= ~1
        }

        let minDim = pixelFormat == .nv12 ? 2 : 1
        guard rawWidth >= minDim, rawHeight >= minDim,
              rawWidth <= Int(UInt32.max), rawHeight <= Int(UInt32.max)
        else {
            throw DisplaySelectionError.invalidDimensions(width: rawWidth, height: rawHeight)
        }

        return SelectedDisplayPlan(
            display: target,
            outputWidth: UInt32(rawWidth),
            outputHeight: UInt32(rawHeight),
            pixelFormat: pixelFormat,
            displayCount: displays.count
        )
    }
}

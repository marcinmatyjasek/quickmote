import CoreGraphics
import Foundation
import XCTest
@testable import QuickmoteViewerCore

final class VideoCoordinateMapperTests: XCTestCase {
    func testExact16By9FitAndYFlipCorners() {
        let viewSize = CGSize(width: 1280, height: 720)
        let rect = VideoCoordinateMapper.renderedVideoRect(
            in: viewSize,
            videoWidth: 1920,
            videoHeight: 1080
        )

        XCTAssertEqual(rect.origin.x, 0, accuracy: 0.001)
        XCTAssertEqual(rect.origin.y, 0, accuracy: 0.001)
        XCTAssertEqual(rect.width, 1280, accuracy: 0.001)
        XCTAssertEqual(rect.height, 720, accuracy: 0.001)

        // AppKit top-left (x=0, y=720) -> remote (0, 0)
        let topLeft = VideoCoordinateMapper.mapToNormalized(
            point: NSPoint(x: 0, y: 720),
            in: viewSize,
            videoWidth: 1920,
            videoHeight: 1080
        )
        XCTAssertEqual(topLeft?.xNorm, 0)
        XCTAssertEqual(topLeft?.yNorm, 0)

        // AppKit bottom-left (x=0, y=0) -> remote (0, 65535)
        let bottomLeft = VideoCoordinateMapper.mapToNormalized(
            point: NSPoint(x: 0, y: 0),
            in: viewSize,
            videoWidth: 1920,
            videoHeight: 1080
        )
        XCTAssertEqual(bottomLeft?.xNorm, 0)
        XCTAssertEqual(bottomLeft?.yNorm, 65_535)

        // AppKit top-right (x=1280, y=720) -> remote (65535, 0)
        let topRight = VideoCoordinateMapper.mapToNormalized(
            point: NSPoint(x: 1280, y: 720),
            in: viewSize,
            videoWidth: 1920,
            videoHeight: 1080
        )
        XCTAssertEqual(topRight?.xNorm, 65_535)
        XCTAssertEqual(topRight?.yNorm, 0)

        // AppKit bottom-right (x=1280, y=0) -> remote (65535, 65535)
        let bottomRight = VideoCoordinateMapper.mapToNormalized(
            point: NSPoint(x: 1280, y: 0),
            in: viewSize,
            videoWidth: 1920,
            videoHeight: 1080
        )
        XCTAssertEqual(bottomRight?.xNorm, 65_535)
        XCTAssertEqual(bottomRight?.yNorm, 65_535)

        // Center (640, 360) -> remote (32768, 32768)
        let center = VideoCoordinateMapper.mapToNormalized(
            point: NSPoint(x: 640, y: 360),
            in: viewSize,
            videoWidth: 1920,
            videoHeight: 1080
        )
        XCTAssertEqual(center?.xNorm, 32_768)
        XCTAssertEqual(center?.yNorm, 32_768)
    }

    func testPillarboxRectAndHorizontalEdgeClamping() {
        // 4:3 video inside 16:9 wide window -> pillarbox bars on left & right.
        let viewSize = CGSize(width: 1600, height: 900)
        let rect = VideoCoordinateMapper.renderedVideoRect(
            in: viewSize,
            videoWidth: 1200,
            videoHeight: 900
        )
        XCTAssertEqual(rect.origin.x, 200, accuracy: 0.001)
        XCTAssertEqual(rect.origin.y, 0, accuracy: 0.001)
        XCTAssertEqual(rect.width, 1200, accuracy: 0.001)
        XCTAssertEqual(rect.height, 900, accuracy: 0.001)

        // Point inside left black bar clamps cleanly to xNorm = 0.
        let leftBar = VideoCoordinateMapper.mapToNormalized(
            point: NSPoint(x: 50, y: 450),
            in: viewSize,
            videoWidth: 1200,
            videoHeight: 900
        )
        XCTAssertEqual(leftBar?.xNorm, 0)
        XCTAssertEqual(leftBar?.yNorm, 32_768)

        // Point inside right black bar clamps cleanly to xNorm = 65535.
        let rightBar = VideoCoordinateMapper.mapToNormalized(
            point: NSPoint(x: 1550, y: 900),
            in: viewSize,
            videoWidth: 1200,
            videoHeight: 900
        )
        XCTAssertEqual(rightBar?.xNorm, 65_535)
        XCTAssertEqual(rightBar?.yNorm, 0)

        // Quarter across the video rect (x = 200 + 300 = 500) -> ~25%
        let quarterX = VideoCoordinateMapper.mapToNormalized(
            point: NSPoint(x: 500, y: 675),
            in: viewSize,
            videoWidth: 1200,
            videoHeight: 900
        )
        XCTAssertEqual(quarterX?.xNorm, 16_384)
        XCTAssertEqual(quarterX?.yNorm, 16_384)
    }

    func testLetterboxRectAndVerticalEdgeClamping() {
        // 16:9 video inside tall window -> letterbox bars on top & bottom.
        let viewSize = CGSize(width: 1280, height: 1000)
        let rect = VideoCoordinateMapper.renderedVideoRect(
            in: viewSize,
            videoWidth: 1920,
            videoHeight: 1080
        )
        // Video height = 720, vertical margin = (1000 - 720) / 2 = 140
        XCTAssertEqual(rect.origin.x, 0, accuracy: 0.001)
        XCTAssertEqual(rect.origin.y, 140, accuracy: 0.001)
        XCTAssertEqual(rect.width, 1280, accuracy: 0.001)
        XCTAssertEqual(rect.height, 720, accuracy: 0.001)

        // Point inside top black bar (y > 860) clamps cleanly to yNorm = 0.
        let topBar = VideoCoordinateMapper.mapToNormalized(
            point: NSPoint(x: 640, y: 950),
            in: viewSize,
            videoWidth: 1920,
            videoHeight: 1080
        )
        XCTAssertEqual(topBar?.xNorm, 32_768)
        XCTAssertEqual(topBar?.yNorm, 0)

        // Point inside bottom black bar (y < 140) clamps cleanly to yNorm = 65535.
        let bottomBar = VideoCoordinateMapper.mapToNormalized(
            point: NSPoint(x: 640, y: 20),
            in: viewSize,
            videoWidth: 1920,
            videoHeight: 1080
        )
        XCTAssertEqual(bottomBar?.xNorm, 32_768)
        XCTAssertEqual(bottomBar?.yNorm, 65_535)
    }

    func testZeroAndInvalidSizesReturnZeroRectAndNilMapping() {
        XCTAssertEqual(
            VideoCoordinateMapper.renderedVideoRect(
                in: CGSize(width: 0, height: 720),
                videoWidth: 1920,
                videoHeight: 1080
            ),
            .zero
        )
        XCTAssertEqual(
            VideoCoordinateMapper.renderedVideoRect(
                in: CGSize(width: 1280, height: 720),
                videoWidth: 0,
                videoHeight: 1080
            ),
            .zero
        )

        XCTAssertNil(
            VideoCoordinateMapper.mapToNormalized(
                point: NSPoint(x: 10, y: 10),
                in: CGSize(width: 0, height: 720),
                videoWidth: 1920,
                videoHeight: 1080
            )
        )
        XCTAssertNil(
            VideoCoordinateMapper.mapToNormalized(
                point: NSPoint(x: 10, y: 10),
                in: CGSize(width: 1280, height: 0),
                videoWidth: 1920,
                videoHeight: 1080
            )
        )
        XCTAssertNil(
            VideoCoordinateMapper.mapToNormalized(
                point: NSPoint(x: 10, y: 10),
                in: CGSize(width: 1280, height: 720),
                videoWidth: 1920,
                videoHeight: 0
            )
        )
        XCTAssertNil(
            VideoCoordinateMapper.mapToNormalized(
                point: NSPoint(x: CGFloat.nan, y: 10),
                in: CGSize(width: 1280, height: 720),
                videoWidth: 1920,
                videoHeight: 1080
            )
        )
    }

    func testScaleScrollDeltaTo120ForDiscreteAndPreciseDeltas() {
        // Discrete mouse wheel notches: 1 notch = 120 units
        let discreteUp = VideoCoordinateMapper.scaleScrollDeltaTo120(
            deltaX: 0.0,
            deltaY: 1.0,
            hasPreciseDeltas: false
        )
        XCTAssertEqual(discreteUp.dx120, 0)
        XCTAssertEqual(discreteUp.dy120, 120)

        let discreteDiagonal = VideoCoordinateMapper.scaleScrollDeltaTo120(
            deltaX: -2.0,
            deltaY: 3.0,
            hasPreciseDeltas: false
        )
        XCTAssertEqual(discreteDiagonal.dx120, -240)
        XCTAssertEqual(discreteDiagonal.dy120, 360)

        // Trackpad precise pixel deltas: 15 points = 120 units (scale = 8.0)
        let trackpadSmooth = VideoCoordinateMapper.scaleScrollDeltaTo120(
            deltaX: -5.0,
            deltaY: 15.0,
            hasPreciseDeltas: true
        )
        XCTAssertEqual(trackpadSmooth.dx120, -40)
        XCTAssertEqual(trackpadSmooth.dy120, 120)

        // Zero and non-finite inputs remain safe
        let safeZero = VideoCoordinateMapper.scaleScrollDeltaTo120(
            deltaX: .nan,
            deltaY: .infinity,
            hasPreciseDeltas: true
        )
        XCTAssertEqual(safeZero.dx120, 0)
        XCTAssertEqual(safeZero.dy120, 0)

        // Extreme values clamp cleanly to Int32 bounds
        let clamped = VideoCoordinateMapper.scaleScrollDeltaTo120(
            deltaX: -1e15,
            deltaY: 1e15,
            hasPreciseDeltas: false
        )
        XCTAssertEqual(clamped.dx120, Int32.min)
        XCTAssertEqual(clamped.dy120, Int32.max)
    }
}

import CoreGraphics
import Foundation
import XCTest
@testable import QuickmoteViewerCore

final class VideoFramePacketTests: XCTestCase {
    func testMakeCGImageProducesValidImageWithExpectedDimensionsAndBgraColors() throws {
        // 2x2 BGRA8888 image:
        // (0,0) = Pure Blue  -> BGRA [255, 0, 0, 255]
        // (1,0) = Pure Green -> BGRA [0, 255, 0, 255]
        // (0,1) = Pure Red   -> BGRA [0, 0, 255, 255]
        // (1,1) = White with alpha=0 (should still render opaque white via noneSkipFirst)
        let pixels: [UInt8] = [
            255, 0, 0, 255,      0, 255, 0, 255,
            0, 0, 255, 255,      255, 255, 255, 0,
        ]
        let packet = VideoFramePacket(
            sequence: 42,
            width: 2,
            height: 2,
            captureToDecodeUs: 4_500,
            bgraData: Data(pixels)
        )

        let cgImage = try XCTUnwrap(packet.makeCGImage())
        XCTAssertEqual(cgImage.width, 2)
        XCTAssertEqual(cgImage.height, 2)
        XCTAssertEqual(cgImage.bitsPerComponent, 8)
        XCTAssertEqual(cgImage.bitsPerPixel, 32)

        // Draw into a known RGBA8888 bitmap context to verify exact R,G,B channel ordering.
        var rgba = [UInt8](repeating: 0, count: 2 * 2 * 4)
        let colorSpace = CGColorSpaceCreateDeviceRGB()
        let bitmapInfo = CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue)
        let context = try XCTUnwrap(
            CGContext(
                data: &rgba,
                width: 2,
                height: 2,
                bitsPerComponent: 8,
                bytesPerRow: 2 * 4,
                space: colorSpace,
                bitmapInfo: bitmapInfo.rawValue
            )
        )
        context.draw(cgImage, in: CGRect(x: 0, y: 0, width: 2, height: 2))

        // CGContext uses bottom-left origin while CGImage rows are top-down.
        // In memory after drawing into top-down backing bytes of CGContext:
        // Row 0 of backing buffer corresponds to top row of CGImage: (0,0) blue, (1,0) green.
        // Row 1 of backing buffer corresponds to bottom row of CGImage: (0,1) red, (1,1) white.
        XCTAssertEqual(Array(rgba[0..<4]), [0, 0, 255, 255])       // Blue
        XCTAssertEqual(Array(rgba[4..<8]), [0, 255, 0, 255])       // Green
        XCTAssertEqual(Array(rgba[8..<12]), [255, 0, 0, 255])      // Red
        XCTAssertEqual(Array(rgba[12..<16]), [255, 255, 255, 255]) // White (opaque)
    }

    func testMakeCGImageReturnsNilForZeroDimensionsOrMismatchedByteCount() {
        let zeroWidth = VideoFramePacket(
            sequence: 1,
            width: 0,
            height: 2,
            captureToDecodeUs: 0,
            bgraData: Data()
        )
        XCTAssertNil(zeroWidth.makeCGImage())

        let zeroHeight = VideoFramePacket(
            sequence: 2,
            width: 2,
            height: 0,
            captureToDecodeUs: 0,
            bgraData: Data()
        )
        XCTAssertNil(zeroHeight.makeCGImage())

        let wrongLength = VideoFramePacket(
            sequence: 3,
            width: 2,
            height: 2,
            captureToDecodeUs: 0,
            bgraData: Data([1, 2, 3, 4])
        )
        XCTAssertNil(wrongLength.makeCGImage())
    }
}

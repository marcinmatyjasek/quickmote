import Foundation
import XCTest
@testable import QuickmoteMacCaptureCore

final class PixelBufferPackerTests: XCTestCase {
    func testPacksStridedBgra8StrippingRowPadding() throws {
        let width = 3
        let height = 2
        let rowBytes = width * 4
        let stride = 16 // 4 bytes of padding per row

        var strided = Data(repeating: 0xAA, count: stride * height)
        for row in 0..<height {
            for col in 0..<width {
                let offset = row * stride + col * 4
                strided[offset] = UInt8(row * 10 + col)
                strided[offset + 1] = UInt8(row * 10 + col + 1)
                strided[offset + 2] = UInt8(row * 10 + col + 2)
                strided[offset + 3] = 0xFF
            }
        }

        let packed = try PixelBufferPacker.packBgra8(
            source: strided,
            width: width,
            height: height,
            bytesPerRow: stride
        )

        XCTAssertEqual(packed.count, rowBytes * height)
        for row in 0..<height {
            for col in 0..<width {
                let offset = row * rowBytes + col * 4
                XCTAssertEqual(packed[offset], UInt8(row * 10 + col))
                XCTAssertEqual(packed[offset + 1], UInt8(row * 10 + col + 1))
                XCTAssertEqual(packed[offset + 2], UInt8(row * 10 + col + 2))
                XCTAssertEqual(packed[offset + 3], 0xFF)
            }
        }
    }

    func testPacksStridedNv12StrippingYAndUvPadding() throws {
        let width = 4
        let height = 4
        let yStride = 8 // 4 bytes padding per Y row
        let uvStride = 10 // 6 bytes padding per UV row

        var yBuf = Data(repeating: 0xFE, count: yStride * height)
        for row in 0..<height {
            for col in 0..<width {
                yBuf[row * yStride + col] = UInt8(16 + row * 10 + col)
            }
        }

        let uvRows = height / 2
        var uvBuf = Data(repeating: 0xED, count: uvStride * uvRows)
        for row in 0..<uvRows {
            for col in 0..<width {
                uvBuf[row * uvStride + col] = UInt8(100 + row * 10 + col)
            }
        }

        let packed = try PixelBufferPacker.packNv12(
            yPlane: yBuf,
            yBytesPerRow: yStride,
            uvPlane: uvBuf,
            uvBytesPerRow: uvStride,
            width: width,
            height: height
        )

        XCTAssertEqual(packed.count, width * height + width * uvRows)
        // Verify Y plane
        for row in 0..<height {
            for col in 0..<width {
                XCTAssertEqual(packed[row * width + col], UInt8(16 + row * 10 + col))
            }
        }
        // Verify UV plane immediately after Y plane
        let uvOffset = width * height
        for row in 0..<uvRows {
            for col in 0..<width {
                XCTAssertEqual(packed[uvOffset + row * width + col], UInt8(100 + row * 10 + col))
            }
        }
    }

    func testRejectsTooSmallStrideOrOddNv12Dimensions() {
        let buf = Data(repeating: 0, count: 64)
        XCTAssertThrowsError(
            try PixelBufferPacker.packBgra8(source: buf, width: 4, height: 2, bytesPerRow: 12)
        ) { error in
            XCTAssertEqual(error as? PixelPackError, .strideTooSmall(expectedMin: 16, actual: 12))
        }

        XCTAssertThrowsError(
            try PixelBufferPacker.packNv12(
                yPlane: buf,
                yBytesPerRow: 4,
                uvPlane: buf,
                uvBytesPerRow: 4,
                width: 3,
                height: 4
            )
        ) { error in
            XCTAssertEqual(error as? PixelPackError, .invalidDimensions(width: 3, height: 4))
        }
    }
}

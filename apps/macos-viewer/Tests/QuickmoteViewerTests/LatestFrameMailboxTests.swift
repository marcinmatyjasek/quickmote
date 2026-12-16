import CoreVideo
import Foundation
import XCTest
@testable import QuickmoteViewerCore

final class LatestFrameMailboxTests: XCTestCase {
    private func makePacket(seq: UInt64) -> VideoFramePacket {
        VideoFramePacket(
            sequence: seq,
            width: 1,
            height: 1,
            captureToDecodeUs: 100,
            bgraData: Data([0, 0, 0, 255])
        )
    }

    func testTakeReturnsNilWhenEmptyAndConsumesOnce() {
        let mailbox = LatestFrameMailbox()
        XCTAssertNil(mailbox.takeLatest())

        let firstResult = mailbox.store(makePacket(seq: 1))
        XCTAssertTrue(firstResult.needsSchedule)
        XCTAssertEqual(firstResult.coalescedCount, 0)

        let taken = mailbox.takeLatest()
        XCTAssertEqual(taken?.sequence, 1)
        XCTAssertNil(mailbox.takeLatest())
    }

    func testOverwritingUnconsumedFramesCoalescesAndCountsSkippedFrames() {
        let mailbox = LatestFrameMailbox()

        let r1 = mailbox.store(makePacket(seq: 10))
        XCTAssertTrue(r1.needsSchedule)
        XCTAssertEqual(r1.coalescedCount, 0)

        let r2 = mailbox.store(makePacket(seq: 11))
        XCTAssertFalse(r2.needsSchedule)
        XCTAssertEqual(r2.coalescedCount, 1)

        let r3 = mailbox.store(makePacket(seq: 12))
        XCTAssertFalse(r3.needsSchedule)
        XCTAssertEqual(r3.coalescedCount, 2)

        let latest = mailbox.takeLatest()
        XCTAssertEqual(latest?.sequence, 12)
        XCTAssertEqual(mailbox.totalCoalescedFrames, 2)

        // After consuming, storing a new frame requires scheduling again.
        let r4 = mailbox.store(makePacket(seq: 13))
        XCTAssertTrue(r4.needsSchedule)
        XCTAssertEqual(mailbox.takeLatest()?.sequence, 13)
    }

    func testStoresDecodedVideoImageAndCoalescesWithRawFramesWithoutCopying() throws {
        let mailbox = LatestFrameMailbox()
        let rawPacket = makePacket(seq: 20)
        let cgImage = try XCTUnwrap(rawPacket.makeCGImage())
        let decoded = DecodedVideoImage(
            sequence: 21,
            width: 1,
            height: 1,
            image: cgImage,
            decodeDurationUs: 850
        )

        let r1 = mailbox.store(rawPacket)
        XCTAssertTrue(r1.needsSchedule)
        XCTAssertEqual(r1.coalescedCount, 0)

        let r2 = mailbox.store(decoded)
        XCTAssertFalse(r2.needsSchedule)
        XCTAssertEqual(r2.coalescedCount, 1)

        let entry = try XCTUnwrap(mailbox.takeLatest())
        XCTAssertEqual(entry.sequence, 21)
        XCTAssertEqual(entry.width, 1)
        XCTAssertEqual(entry.height, 1)
        let resolvedImage = try XCTUnwrap(entry.resolveCGImage())
        XCTAssertTrue(resolvedImage === cgImage)
        XCTAssertNil(mailbox.takeLatest())
    }

    func testStoresDecodedVideoSurfaceCoalescesAndResolvesLayerContents() throws {
        let mailbox = LatestFrameMailbox()

        let attributes: [CFString: Any] = [
            kCVPixelBufferIOSurfacePropertiesKey: [:] as [CFString: Any],
        ]
        var pixelBuffer1: CVPixelBuffer?
        let status1 = CVPixelBufferCreate(
            kCFAllocatorDefault,
            16,
            16,
            kCVPixelFormatType_32BGRA,
            attributes as CFDictionary,
            &pixelBuffer1
        )
        XCTAssertEqual(status1, kCVReturnSuccess)
        let pb1 = try XCTUnwrap(pixelBuffer1)

        var pixelBuffer2: CVPixelBuffer?
        let status2 = CVPixelBufferCreate(
            kCFAllocatorDefault,
            32,
            24,
            kCVPixelFormatType_32BGRA,
            attributes as CFDictionary,
            &pixelBuffer2
        )
        XCTAssertEqual(status2, kCVReturnSuccess)
        let pb2 = try XCTUnwrap(pixelBuffer2)

        let surface1 = DecodedVideoSurface(
            sequence: 30,
            width: 16,
            height: 16,
            pixelBuffer: pb1,
            decodeDurationUs: 400
        )
        let surface2 = DecodedVideoSurface(
            sequence: 31,
            width: 32,
            height: 24,
            pixelBuffer: pb2,
            decodeDurationUs: 350
        )

        let r1 = mailbox.store(surface1)
        XCTAssertTrue(r1.needsSchedule)
        XCTAssertEqual(r1.coalescedCount, 0)

        let r2 = mailbox.store(surface2)
        XCTAssertFalse(r2.needsSchedule)
        XCTAssertEqual(r2.coalescedCount, 1)

        let entry = try XCTUnwrap(mailbox.takeLatest())
        XCTAssertEqual(entry.sequence, 31)
        XCTAssertEqual(entry.width, 32)
        XCTAssertEqual(entry.height, 24)
        XCTAssertNotNil(entry.resolveLayerContents())
        let resolvedImage = try XCTUnwrap(entry.resolveCGImage())
        XCTAssertEqual(resolvedImage.width, 32)
        XCTAssertEqual(resolvedImage.height, 24)
        XCTAssertNil(mailbox.takeLatest())
    }
}

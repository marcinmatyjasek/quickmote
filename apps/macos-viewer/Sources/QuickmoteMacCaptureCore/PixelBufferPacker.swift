import Foundation

/// Errors thrown while compacting strided CoreVideo pixel buffers into tightly packed planes.
public enum PixelPackError: Error, Equatable, CustomStringConvertible {
    case invalidDimensions(width: Int, height: Int)
    case strideTooSmall(expectedMin: Int, actual: Int)
    case bufferTooSmall(expectedMin: Int, actual: Int)

    public var description: String {
        switch self {
        case .invalidDimensions(let width, let height):
            return "invalid pixel buffer dimensions \(width)x\(height)"
        case .strideTooSmall(let expectedMin, let actual):
            return "row stride \(actual) is smaller than minimum \(expectedMin) bytes"
        case .bufferTooSmall(let expectedMin, let actual):
            return "plane buffer size \(actual) is smaller than required \(expectedMin) bytes"
        }
    }
}

/// Strips CoreVideo row-alignment padding from BGRA8 and semi-planar NV12 pixel buffers.
public enum PixelBufferPacker {
    /// Copies a strided BGRA8 buffer into a tightly packed `width * height * 4` byte `Data`.
    public static func packBgra8(
        source: UnsafeRawBufferPointer,
        width: Int,
        height: Int,
        bytesPerRow: Int
    ) throws -> Data {
        guard width > 0, height > 0 else {
            throw PixelPackError.invalidDimensions(width: width, height: height)
        }
        let tightRowBytes = width * 4
        guard bytesPerRow >= tightRowBytes else {
            throw PixelPackError.strideTooSmall(expectedMin: tightRowBytes, actual: bytesPerRow)
        }
        let requiredSourceBytes = (height - 1) * bytesPerRow + tightRowBytes
        guard source.count >= requiredSourceBytes else {
            throw PixelPackError.bufferTooSmall(expectedMin: requiredSourceBytes, actual: source.count)
        }

        let totalBytes = tightRowBytes * height
        guard let srcBase = source.baseAddress else {
            throw PixelPackError.bufferTooSmall(expectedMin: requiredSourceBytes, actual: 0)
        }

        if bytesPerRow == tightRowBytes {
            return Data(bytes: srcBase, count: totalBytes)
        }

        var output = Data(count: totalBytes)
        output.withUnsafeMutableBytes { dstRaw in
            guard let dstBase = dstRaw.baseAddress else { return }
            for row in 0..<height {
                let srcRow = srcBase.advanced(by: row * bytesPerRow)
                let dstRow = dstBase.advanced(by: row * tightRowBytes)
                memcpy(dstRow, srcRow, tightRowBytes)
            }
        }
        return output
    }

    /// Convenience overload for `Data`-backed BGRA8 buffers.
    public static func packBgra8(
        source: Data,
        width: Int,
        height: Int,
        bytesPerRow: Int
    ) throws -> Data {
        try source.withUnsafeBytes { raw in
            try packBgra8(source: raw, width: width, height: height, bytesPerRow: bytesPerRow)
        }
    }

    /// Copies strided NV12 Y and interleaved UV planes into a tightly packed `width * height * 3 / 2` byte `Data`.
    public static func packNv12(
        yPlane: UnsafeRawBufferPointer,
        yBytesPerRow: Int,
        uvPlane: UnsafeRawBufferPointer,
        uvBytesPerRow: Int,
        width: Int,
        height: Int
    ) throws -> Data {
        guard width > 0, height > 0, width % 2 == 0, height % 2 == 0 else {
            throw PixelPackError.invalidDimensions(width: width, height: height)
        }
        guard yBytesPerRow >= width else {
            throw PixelPackError.strideTooSmall(expectedMin: width, actual: yBytesPerRow)
        }
        guard uvBytesPerRow >= width else {
            throw PixelPackError.strideTooSmall(expectedMin: width, actual: uvBytesPerRow)
        }

        let uvRows = height / 2
        let requiredY = (height - 1) * yBytesPerRow + width
        guard yPlane.count >= requiredY else {
            throw PixelPackError.bufferTooSmall(expectedMin: requiredY, actual: yPlane.count)
        }
        let requiredUv = (uvRows - 1) * uvBytesPerRow + width
        guard uvPlane.count >= requiredUv else {
            throw PixelPackError.bufferTooSmall(expectedMin: requiredUv, actual: uvPlane.count)
        }

        guard let yBase = yPlane.baseAddress, let uvBase = uvPlane.baseAddress else {
            throw PixelPackError.bufferTooSmall(expectedMin: requiredY, actual: 0)
        }

        let yTotal = width * height
        let uvTotal = width * uvRows
        var output = Data(count: yTotal + uvTotal)
        output.withUnsafeMutableBytes { dstRaw in
            guard let dstBase = dstRaw.baseAddress else { return }

            if yBytesPerRow == width {
                memcpy(dstBase, yBase, yTotal)
            } else {
                for row in 0..<height {
                    memcpy(
                        dstBase.advanced(by: row * width),
                        yBase.advanced(by: row * yBytesPerRow),
                        width
                    )
                }
            }

            let dstUvBase = dstBase.advanced(by: yTotal)
            if uvBytesPerRow == width {
                memcpy(dstUvBase, uvBase, uvTotal)
            } else {
                for row in 0..<uvRows {
                    memcpy(
                        dstUvBase.advanced(by: row * width),
                        uvBase.advanced(by: row * uvBytesPerRow),
                        width
                    )
                }
            }
        }
        return output
    }

    /// Convenience overload for `Data`-backed NV12 planes.
    public static func packNv12(
        yPlane: Data,
        yBytesPerRow: Int,
        uvPlane: Data,
        uvBytesPerRow: Int,
        width: Int,
        height: Int
    ) throws -> Data {
        try yPlane.withUnsafeBytes { yRaw in
            try uvPlane.withUnsafeBytes { uvRaw in
                try packNv12(
                    yPlane: yRaw,
                    yBytesPerRow: yBytesPerRow,
                    uvPlane: uvRaw,
                    uvBytesPerRow: uvBytesPerRow,
                    width: width,
                    height: height
                )
            }
        }
    }
}

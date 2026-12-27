import CoreMedia
import CoreVideo
import VideoToolbox
import XCTest
@testable import UulanAppleCore

/// A host's sRGB values are shown as such, though its stream is marked BT.709.
final class ColourTests: XCTestCase {
    /// sRGB colours, a 64 px wide stripe each.
    private let stripes: [[Double]] = [
        [0, 0, 0], [16, 16, 16], [64, 64, 64], [128, 128, 128], [192, 192, 192], [255, 255, 255], [220, 50, 40], [40, 180, 70], [40, 80, 200], [224, 172, 140],
    ]
    private var size: (w: Int, h: Int) { (64 * stripes.count, 128) }

    /// The stripes in BT.709, studio range.
    private func picture() throws -> CVPixelBuffer {
        var made: CVPixelBuffer?
        CVPixelBufferCreate(nil, size.w, size.h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                            [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary] as CFDictionary, &made)
        let pb = try XCTUnwrap(made)
        CVPixelBufferLockBaseAddress(pb, [])
        defer { CVPixelBufferUnlockBaseAddress(pb, []) }
        for (i, stripe) in stripes.enumerated() {
            let (r, g, b) = (stripe[0] / 255, stripe[1] / 255, stripe[2] / 255)
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b
            let samples = [16 + 219 * y, 128 + 224 * (b - y) / 1.8556, 128 + 224 * (r - y) / 1.5748].map { UInt8($0.rounded()) }
            for plane in 0..<2 {
                let base = CVPixelBufferGetBaseAddressOfPlane(pb, plane)!.assumingMemoryBound(to: UInt8.self)
                let stride = CVPixelBufferGetBytesPerRowOfPlane(pb, plane)
                for row in 0..<CVPixelBufferGetHeightOfPlane(pb, plane) {
                    for x in 0..<64 { base[row * stride + 64 * i + x] = plane == 0 ? samples[0] : samples[1 + x % 2] }
                }
            }
        }
        return pb
    }

    /// A keyframe as the hosts send it: Annex B, marked BT.709 throughout.
    private func keyframe(hevc: Bool) throws -> VideoFrame {
        var made: VTCompressionSession?
        guard VTCompressionSessionCreate(
            allocator: nil, width: Int32(size.w), height: Int32(size.h), codecType: hevc ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264,
            encoderSpecification: nil, imageBufferAttributes: nil, compressedDataAllocator: nil, outputCallback: nil, refcon: nil,
            compressionSessionOut: &made) == noErr, let session = made else { throw XCTSkip("no \(hevc ? "HEVC" : "H.264") encoder here") }
        defer { VTCompressionSessionInvalidate(session) }
        for (key, value) in [
            (kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse as CFTypeRef),
            (kVTCompressionPropertyKey_AverageBitRate, NSNumber(value: 50_000_000)),
            (kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2),
            (kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2),
            (kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2),
        ] { VTSessionSetProperty(session, key: key, value: value) }
        var out: CMSampleBuffer?
        VTCompressionSessionEncodeFrame(session, imageBuffer: try picture(), presentationTimeStamp: .zero, duration: .invalid,
                                        frameProperties: nil, infoFlagsOut: nil) { _, _, sample in out = sample }
        VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
        guard let sample = out, let format = CMSampleBufferGetFormatDescription(sample),
              let units = try CMSampleBufferGetDataBuffer(sample)?.dataBytes() else { throw XCTSkip("the encoder made nothing") }
        XCTAssertEqual(CMFormatDescriptionGetExtension(format, extensionKey: kCMFormatDescriptionExtension_TransferFunction) as? String,
                       kCMFormatDescriptionTransferFunction_ITU_R_709_2 as String)
        var data: [UInt8] = []
        for i in 0..<(hevc ? 3 : 2) {
            var (set, count): (UnsafePointer<UInt8>?, Int) = (nil, 0)
            let get = hevc ? CMVideoFormatDescriptionGetHEVCParameterSetAtIndex : CMVideoFormatDescriptionGetH264ParameterSetAtIndex
            XCTAssertEqual(get(format, i, &set, &count, nil, nil), noErr)
            data += [0, 0, 0, 1] + UnsafeBufferPointer(start: set, count: count)
        }
        let bytes = [UInt8](units)
        var at = 0
        while at + 4 <= bytes.count {
            let n = bytes[at..<at + 4].reduce(0) { $0 << 8 | Int($1) }
            data += [0, 0, 0, 1] + bytes[at + 4..<at + 4 + n]
            at += 4 + n
        }
        return VideoFrame(id: 1, key: true, data: data)
    }

    private func check(_ tags: [String: Any], matrix: Bool = true, _ what: String) {
        XCTAssertEqual(tags[kCVImageBufferTransferFunctionKey as String] as? String, kCVImageBufferTransferFunction_sRGB as String, what)
        XCTAssertEqual(tags[kCVImageBufferColorPrimariesKey as String] as? String, kCVImageBufferColorPrimaries_ITU_R_709_2 as String, what)
        XCTAssertEqual(tags[kCVImageBufferYCbCrMatrixKey as String] as? String,
                       matrix ? kCVImageBufferYCbCrMatrix_ITU_R_709_2 as String : nil, what)
    }

    func testStreamsAreShownAsSRGB() throws {
        for hevc in [true, false] {
            let what = hevc ? "HEVC" : "H.264"
            let frame = try keyframe(hevc: hevc)
            // A plain picture: the display layer goes by the format of the sample.
            let builder = SampleBuilder(hevc: hevc)
            _ = try XCTUnwrap(builder.build(frame))
            check(CMFormatDescriptionGetExtensions(try XCTUnwrap(builder.format)) as? [String: Any] ?? [:], "\(what), plain")
            // A composed one: by the tags of the picture.
            let parser = RegionParser(decode: { _, _, _, _ in nil }, inline: { _, _, _, _ in nil })
            for full in [false, true] {
                let shown = try RegionCompositor(hevc: hevc, chroma444: full, parser: parser).apply(frame)
                check(CVBufferCopyAttachments(shown, .shouldPropagate) as? [String: Any] ?? [:], matrix: !full, "\(what), composed, 4:4:4 \(full)")
                guard full else { continue }
                CVPixelBufferLockBaseAddress(shown, .readOnly)
                defer { CVPixelBufferUnlockBaseAddress(shown, .readOnly) }
                let row = CVPixelBufferGetBaseAddress(shown)!.assumingMemoryBound(to: UInt8.self) + 64 * CVPixelBufferGetBytesPerRow(shown)
                for (i, stripe) in stripes.enumerated() {
                    let pixel = row + 4 * (64 * i + 32)
                    for c in 0..<3 { XCTAssertEqual(Double(pixel[2 - c]), stripe[c], accuracy: 3, "\(what): \(stripe)") }
                }
            }
        }
    }
}

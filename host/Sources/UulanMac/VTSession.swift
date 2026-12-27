import CoreMedia
import CoreVideo
import Foundation
import UulanAppleCore
import VideoToolbox

/// One VideoToolbox encoder set up for latency, for whole pictures and region updates alike. What
/// depends on the codec is in here (the rate control, flushing, QPs, parameter sets): who feeds it
/// hands over pictures and gets access units. One thread at a time.
final class VTSession {
    enum Use {
        /// The stream's whole pictures.
        case video
        /// Region updates' whole pictures: the next update builds on each, so none may be dropped. (H.264's
        /// low-latency rate control drops pictures when over its rate: M4, 1440p, hard content at
        /// 40 Mbit/s, 86 of 240. The regular one takes as long and dropped none.)
        case base
        /// Region updates' atlases: a QP per picture, each referring to the one before only.
        case atlas
    }

    let hevc: Bool
    let chroma444: Bool
    private(set) var mode: Mode
    /// For the log: whether VT says it runs in hardware.
    let hardware: String
    /// The encoder takes a QP per picture (low-latency rate control only).
    let fixedQP: Bool
    private let session: VTCompressionSession
    private let noReordering: Bool
    private var fps: Int
    private var kbps: Int

    enum Mode: String {
        /// Low-latency rate control: atlases, and H.264 video up to ~4 MP. `encode` blocks until the picture is out.
        case lowLatency = "low-latency"
        /// H.264 otherwise (4K, `Use.base`): the regular encoder is faster, but holds ~3 pictures unless flushed
        /// after each. `encode` blocks too.
        case flush = "flush-each-frame"
        /// HEVC: the regular encoder (4K ~10 ms instead of ~24) has no such delay.
        case pipelined = "async-pipelined"
    }

    /// `encode` returns only once the picture is out: never from a thread that has to go on.
    var blocks: Bool { mode != .pipelined }

    /// Real-time, no reordering, an explicit long GOP (IDRs only when asked for), BT.709. `open` finds
    /// one that works (EncoderTrial.swift); `lowLatency`: false for never, `encoderID`: this one only.
    init(width: Int, height: Int, hevc: Bool, chroma444: Bool, fps: Int, kbps: Int, use: Use,
         lowLatency: Bool = true, encoderID: String? = nil) throws {
        let codec = hevc ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264
        let lowLatency = lowLatency && (use == .atlas || use == .video && !hevc && width * height <= 2560 * 1600)
        var spec: [String: Any] = [kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder as String: true]
        if let encoderID { spec[kVTVideoEncoderSpecification_EncoderID as String] = encoderID }
        var s: VTCompressionSession?
        var status: OSStatus = -1
        var lowLatencyMode = false
        // Main444 must only use the regular full-size real-time session.
        // Low-latency HEVC with 444v input has triggered a dart-ave kernel panic.
        if lowLatency && !chroma444 {
            status = VTCompressionSessionCreate(
                allocator: nil, width: Int32(width), height: Int32(height), codecType: codec,
                encoderSpecification: spec.merging([
                    kVTVideoEncoderSpecification_EnableLowLatencyRateControl as String: true,
                ]) { $1 } as CFDictionary,
                imageBufferAttributes: nil, compressedDataAllocator: nil,
                outputCallback: nil, refcon: nil, compressionSessionOut: &s)
            if status == noErr { lowLatencyMode = true }
            else { log("low-latency rate control unavailable (\(status)), using flush mode") }
        }
        if !lowLatencyMode {
            status = VTCompressionSessionCreate(
                allocator: nil, width: Int32(width), height: Int32(height), codecType: codec,
                encoderSpecification: spec as CFDictionary,
                imageBufferAttributes: nil, compressedDataAllocator: nil,
                outputCallback: nil, refcon: nil, compressionSessionOut: &s)
        }
        guard status == noErr, let session = s else {
            throw HostError.encoder("VTCompressionSessionCreate failed: \(status)")
        }

        @discardableResult
        func set(_ key: CFString, _ value: CFTypeRef, required: Bool = false) -> Bool {
            let st = VTSessionSetProperty(session, key: key, value: value)
            if st != noErr { log("  VT property \(key) rejected (\(st))\(required ? " [required]" : "")") }
            return st == noErr
        }
        set(kVTCompressionPropertyKey_RealTime, kCFBooleanTrue)
        noReordering = set(kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse)
        if !lowLatencyMode {
            // Not supported (and not needed) in low-latency mode.
            set(kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, kCFBooleanTrue)
        }
        var actual444 = false
        if hevc {
            if chroma444 {
                let st444 = VTSessionSetProperty(
                    session, key: kVTCompressionPropertyKey_ProfileLevel,
                    value: "HEVC_Main444_AutoLevel" as CFString)
                if st444 == noErr {
                    actual444 = true
                } else {
                    log("encoder: HEVC_Main444_AutoLevel rejected (\(st444)), falling back to 4:2:0")
                    set(kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_HEVC_Main_AutoLevel)
                }
            } else {
                set(kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_HEVC_Main_AutoLevel)
            }
            // Ask the media engine for its highest throughput mode (private key, best-effort) so it
            // doesn't clock down mid-session; ignored where unsupported.
            _ = VTSessionSetProperty(session, key: "ThroughputMode" as CFString, value: NSNumber(value: 5))
        } else {
            // Low-latency mode supports Constrained Baseline / Constrained High.
            set(kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_ConstrainedHigh_AutoLevel)
        }
        set(kVTCompressionPropertyKey_AverageBitRate, NSNumber(value: kbps * 1000))
        set(kVTCompressionPropertyKey_DataRateLimits, Self.dataRateLimits(kbps))
        set(kVTCompressionPropertyKey_ExpectedFrameRate, Self.expectedFrameRate(fps, hevc: hevc))
        // Explicit long GOP (60,000 frames) so VT does NOT emit unrequested ~120-frame (2.5 s) IDRs.
        // (Setting 0 lets VT choose its own default ~120-frame interval!)
        set(kVTCompressionPropertyKey_MaxKeyFrameInterval, NSNumber(value: 60_000))
        set(kVTCompressionPropertyKey_AllowOpenGOP, kCFBooleanFalse)
        set(kVTCompressionPropertyKey_AllowTemporalCompression, kCFBooleanTrue)
        set(kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2)
        set(kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2)
        set(kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2)
        VTCompressionSessionPrepareToEncodeFrames(session)

        if use == .atlas {
            // Low-latency rate control otherwise keeps 15 references (a DPB of 16, two sub-layers): 20
            // decoder surfaces a size.
            set(kVTCompressionPropertyKey_ReferenceBufferCount, NSNumber(value: 1))
        }
        var hwOut: Unmanaged<CFTypeRef>?
        let hwStatus = withUnsafeMutablePointer(to: &hwOut) {
            VTSessionCopyProperty(session, key: kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
                                  allocator: nil, valueOut: UnsafeMutableRawPointer($0))
        }
        // Low-latency sessions don't expose this property; they are always hardware.
        let usingHW = hwStatus == noErr ? "\((hwOut?.takeRetainedValue() as? Bool) ?? false)" : "yes (implied)"
        var v: Unmanaged<CFTypeRef>?
        fixedQP = lowLatencyMode
            && VTSessionCopyProperty(session, key: kVTCompressionPropertyKey_SupportsBaseFrameQP, allocator: nil, valueOut: &v) == noErr
            && (v?.takeRetainedValue() as? Bool) == true
        self.session = session
        self.hevc = hevc
        self.chroma444 = actual444
        self.fps = fps
        self.kbps = kbps
        mode = lowLatencyMode ? .lowLatency : hevc ? .pipelined : .flush
        hardware = usingHW
    }

    /// "HEVC 4:4:4"
    var codecName: String { (hevc ? "HEVC" : "H.264") + (chroma444 ? " 4:4:4" : "") }

    /// A picture in, `done` with its sample (nil: none) on one of VideoToolbox's threads, maybe before
    /// this returns. An error returned: `done` isn't called.
    func encode(_ picture: CVPixelBuffer, pts: CMTime, key: Bool, qp: Int = 0, done: @escaping (CMSampleBuffer?) -> Void) -> OSStatus {
        Self.tag(picture)
        var options: [String: Any] = [:]
        if key { options[kVTEncodeFrameOptionKey_ForceKeyFrame as String] = true }
        // Once given, every picture of the session needs it.
        if fixedQP && qp > 0 { options[kVTEncodeFrameOptionKey_BaseFrameQP as String] = hevc ? qp : Self.h264QP(qp) }
        let st = VTCompressionSessionEncodeFrame(
            session, imageBuffer: picture, presentationTimeStamp: pts, duration: .invalid,
            frameProperties: options.isEmpty ? nil : options as CFDictionary, infoFlagsOut: nil
        ) { status, flags, sample in
            done(status == noErr && !flags.contains(.frameDropped) ? sample : nil)
        }
        if st == noErr && mode == .flush {
            // Forces the encoder to emit this picture now instead of holding ~3.
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: pts)
        }
        return st
    }

    /// The stream carries the screen's sRGB values as they are, under BT.709's name (PROTOCOL.md), but
    /// VideoToolbox converts a picture whose tags differ from the session's, and macOS tags a capture as
    /// it likes: 444v and BGRA as sRGB, which came out with BT.709's gamma, too dark (a grey of 128 as
    /// 117). So the tags are the session's, but for the matrix of 444v, which it does have to convert.
    private static func tag(_ picture: CVPixelBuffer) {
        CVBufferRemoveAttachment(picture, kCVImageBufferCGColorSpaceKey)
        for (key, value) in [
            (kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2),
            (kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2),
            (kCVImageBufferYCbCrMatrixKey, ScreenCapture.matrix(of: CVPixelBufferGetPixelFormatType(picture))),
        ] {
            CVBufferSetAttachment(picture, key, value, .shouldPropagate)
        }
    }

    /// The H.264 QP that looks like an HEVC one (the scale the engine's are on, `regions::ATLAS_QP`):
    /// 20 for 24. At the same QP H.264 leaves more 8 px blocks visibly off in shade (M4, flat and
    /// shaded backgrounds, text: 7 to 37 % of them by 3/4 of a level or more at 24, HEVC 0 to 18 %, H.264
    /// at 20 1 to 7 %): a grid.
    private static func h264QP(_ qp: Int) -> Int { qp - qp / 6 }

    /// Makes it give out the pictures it still has.
    func drain() {
        VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
    }

    /// It holds pictures back otherwise. Before its first one.
    func flushEach() { mode = .flush }

    /// Waits for the pictures in it.
    func close() {
        drain()
        VTCompressionSessionInvalidate(session)
    }

    /// The burst cap: 1.35x the average over a 0.5 s window, to curb single-frame IDR spikes.
    private static func dataRateLimits(_ kbps: Int) -> CFArray {
        let capBytes = Int(Int64(kbps) * 1000 * 135 / 1600)
        return [NSNumber(value: capBytes), NSNumber(value: 0.5)] as CFArray
    }

    /// A new frame rate, between pictures, without an IDR.
    func setFps(_ fps: Int) {
        guard fps != self.fps else { return }
        self.fps = fps
        _ = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: Self.expectedFrameRate(fps, hevc: hevc))
    }

    /// HEVC: half as much again as the stream's, at least 180. Told of the true rate, the encoder takes
    /// its time with some pictures (M4: a 4K one 15 ms instead of 11 at 60 fps, 21 at 100; a 1440p one
    /// 14 instead of 6 at 120). Its rate control goes by the timestamps, so the bitrate stays the same;
    /// the picture does too at all but low bitrates (under 1 dB less at 20 Mbit/s). H.264 gets worse
    /// and no faster: at least 60 (at 30 a 4K picture took up to 23 ms instead of 12).
    private static func expectedFrameRate(_ fps: Int, hevc: Bool) -> NSNumber {
        NSNumber(value: hevc ? max(180, fps * 3 / 2) : max(60, fps))
    }

    /// A new average rate, between pictures, without an IDR.
    func setRate(_ kbps: Int) {
        let old = self.kbps
        guard kbps != old else { return }
        self.kbps = kbps
        let avg = NSNumber(value: kbps * 1000)
        if kbps < old {
            // Tighten ceiling before lowering average target.
            _ = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_DataRateLimits, value: Self.dataRateLimits(kbps))
            _ = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: avg)
        } else {
            // Raise average target before widening ceiling.
            _ = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: avg)
            _ = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_DataRateLimits, value: Self.dataRateLimits(kbps))
        }
    }

    /// An encoded sample as Annex B (parameter sets first on a keyframe), and whether it is one.
    func annexB(_ sbuf: CMSampleBuffer) -> (bytes: [UInt8], key: Bool)? {
        guard let block = CMSampleBufferGetDataBuffer(sbuf) else { return nil }
        var isKey = true
        if let atts = CMSampleBufferGetSampleAttachmentsArray(sbuf, createIfNecessary: false) as? [[CFString: Any]],
           let first = atts.first, let notSync = first[kCMSampleAttachmentKey_NotSync] as? Bool {
            isKey = !notSync
        }
        var out: [UInt8] = []
        let length = CMBlockBufferGetDataLength(block)
        out.reserveCapacity(length + 256)
        var nalLenSize = 4
        if let fmt = CMSampleBufferGetFormatDescription(sbuf) {
            nalLenSize = appendParameterSets(fmt, into: &out, includeSets: isKey)
        }
        Self.appendNALUnits(from: block, length: length, nalLenSize: nalLenSize, into: &out)
        return (out, isKey)
    }

    private static func appendNALUnits(from block: CMBlockBuffer, length: Int, nalLenSize: Int, into out: inout [UInt8]) {
        guard length > 0 else { return }
        func convert(_ ptr: UnsafePointer<UInt8>, count: Int) {
            var i = 0
            while i + nalLenSize <= count {
                var n = 0
                for k in 0..<nalLenSize { n = (n << 8) | Int(ptr[i + k]) }
                i += nalLenSize
                guard n > 0, i + n <= count else { break }
                out.append(contentsOf: [0, 0, 0, 1])
                out.append(contentsOf: UnsafeBufferPointer(start: ptr + i, count: n))
                i += n
            }
        }

        var lenAtOffset = 0
        var totalLen = 0
        var dataPtr: UnsafeMutablePointer<CChar>?
        let st = CMBlockBufferGetDataPointer(
            block, atOffset: 0, lengthAtOffsetOut: &lenAtOffset,
            totalLengthOut: &totalLen, dataPointerOut: &dataPtr
        )
        if st == kCMBlockBufferNoErr, lenAtOffset >= length, let ptr = dataPtr {
            ptr.withMemoryRebound(to: UInt8.self, capacity: length) { u8 in
                convert(u8, count: length)
            }
            return
        }

        // Fallback for non-contiguous block buffers.
        var avcc = [UInt8](repeating: 0, count: length)
        if CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: length, destination: &avcc) == kCMBlockBufferNoErr {
            avcc.withUnsafeBufferPointer { bp in
                if let base = bp.baseAddress { convert(base, count: length) }
            }
        }
    }

    /// Appends SPS/PPS(/VPS) as Annex B when `includeSets`; returns the NAL length-field size.
    private func appendParameterSets(_ fmt: CMFormatDescription, into out: inout [UInt8], includeSets: Bool) -> Int {
        var count = 0
        var nalLen: Int32 = 4
        let ok: OSStatus
        if hevc {
            ok = CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                fmt, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil,
                parameterSetCountOut: &count, nalUnitHeaderLengthOut: &nalLen)
        } else {
            ok = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                fmt, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil,
                parameterSetCountOut: &count, nalUnitHeaderLengthOut: &nalLen)
        }
        guard ok == noErr else { return 4 }
        if includeSets {
            for idx in 0..<count {
                var ptr: UnsafePointer<UInt8>?
                var size = 0
                let st: OSStatus
                if hevc {
                    st = CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                        fmt, parameterSetIndex: idx, parameterSetPointerOut: &ptr, parameterSetSizeOut: &size,
                        parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil)
                } else {
                    st = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt, parameterSetIndex: idx, parameterSetPointerOut: &ptr, parameterSetSizeOut: &size,
                        parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil)
                }
                if st == noErr, let ptr = ptr {
                    out.append(contentsOf: [0, 0, 0, 1])
                    let nal = UnsafeBufferPointer(start: ptr, count: size)
                    if !hevc && noReordering {
                        // Not said by the regular encoder (`Mode.flush`): a decoder may wait for more pictures.
                        out.append(contentsOf: H264SPS.withoutReordering(Array(nal)))
                    } else {
                        out.append(contentsOf: nal)
                    }
                }
            }
        }
        return Int(nalLen)
    }
}

/// What HostSessionAdapter feeds captures to: VideoEncoder, or RegionEncoder for region updates.
protocol FrameEncoder: AnyObject {
    var width: Int { get }
    var height: Int { get }
    var chroma444: Bool { get }
    /// Frame id of the next frame sent (ids continue across encoders when the size changes).
    var nextId: UInt32 { get }
    var sendBacklogUs: (() -> UInt64)? { get set }
    /// From the capture queue; never blocks.
    func submit(_ pixelBuffer: CVPixelBuffer, pts: CMTime, captureUs: UInt64)
    func updateRate(fps: Int?, bitrateKbps: Int?)
    func requestKeyframe()
    func takeIntervalStats() -> VideoEncoder.IntervalStats
    /// Stops it; waits for the picture being encoded.
    func invalidate()
}

import CoreMedia
import CoreVideo
import Foundation
import UulanAppleCore
import VideoToolbox

/// The VideoToolbox pieces VideoEncoder and RegionEncoder share: a hardware session set up for
/// latency, rate changes without an IDR, and access units as Annex B.
enum VTSession {
    struct Made {
        let session: VTCompressionSession
        /// Low-latency rate control (VideoEncoder: H.264 up to ~4 MP; RegionEncoder: HEVC atlases).
        let lowLatency: Bool
        let chroma444: Bool
        /// For the log: whether VT says it runs in hardware.
        let hardware: String
    }

    /// Real-time, no reordering, an explicit long GOP (IDRs only when asked for), BT.709.
    /// `lowLatency`: try low-latency rate control first (needed for a QP per picture).
    static func make(width: Int, height: Int, hevc: Bool, chroma444: Bool, fps: Int, kbps: Int, lowLatency: Bool) throws -> Made {
        let codec = hevc ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264
        var s: VTCompressionSession?
        var status: OSStatus = -1
        var lowLatencyMode = false
        if lowLatency {
            status = VTCompressionSessionCreate(
                allocator: nil, width: Int32(width), height: Int32(height), codecType: codec,
                encoderSpecification: [
                    kVTVideoEncoderSpecification_EnableLowLatencyRateControl as String: true,
                    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder as String: true,
                ] as CFDictionary,
                imageBufferAttributes: nil, compressedDataAllocator: nil,
                outputCallback: nil, refcon: nil, compressionSessionOut: &s)
            if status == noErr { lowLatencyMode = true }
            else { log("low-latency rate control unavailable (\(status)), using flush mode") }
        }
        if !lowLatencyMode {
            status = VTCompressionSessionCreate(
                allocator: nil, width: Int32(width), height: Int32(height), codecType: codec,
                encoderSpecification: [
                    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder as String: true
                ] as CFDictionary,
                imageBufferAttributes: nil, compressedDataAllocator: nil,
                outputCallback: nil, refcon: nil, compressionSessionOut: &s)
        }
        guard status == noErr, let session = s else {
            throw HostError.encoder("VTCompressionSessionCreate failed: \(status)")
        }

        func set(_ key: CFString, _ value: CFTypeRef, required: Bool = false) {
            let st = VTSessionSetProperty(session, key: key, value: value)
            if st != noErr { log("  VT property \(key) rejected (\(st))\(required ? " [required]" : "")") }
        }
        set(kVTCompressionPropertyKey_RealTime, kCFBooleanTrue)
        set(kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse)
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
        set(kVTCompressionPropertyKey_DataRateLimits, dataRateLimits(kbps))
        set(kVTCompressionPropertyKey_ExpectedFrameRate, expectedFrameRate(fps))
        // Explicit long GOP (60,000 frames) so VT does NOT emit unrequested ~120-frame (2.5 s) IDRs.
        // (Setting 0 lets VT choose its own default ~120-frame interval!)
        set(kVTCompressionPropertyKey_MaxKeyFrameInterval, NSNumber(value: 60_000))
        set(kVTCompressionPropertyKey_AllowOpenGOP, kCFBooleanFalse)
        set(kVTCompressionPropertyKey_AllowTemporalCompression, kCFBooleanTrue)
        set(kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2)
        set(kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2)
        set(kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2)
        VTCompressionSessionPrepareToEncodeFrames(session)

        var hwOut: Unmanaged<CFTypeRef>?
        let hwStatus = withUnsafeMutablePointer(to: &hwOut) {
            VTSessionCopyProperty(session, key: kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
                                  allocator: nil, valueOut: UnsafeMutableRawPointer($0))
        }
        // Low-latency sessions don't expose this property; they are always hardware.
        let usingHW = hwStatus == noErr ? "\((hwOut?.takeRetainedValue() as? Bool) ?? false)" : "yes (implied)"
        return Made(session: session, lowLatency: lowLatencyMode, chroma444: actual444, hardware: usingHW)
    }

    /// The burst cap: 1.35x the average over a 0.5 s window, to curb single-frame IDR spikes.
    private static func dataRateLimits(_ kbps: Int) -> CFArray {
        let capBytes = Int(Int64(kbps) * 1000 * 135 / 1600)
        return [NSNumber(value: capBytes), NSNumber(value: 0.5)] as CFArray
    }

    /// A new frame rate, between pictures, without an IDR.
    static func setFps(_ session: VTCompressionSession, _ fps: Int) {
        _ = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: expectedFrameRate(fps))
    }

    /// At least 60: told of less, the encoder takes its time (a 4K picture up to 23 ms instead of
    /// 12 at 30 fps). Its rate control goes by the timestamps, so the bitrate stays the same.
    private static func expectedFrameRate(_ fps: Int) -> NSNumber { NSNumber(value: max(60, fps)) }

    /// A new average rate, between pictures, without an IDR.
    static func setRate(_ session: VTCompressionSession, from old: Int, to kbps: Int) {
        guard kbps != old else { return }
        let avg = NSNumber(value: kbps * 1000)
        if kbps < old {
            // Tighten ceiling before lowering average target.
            _ = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_DataRateLimits, value: dataRateLimits(kbps))
            _ = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: avg)
        } else {
            // Raise average target before widening ceiling.
            _ = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: avg)
            _ = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_DataRateLimits, value: dataRateLimits(kbps))
        }
    }

    /// An encoded sample as Annex B (parameter sets first on a keyframe), and whether it is one.
    static func annexB(_ sbuf: CMSampleBuffer, hevc: Bool) -> (bytes: [UInt8], key: Bool)? {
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
            nalLenSize = appendParameterSets(fmt, hevc: hevc, into: &out, includeSets: isKey)
        }
        appendNALUnits(from: block, length: length, nalLenSize: nalLenSize, into: &out)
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
    private static func appendParameterSets(_ fmt: CMFormatDescription, hevc: Bool, into out: inout [UInt8], includeSets: Bool) -> Int {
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
                    out.append(contentsOf: UnsafeBufferPointer(start: ptr, count: size))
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

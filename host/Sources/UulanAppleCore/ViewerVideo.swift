import AVFoundation
import CoreMedia
import Foundation
import VideoToolbox

/// A 128x128 HEVC Main 4:4:4 keyframe (flat grey, made with x265) to try the decoder on.
private enum Hevc444Sample {
    static let vps: [UInt8] = [0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9e, 0x28, 0x00, 0x00, 0x03, 0x00, 0x00, 0x1e, 0xba, 0x02, 0x40]
    static let sps: [UInt8] = [0x42, 0x01, 0x01, 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9e, 0x28, 0x00, 0x00, 0x03, 0x00, 0x00, 0x1e, 0x90, 0x02, 0x04, 0x04, 0x0b, 0x2d, 0xd4, 0x92, 0x65, 0x78, 0x0b, 0x40, 0x40, 0x00, 0x00, 0x03, 0x00, 0x40, 0x00, 0x00, 0x03, 0x00, 0x42]
    static let pps: [UInt8] = [0x44, 0x01, 0xc1, 0x72, 0x86, 0x0c, 0x02, 0x24]
    static let slice: [UInt8] = [0x28, 0x01, 0xaf, 0x78, 0xeb, 0xae, 0xfb, 0xfe, 0x75, 0x57, 0xca, 0xc1, 0x71, 0x43, 0x16, 0xf5, 0xc2, 0x40, 0x91, 0x80]
}

/// Whether this Apple device decodes HEVC 4:4:4 in hardware: the sample keyframe is decoded with
/// a hardware-only decoder (what the encoder can do says nothing about the decoder).
private let hevc444SupportCache: Bool = {
    guard VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC) else { return false }
    typealias S = Hevc444Sample
    var fmt: CMFormatDescription?
    let st: OSStatus = S.vps.withUnsafeBufferPointer { v in
        S.sps.withUnsafeBufferPointer { s in
            S.pps.withUnsafeBufferPointer { p in
                CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    allocator: nil, parameterSetCount: 3,
                    parameterSetPointers: [v.baseAddress!, s.baseAddress!, p.baseAddress!],
                    parameterSetSizes: [v.count, s.count, p.count],
                    nalUnitHeaderLength: 4, extensions: nil, formatDescriptionOut: &fmt)
            }
        }
    }
    guard st == noErr, let fmt else { return false }
    var specDict: [String: Any] = [:]
    #if os(macOS)
    specDict[kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder as String] = true
    #else
    if #available(iOS 17.0, *) {
        specDict[kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder as String] = true
    }
    #endif
    let spec: CFDictionary? = specDict.isEmpty ? nil : (specDict as CFDictionary)
    var session: VTDecompressionSession?
    guard VTDecompressionSessionCreate(
        allocator: nil, formatDescription: fmt, decoderSpecification: spec, imageBufferAttributes: nil,
        outputCallback: nil, decompressionSessionOut: &session) == noErr, let session
    else { return false }
    defer { VTDecompressionSessionInvalidate(session) }

    let n = UInt32(S.slice.count)
    let au: [UInt8] = [UInt8(n >> 24), UInt8(n >> 16 & 0xFF), UInt8(n >> 8 & 0xFF), UInt8(n & 0xFF)] + S.slice
    var block: CMBlockBuffer?
    guard CMBlockBufferCreateWithMemoryBlock(
        allocator: nil, memoryBlock: nil, blockLength: au.count, blockAllocator: nil, customBlockSource: nil,
        offsetToData: 0, dataLength: au.count, flags: kCMBlockBufferAssureMemoryNowFlag, blockBufferOut: &block) == noErr,
          let block,
          au.withUnsafeBytes({ CMBlockBufferReplaceDataBytes(with: $0.baseAddress!, blockBuffer: block,
                                                             offsetIntoDestination: 0, dataLength: au.count) }) == noErr
    else { return false }
    var sample: CMSampleBuffer?
    var size = au.count
    guard CMSampleBufferCreateReady(
        allocator: nil, dataBuffer: block, formatDescription: fmt, sampleCount: 1, sampleTimingEntryCount: 0,
        sampleTimingArray: nil, sampleSizeEntryCount: 1, sampleSizeArray: &size, sampleBufferOut: &sample) == noErr,
          let sample
    else { return false }
    var decoded = false
    // Without the asynchronous flag the handler runs before this returns.
    let dst = VTDecompressionSessionDecodeFrame(session, sampleBuffer: sample, flags: [], infoFlagsOut: nil) {
        status, _, image, _, _ in decoded = status == noErr && image != nil
    }
    return dst == noErr && decoded
}()

/// Probes (and caches) whether this Apple device can show an HEVC 4:4:4 stream (hardware decoding).
public func hevc444Supported() -> Bool { hevc444SupportCache }

/// Whether this device supports hardware HEVC decoding.
public func hevcDecodeSupported() -> Bool { VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC) }

/// Annex-B access units (3- or 4-byte start codes, parameter sets in-band on keyframes)
/// -> length-prefixed CMSampleBuffers with a format description built from those parameter sets.
public final class SampleBuilder {
    public let hevc: Bool
    public let chroma444: Bool
    private let logChanges: Bool
    private var paramSets: [[UInt8]] = []
    public private(set) var format: CMVideoFormatDescription?

    /// `logChanges`: log each new stream size (not for the atlases of region updates).
    public init(hevc: Bool, chroma444: Bool = false, logChanges: Bool = true) {
        self.hevc = hevc
        self.chroma444 = chroma444
        self.logChanges = logChanges
    }

    /// NAL unit ranges (without start codes).
    public static func nalRanges(_ d: [UInt8]) -> [Range<Int>] {
        var out: [Range<Int>] = []
        var starts: [(code: Int, nal: Int)] = []
        let n = d.count
        var i = 0
        while i + 3 <= n {
            if d[i] == 0 && d[i + 1] == 0 {
                if d[i + 2] == 1 {
                    starts.append((i, i + 3)); i += 3; continue
                }
                if d[i + 2] == 0 && i + 3 < n && d[i + 3] == 1 {
                    starts.append((i, i + 4)); i += 4; continue
                }
            }
            i += 1
        }
        for (k, s) in starts.enumerated() {
            let end = k + 1 < starts.count ? starts[k + 1].code : n
            if end > s.nal { out.append(s.nal..<end) }
        }
        return out
    }

    private func nalType(_ b: UInt8) -> Int { hevc ? Int((b >> 1) & 0x3F) : Int(b & 0x1F) }
    private func isParamSet(_ t: Int) -> Bool { hevc ? (32...34).contains(t) : (t == 7 || t == 8) }
    private func isDelimiter(_ t: Int) -> Bool { hevc ? t == 35 : t == 9 }

    public func build(_ f: VideoFrame) -> CMSampleBuffer? {
        let d = f.data
        var ps: [(Int, [UInt8])] = []
        var units: [Range<Int>] = []
        for r in Self.nalRanges(d) {
            let t = nalType(d[r.lowerBound])
            if isParamSet(t) {
                ps.append((t, Array(d[r])))
            } else if !isDelimiter(t) {
                units.append(r)
            }
        }
        if !ps.isEmpty {
            // VPS < SPS < PPS (H.264: SPS 7 < PPS 8); keep the first of each kind.
            var seen = Set<Int>()
            let sets = ps.sorted { $0.0 < $1.0 }.filter { seen.insert($0.0).inserted }.map { $0.1 }
            if sets != paramSets {
                if let fmt = makeFormat(sets) {
                    format = fmt
                    paramSets = sets
                    if logChanges {
                        let dim = CMVideoFormatDescriptionGetDimensions(fmt)
                        let codec = hevc ? (chroma444 ? "HEVC 4:4:4" : "HEVC") : (chroma444 ? "H.264 4:4:4" : "H.264")
                        log("viewer: \(codec) stream \(dim.width)x\(dim.height)")
                    }
                } else {
                    log("viewer: bad parameter sets in frame \(f.id)")
                }
            }
        }
        guard let fmt = format, !units.isEmpty else { return nil }

        let total = units.reduce(0) { $0 + 4 + $1.count }
        var block: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault, memoryBlock: nil, blockLength: total, blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil, offsetToData: 0, dataLength: total, flags: kCMBlockBufferAssureMemoryNowFlag,
            blockBufferOut: &block) == noErr, let bb = block else { return nil }
        var ptr: UnsafeMutablePointer<CChar>?
        guard CMBlockBufferGetDataPointer(bb, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: nil, dataPointerOut: &ptr) == noErr,
              let base = ptr else { return nil }
        let dst = UnsafeMutableRawPointer(base)
        var off = 0
        d.withUnsafeBytes { src in
            for r in units {
                let len = UInt32(r.count).bigEndian
                withUnsafeBytes(of: len) { dst.advanced(by: off).copyMemory(from: $0.baseAddress!, byteCount: 4) }
                dst.advanced(by: off + 4).copyMemory(from: src.baseAddress! + r.lowerBound, byteCount: r.count)
                off += 4 + r.count
            }
        }

        var sb: CMSampleBuffer?
        var size = total
        guard CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault, dataBuffer: bb, formatDescription: fmt, sampleCount: 1,
            sampleTimingEntryCount: 0, sampleTimingArray: nil, sampleSizeEntryCount: 1, sampleSizeArray: &size,
            sampleBufferOut: &sb) == noErr, let sample = sb else { return nil }
        if let atts = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true),
           CFArrayGetCount(atts) > 0 {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(atts, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(dict, Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                                 Unmanaged.passUnretained(kCFBooleanTrue).toOpaque())
            if !f.key {
                CFDictionarySetValue(dict, Unmanaged.passUnretained(kCMSampleAttachmentKey_NotSync).toOpaque(),
                                     Unmanaged.passUnretained(kCFBooleanTrue).toOpaque())
            }
        }
        return sample
    }

    /// What a stream's colours are (PROTOCOL.md), whatever it says: the host's sRGB values as they are.
    /// Hosts write BT.709's transfer function; taken at its word, everything between black and white
    /// was shown too light (a grey of 128 as 139).
    private static let colours: [CFString: CFString] = [
        kCMFormatDescriptionExtension_ColorPrimaries: kCMFormatDescriptionColorPrimaries_ITU_R_709_2,
        kCMFormatDescriptionExtension_TransferFunction: kCMFormatDescriptionTransferFunction_sRGB,
        kCMFormatDescriptionExtension_YCbCrMatrix: kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2,
    ]

    private func makeFormat(_ sets: [[UInt8]]) -> CMVideoFormatDescription? {
        var fmt: CMVideoFormatDescription?
        let bufs = sets.map { Data($0) }
        let status: OSStatus = bufs.withPointers { ptrs, sizes in
            if hevc {
                return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    allocator: kCFAllocatorDefault, parameterSetCount: sets.count, parameterSetPointers: ptrs,
                    parameterSetSizes: sizes, nalUnitHeaderLength: 4, extensions: nil, formatDescriptionOut: &fmt)
            }
            return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                allocator: kCFAllocatorDefault, parameterSetCount: sets.count, parameterSetPointers: ptrs,
                parameterSetSizes: sizes, nalUnitHeaderLength: 4, formatDescriptionOut: &fmt)
        }
        guard status == noErr, let fmt else { return nil }
        // Decoded pictures and the display layer take the colours from here, not from the stream.
        var extensions = CMFormatDescriptionGetExtensions(fmt) as? [CFString: Any] ?? [:]
        extensions.merge(Self.colours) { $1 }
        let size = CMVideoFormatDescriptionGetDimensions(fmt)
        var tagged: CMVideoFormatDescription?
        guard CMVideoFormatDescriptionCreate(
            allocator: kCFAllocatorDefault, codecType: CMFormatDescriptionGetMediaSubType(fmt), width: size.width, height: size.height,
            extensions: extensions as CFDictionary, formatDescriptionOut: &tagged) == noErr else { return fmt }
        return tagged
    }
}

private extension Array where Element == Data {
    /// Stable base pointers + sizes for the C parameter-set APIs.
    func withPointers<R>(_ body: (UnsafePointer<UnsafePointer<UInt8>>, UnsafePointer<Int>) -> R) -> R {
        let copies = map { d -> UnsafeMutablePointer<UInt8> in
            let p = UnsafeMutablePointer<UInt8>.allocate(capacity: Swift.max(d.count, 1))
            d.copyBytes(to: p, count: d.count)
            return p
        }
        defer { copies.forEach { $0.deallocate() } }
        let ptrs = copies.map { UnsafePointer($0) }
        let sizes = map { $0.count }
        return ptrs.withUnsafeBufferPointer { p in sizes.withUnsafeBufferPointer { s in body(p.baseAddress!, s.baseAddress!) } }
    }
}

/// Hardware decode + display through AVSampleBufferDisplayLayer, each frame shown as soon as it
/// is decoded (no timebase). With region updates (`regions`) the frames are decoded and composed
/// here (ViewerRegions.swift) and the layer shows the composed pictures.
public final class VideoRenderer {
    public let layer = AVSampleBufferDisplayLayer()
    private let queue = DispatchQueue(label: "uulan.viewer.video", qos: .userInteractive)
    private var builder: SampleBuilder
    private var compositor: RegionCompositor?
    private var composedFormat: CMVideoFormatDescription?
    private var needKey = false
    private var requestKeyframe: () -> Void
    private let lock = NSLock()
    private var shown = 0
    private var failures = 0
    /// Frames pushed and not yet taken by the queue.
    private var waiting = 0

    /// `regions`: the stream carries region updates (ViewerInfo.regions), read with this parser.
    public init(hevc: Bool, chroma444: Bool = false, regions: RegionParser? = nil, requestKeyframe: @escaping () -> Void) {
        builder = SampleBuilder(hevc: hevc, chroma444: chroma444)
        self.requestKeyframe = requestKeyframe
        layer.videoGravity = .resizeAspect
        layer.backgroundColor = CGColor(gray: 0, alpha: 1)
        compositor = Self.makeCompositor(hevc: hevc, chroma444: chroma444, regions: regions)
    }

    private static func makeCompositor(hevc: Bool, chroma444: Bool, regions: RegionParser?) -> RegionCompositor? {
        guard let regions else { return nil }
        do {
            return try RegionCompositor(hevc: hevc, chroma444: chroma444, parser: regions)
        } catch {
            log("viewer: can't compose region updates: \(error)")
            return nil
        }
    }

    /// Any thread.
    public func push(_ f: VideoFrame) {
        lock.lock(); waiting += 1; lock.unlock()
        queue.async { [self] in
            lock.lock(); waiting -= 1; lock.unlock()
            enqueue(f)
        }
    }

    /// Frames handed to the layer since the last call.
    public func takeShown() -> (Int, Int) {
        lock.lock(); defer { shown = 0; lock.unlock() }
        return (shown, failures)
    }

    /// Resets decoder state and keyframe callback for an in-place reconnect (codec/resolution change).
    public func reset(hevc: Bool, chroma444: Bool = false, regions: RegionParser? = nil, requestKeyframe: @escaping () -> Void) {
        queue.sync {
            let removeImage = builder.hevc != hevc || builder.chroma444 != chroma444 || (compositor != nil) != (regions != nil)
            if #available(macOS 14.0, iOS 17.0, *) {
                layer.sampleBufferRenderer.flush(
                    removingDisplayedImage: removeImage,
                    completionHandler: nil)
            } else {
                if removeImage {
                    layer.flushAndRemoveImage()
                } else {
                    layer.flush()
                }
            }
            builder = SampleBuilder(hevc: hevc, chroma444: chroma444)
            compositor = Self.makeCompositor(hevc: hevc, chroma444: chroma444, regions: regions)
            composedFormat = nil
            self.requestKeyframe = requestKeyframe
            needKey = false
            lock.lock()
            shown = 0
            failures = 0
            lock.unlock()
        }
    }

    private func enqueue(_ f: VideoFrame) {
        if let compositor {
            compose(f, compositor)
            return
        }
        if #available(macOS 14.0, iOS 17.0, *) {
            let r = layer.sampleBufferRenderer
            if r.status == .failed {
                log("viewer: decoder failed (\(r.error.map { "\($0)" } ?? "?")), flushing")
                r.flush()
                needKey = true
                lock.lock(); failures += 1; lock.unlock()
                requestKeyframe()
            }
            if needKey && !f.key { return }
            guard let sb = builder.build(f) else {
                if builder.format == nil { needKey = true; requestKeyframe() }
                return
            }
            needKey = false
            r.enqueue(sb)
            lock.lock(); shown += 1; lock.unlock()
        } else {
            if layer.status == .failed {
                log("viewer: decoder failed (\(layer.error.map { "\($0)" } ?? "?")), flushing")
                layer.flush()
                needKey = true
                lock.lock(); failures += 1; lock.unlock()
                requestKeyframe()
            }
            if needKey && !f.key { return }
            guard let sb = builder.build(f) else {
                if builder.format == nil { needKey = true; requestKeyframe() }
                return
            }
            needKey = false
            layer.enqueue(sb)
            lock.lock(); shown += 1; lock.unlock()
        }
    }

    /// A frame of a region-update stream: composed, and shown unless a newer one is waiting
    /// (each still has to be composed: the next builds on it).
    private func compose(_ f: VideoFrame, _ c: RegionCompositor) {
        if needKey && !f.key { return }
        let picture: CVPixelBuffer
        do {
            picture = try c.apply(f)
        } catch {
            log("viewer: region frame \(f.id) (region=\(f.isRegion) key=\(f.key)) rejected: \(error)")
            c.invalidate()
            needKey = true
            lock.lock(); failures += 1; lock.unlock()
            requestKeyframe()
            return
        }
        needKey = false
        lock.lock(); let newer = waiting > 0; lock.unlock()
        if newer { return }
        if composedFormat.map({ !CMVideoFormatDescriptionMatchesImageBuffer($0, imageBuffer: picture) }) ?? true {
            var fmt: CMVideoFormatDescription?
            guard CMVideoFormatDescriptionCreateForImageBuffer(allocator: nil, imageBuffer: picture, formatDescriptionOut: &fmt) == noErr,
                  let fmt else { return }
            composedFormat = fmt
        }
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: .invalid, decodeTimeStamp: .invalid)
        var sample: CMSampleBuffer?
        guard CMSampleBufferCreateReadyWithImageBuffer(allocator: nil, imageBuffer: picture, formatDescription: composedFormat!,
                                                       sampleTiming: &timing, sampleBufferOut: &sample) == noErr,
              let sample else { return }
        if let atts = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true), CFArrayGetCount(atts) > 0 {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(atts, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(dict, Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                                 Unmanaged.passUnretained(kCFBooleanTrue).toOpaque())
        }
        if #available(macOS 14.0, iOS 17.0, *) {
            let r = layer.sampleBufferRenderer
            if r.status == .failed {
                log("viewer: display layer failed (\(r.error.map { "\($0)" } ?? "?")), flushing")
                r.flush()
            }
            r.enqueue(sample)
        } else {
            if layer.status == .failed {
                log("viewer: display layer failed (\(layer.error.map { "\($0)" } ?? "?")), flushing")
                layer.flush()
            }
            layer.enqueue(sample)
        }
        lock.lock(); shown += 1; lock.unlock()
    }
}

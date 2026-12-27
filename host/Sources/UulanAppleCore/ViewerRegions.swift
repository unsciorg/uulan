import CoreMedia
import CoreVideo
import Foundation
import Metal
import VideoToolbox
#if os(macOS)
import CUulan
#endif

// Region updates on an Apple viewer, as the Windows viewer composes them
// (client/src/win/regions.rs; the format is crates/core/src/regions.rs): a canvas the pictures are
// composed on, kept apart from the decoders' reference pictures. A plain picture replaces the
// canvas; a region packet moves blocks within it and pastes changed blocks from an atlas picture
// (its own decoder per atlas size, the three most recently used, as the host keeps), a few blocks
// sent inline, or a full-size picture of which only the listed blocks count.
//
// Every picture comes as NV12 whatever the canvas' chroma:
// - 4:2:0: the canvas is NV12 too, composed in YUV as the host's encoder saw the screen; the
//   display layer converts it to RGB like any plain picture.
// - 4:4:4: the canvas is BGRA. Blocks move by any number of pixels, and what is pasted is
//   converted on the way, each block by itself (full chroma packed into the atlas, or 4:2:0).
// Either way no pasted block's colour is blended with the unrelated block next to it in the atlas.
//
// Each composed picture is a new buffer (the display layer may still be showing the last one):
// the canvas before is copied into it on the GPU, then the moves (read from the canvas before)
// and the pasted blocks are drawn over it.

/// A block of a region update: from (`srcX`, `srcY`) of its picture to `x`, `y`, `w`, `h` of the
/// canvas (UulanRegionMove in uulan.h).
public struct RegionBlock: Equatable, Sendable {
    public var srcX: UInt16
    public var srcY: UInt16
    public var x: UInt16
    public var y: UInt16
    public var w: UInt16
    public var h: UInt16

    public init(srcX: UInt16, srcY: UInt16, x: UInt16, y: UInt16, w: UInt16, h: UInt16) {
        self.srcX = srcX
        self.srcY = srcY
        self.x = x
        self.y = y
        self.w = w
        self.h = h
    }
}

/// One region packet (`regions::Update`) as Rust reads it; the pictures are byte ranges of it.
public struct RegionUpdate {
    public enum Route: UInt8 {
        case moves = 2, atlas = 3, masked = 4, inline = 5
    }

    public var base: UInt32
    public var route: Route
    /// The pictures have full chroma (`Plan::packed_444`).
    public var packed444: Bool
    public var intra: Bool
    /// Route.atlas: the first picture's size.
    public var atlasW: Int
    public var atlasH: Int
    public var data: Range<Int>
    public var second: (w: Int, h: Int, intra: Bool, data: Range<Int>)?
    public var moves: [RegionBlock]
    public var copies: [RegionBlock]
    /// Copies from the first picture; the rest come from the second.
    public var firstCopies: Int
}

/// Reads region packets: Rust's parser (uulan_region_decode, uulan_region_inline).
public final class RegionParser {
    public typealias Decode = (_ bytes: [UInt8], _ w: Int, _ h: Int, _ id: UInt32) -> RegionUpdate?
    /// An inline packet's data: its NV12 picture (luma rows, then chroma rows) and size.
    public typealias Inline = (_ data: ArraySlice<UInt8>, _ w: Int, _ h: Int, _ packed444: Bool)
        -> (pixels: [UInt8], w: Int, h: Int)?

    public let decode: Decode
    public let inline: Inline

    public init(decode: @escaping Decode, inline: @escaping Inline) {
        self.decode = decode
        self.inline = inline
    }

    #if os(macOS)
    /// The Rust app's parser (CUulan). One per renderer: it isn't thread-safe.
    public static func rust() -> RegionParser {
        let cap = 8192
        let moves = UnsafeMutablePointer<UulanRegionMove>.allocate(capacity: cap)
        let copies = UnsafeMutablePointer<UulanRegionMove>.allocate(capacity: cap)
        let keep = Buffers(moves, copies)
        let block = { (m: UulanRegionMove) in RegionBlock(srcX: m.src_x, srcY: m.src_y, x: m.x, y: m.y, w: m.w, h: m.h) }
        return RegionParser(
            decode: { bytes, w, h, id in
                var u = UulanRegionUpdate()
                let ok = bytes.withUnsafeBufferPointer { b in
                    uulan_region_decode(b.baseAddress, b.count, UInt32(w), UInt32(h), id, &u, keep.moves, keep.copies, cap)
                }
                guard ok, let route = RegionUpdate.Route(rawValue: u.route) else { return nil }
                let range = { (off: UInt32, len: UInt32) in Int(off)..<Int(off) + Int(len) }
                return RegionUpdate(
                    base: u.base, route: route, packed444: u.packed_444, intra: u.intra,
                    atlasW: Int(u.atlas_w), atlasH: Int(u.atlas_h), data: range(u.data_off, u.data_len),
                    second: u.second_w == 0 ? nil
                        : (Int(u.second_w), Int(u.second_h), u.second_intra, range(u.second_off, u.second_len)),
                    moves: (0..<Int(u.n_moves)).map { block(keep.moves[$0]) },
                    copies: (0..<Int(u.n_copies)).map { block(keep.copies[$0]) },
                    firstCopies: Int(u.first_copies))
            },
            inline: { data, w, h, packed in
                // An atlas row (at most 1536 wide) of 64 rows at most, NV12.
                var out = [UInt8](repeating: 0, count: 1536 * 64 * 3 / 2)
                var (ow, oh): (UInt16, UInt16) = (0, 0)
                let ok = data.withUnsafeBufferPointer { d in
                    out.withUnsafeMutableBufferPointer { o in
                        uulan_region_inline(d.baseAddress, d.count, UInt16(w), UInt16(h), packed, o.baseAddress, o.count, &ow, &oh)
                    }
                }
                guard ok else { return nil }
                return (Array(out.prefix(Int(ow) * Int(oh) * 3 / 2)), Int(ow), Int(oh))
            })
    }

    private final class Buffers {
        let moves: UnsafeMutablePointer<UulanRegionMove>
        let copies: UnsafeMutablePointer<UulanRegionMove>
        init(_ m: UnsafeMutablePointer<UulanRegionMove>, _ c: UnsafeMutablePointer<UulanRegionMove>) {
            moves = m
            copies = c
        }
        deinit {
            moves.deallocate()
            copies.deallocate()
        }
    }
    #endif
}

/// Whether this device can compose region updates (it has a Metal GPU), of any codec it decodes.
public func regionUpdatesSupported() -> Bool { regionSupportCache }
private let regionSupportCache: Bool = screenGPU() != nil

struct RegionError: Error, CustomStringConvertible {
    let description: String
    init(_ d: String) { description = d }
}

extension VideoFrame {
    /// A region packet (`regions::Update`, "UHR…"), not an access unit (which starts with 0).
    public var isRegion: Bool { data.count >= 4 && data[0] == 0x55 && data[1] == 0x48 && data[2] == 0x52 }
}

// MARK: - decoding, one picture at a time

/// Access units in, pictures out at once (no reordering: the host sends none), as NV12
/// buffers Metal can read.
final class PictureDecoder {
    private let builder: SampleBuilder
    private var session: VTDecompressionSession?
    private var sessionFormat: CMFormatDescription?

    init(hevc: Bool, quiet: Bool) {
        builder = SampleBuilder(hevc: hevc, logChanges: !quiet)
    }

    deinit { close() }

    func close() {
        if let s = session { VTDecompressionSessionInvalidate(s) }
        session = nil
        sessionFormat = nil
    }

    func decode(_ data: ArraySlice<UInt8>, key: Bool, id: UInt32) throws -> CVPixelBuffer {
        guard let sample = builder.build(VideoFrame(id: id, key: key, data: Array(data))), let format = builder.format else {
            throw RegionError("no picture in frame \(id) (\(builder.format == nil ? "no parameter sets yet" : "empty"))")
        }
        if let s = session, sessionFormat != format, !VTDecompressionSessionCanAcceptFormatDescription(s, formatDescription: format) {
            close()
        }
        if session == nil {
            // (Without a format it picks a losslessly compressed one, which the painter can't write.)
            let attrs: [CFString: Any] = [
                kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
                kCVPixelBufferMetalCompatibilityKey: true,
            ]
            var s: VTDecompressionSession?
            let st = VTDecompressionSessionCreate(
                allocator: nil, formatDescription: format, decoderSpecification: nil,
                imageBufferAttributes: attrs as CFDictionary, outputCallback: nil, decompressionSessionOut: &s)
            guard st == noErr, let s else { throw RegionError("no \(builder.hevc ? "HEVC" : "H.264") decoder (\(st))") }
            VTSessionSetProperty(s, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
            session = s
        }
        sessionFormat = format
        var picture: CVPixelBuffer?
        var status: OSStatus = noErr
        // Without the asynchronous flag the handler runs before this returns.
        let st = VTDecompressionSessionDecodeFrame(session!, sampleBuffer: sample, flags: [], infoFlagsOut: nil) {
            s, _, image, _, _ in
            status = s
            picture = image
        }
        guard st == noErr, status == noErr, let picture else {
            close()
            throw RegionError("decoding frame \(id) failed (\(st), \(status))")
        }
        let f = CVPixelBufferGetPixelFormatType(picture)
        guard f == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange || f == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange else {
            throw RegionError("region pictures are NV12, this one is \(fourCC(f))")
        }
        return picture
    }
}

private func fourCC(_ f: OSType) -> String {
    let c = [24, 16, 8, 0].map { Character(UnicodeScalar(UInt8((f >> $0) & 0xFF))) }
    return String(c)
}

// MARK: - the canvas

/// The blocks to paste from one NV12 picture.
struct RegionPatch {
    let picture: CVPixelBuffer
    /// The picture's size as the copies see it (an atlas', the canvas').
    let w: Int
    let h: Int
    let copies: ArraySlice<RegionBlock>
    /// Full chroma (`Plan::packed_444`); else a pair of samples for 2×2 pixels.
    let packed: Bool
    /// The picture is (part of) the screen, not an atlas: what is next to a block belongs there.
    let whole: Bool
}

/// Composes frames of a region-update stream (plain pictures and region packets) into the
/// pictures to show. One thread at a time.
public final class RegionCompositor {
    /// Both peers keep reference chains for the three most recently used atlas sizes; decoders of
    /// sizes used before stay open (up to eight) so going back to one needs no new session.
    private static let maxActive = 3
    private static let maxCached = 8

    private final class Track {
        let w: Int, h: Int
        let decoder: PictureDecoder
        var ready = false
        init(_ w: Int, _ h: Int, hevc: Bool) {
            self.w = w
            self.h = h
            decoder = PictureDecoder(hevc: hevc, quiet: true)
        }
    }

    public let chroma444: Bool
    private let parser: RegionParser
    private let painter: RegionPainter
    private let hevc: Bool
    private let full: PictureDecoder
    private var tracks: [Track] = []
    private var canvas: CVPixelBuffer?
    private var canvasId: UInt32?
    private var pool: CVPixelBufferPool?
    private var poolKey: (OSType, Int, Int) = (0, 0, 0)
    /// The decoded pictures' colour tags, for the composed ones.
    private var tags: CFDictionary?
    private var upload: CVPixelBuffer?

    public init(hevc: Bool, chroma444: Bool, parser: RegionParser) throws {
        guard let painter = RegionPainter.make() else { throw RegionError("no Metal device for region updates") }
        self.hevc = hevc
        self.chroma444 = chroma444
        self.parser = parser
        self.painter = painter
        full = PictureDecoder(hevc: hevc, quiet: false)
    }

    /// After a lost or rejected frame: nothing composes until the next plain keyframe.
    public func invalidate() {
        canvasId = nil
        for t in tracks { t.ready = false }
    }

    /// The picture to show after frame `f`.
    public func apply(_ f: VideoFrame) throws -> CVPixelBuffer {
        if f.isRegion {
            return try region(f)
        }
        if f.key {
            for t in tracks { t.ready = false }
        }
        let picture = try full.decode(f.data[...], key: f.key, id: f.id)
        tags = CVBufferCopyAttachments(picture, .shouldPropagate)
        let (w, h) = (CVPixelBufferGetWidth(picture), CVPixelBufferGetHeight(picture))
        if chroma444 {
            let all = RegionBlock(srcX: 0, srcY: 0, x: 0, y: 0, w: UInt16(w), h: UInt16(h))
            let patch = RegionPatch(picture: picture, w: w, h: h, copies: [all][...], packed: false, whole: true)
            canvas = try compose(over: nil, w: w, h: h, moves: [], patches: [patch])
        } else {
            canvas = picture
        }
        canvasId = f.id
        return canvas!
    }

    private func region(_ f: VideoFrame) throws -> CVPixelBuffer {
        guard let canvas, let canvasId else { throw RegionError("region reference is unavailable") }
        let (w, h) = (CVPixelBufferGetWidth(canvas), CVPixelBufferGetHeight(canvas))
        guard let u = parser.decode(f.data, w, h, f.id) else { throw RegionError("invalid region update") }
        guard u.base == canvasId else { throw RegionError("region reference is unavailable") }
        var patches: [RegionPatch] = []
        let split = u.second == nil ? u.copies.count : u.firstCopies
        let (a, b) = (u.copies[..<split], u.copies[split...])
        switch u.route {
        case .moves:
            break
        case .inline:
            let (picture, pw, ph) = try uploadInline(f.data[u.data], w: w, h: h, packed: u.packed444)
            patches.append(RegionPatch(picture: picture, w: pw, h: ph, copies: a, packed: u.packed444, whole: false))
        case .atlas:
            let picture = try decodeAtlas(u.atlasW, u.atlasH, intra: u.intra, data: f.data[u.data], id: f.id)
            patches.append(RegionPatch(picture: picture, w: u.atlasW, h: u.atlasH, copies: a, packed: u.packed444, whole: false))
        case .masked:
            let picture = try full.decode(f.data[u.data], key: false, id: f.id)
            patches.append(RegionPatch(picture: picture, w: w, h: h, copies: a, packed: false, whole: true))
        }
        if let s = u.second {
            let picture = try decodeAtlas(s.w, s.h, intra: s.intra, data: f.data[s.data], id: f.id)
            patches.append(RegionPatch(picture: picture, w: s.w, h: s.h, copies: b, packed: u.packed444, whole: false))
        }
        if patches.contains(where: { $0.packed }) && !chroma444 {
            throw RegionError("full chroma for a 4:2:0 canvas")
        }
        let next = try compose(over: canvas, w: w, h: h, moves: u.moves, patches: patches)
        self.canvas = next
        self.canvasId = f.id
        return next
    }

    private func decodeAtlas(_ w: Int, _ h: Int, intra: Bool, data: ArraySlice<UInt8>, id: UInt32) throws -> CVPixelBuffer {
        let track: Track
        if let i = tracks.firstIndex(where: { $0.w == w && $0.h == h }) {
            if !intra && !tracks[i].ready { throw RegionError("missing atlas keyframe") }
            track = tracks.remove(at: i)
        } else {
            if !intra { throw RegionError("missing first keyframe for atlas size \(w)x\(h)") }
            if tracks.count >= Self.maxCached { tracks.removeFirst() }
            track = Track(w, h, hevc: hevc)
        }
        tracks.append(track)
        for t in tracks.dropLast(Self.maxActive) { t.ready = false }
        let picture: CVPixelBuffer
        do {
            picture = try track.decoder.decode(data, key: intra, id: id)
        } catch {
            track.ready = false
            throw error
        }
        guard CVPixelBufferGetWidth(picture) >= w, CVPixelBufferGetHeight(picture) >= h else {
            throw RegionError("decoded atlas is too small")
        }
        track.ready = true
        return picture
    }

    /// An inline packet's blocks as an NV12 picture.
    private func uploadInline(_ data: ArraySlice<UInt8>, w: Int, h: Int, packed: Bool) throws -> (CVPixelBuffer, Int, Int) {
        guard let (pixels, pw, ph) = parser.inline(data, w, h, packed) else { throw RegionError("invalid inline NV12 block") }
        if upload.map({ CVPixelBufferGetWidth($0) != pw || CVPixelBufferGetHeight($0) != ph }) ?? true {
            upload = try Self.buffer(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, pw, ph)
        }
        let pb = upload!
        CVPixelBufferLockBaseAddress(pb, [])
        defer { CVPixelBufferUnlockBaseAddress(pb, []) }
        pixels.withUnsafeBytes { src in
            for (plane, rows, offset) in [(0, ph, 0), (1, ph / 2, pw * ph)] {
                guard let base = CVPixelBufferGetBaseAddressOfPlane(pb, plane) else { continue }
                let stride = CVPixelBufferGetBytesPerRowOfPlane(pb, plane)
                for r in 0..<rows {
                    (base + r * stride).copyMemory(from: src.baseAddress! + offset + r * pw, byteCount: pw)
                }
            }
        }
        return (pb, pw, ph)
    }

    private static func buffer(_ format: OSType, _ w: Int, _ h: Int) throws -> CVPixelBuffer {
        let attrs: [CFString: Any] = [
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
            kCVPixelBufferMetalCompatibilityKey: true,
        ]
        var pb: CVPixelBuffer?
        guard CVPixelBufferCreate(nil, w, h, format, attrs as CFDictionary, &pb) == kCVReturnSuccess, let pb else {
            throw RegionError("no \(w)x\(h) picture buffer")
        }
        return pb
    }

    /// A new picture: `over` (the canvas before) with the moves, then the patches.
    private func compose(over: CVPixelBuffer?, w: Int, h: Int, moves: [RegionBlock], patches: [RegionPatch]) throws -> CVPixelBuffer {
        let format = chroma444 ? kCVPixelFormatType_32BGRA
            : (over.map(CVPixelBufferGetPixelFormatType) ?? kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange)
        if pool == nil || poolKey != (format, w, h) {
            let attrs: [CFString: Any] = [
                kCVPixelBufferPixelFormatTypeKey: format,
                kCVPixelBufferWidthKey: w,
                kCVPixelBufferHeightKey: h,
                kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
                kCVPixelBufferMetalCompatibilityKey: true,
            ]
            var p: CVPixelBufferPool?
            guard CVPixelBufferPoolCreate(nil, [kCVPixelBufferPoolMinimumBufferCountKey: 3] as CFDictionary,
                                          attrs as CFDictionary, &p) == kCVReturnSuccess else {
                throw RegionError("no \(w)x\(h) canvas pool")
            }
            pool = p
            poolKey = (format, w, h)
        }
        var next: CVPixelBuffer?
        guard CVPixelBufferPoolCreatePixelBuffer(nil, pool!, &next) == kCVReturnSuccess, let next else {
            throw RegionError("no canvas buffer")
        }
        if let tags {
            CVBufferRemoveAllAttachments(next)
            CVBufferSetAttachments(next, tags, .shouldPropagate)
            if chroma444 { CVBufferRemoveAttachment(next, kCVImageBufferYCbCrMatrixKey) }
        }
        try painter.compose(over: over, into: next, nv12: !chroma444, moves: moves, patches: patches)
        return next
    }
}

// MARK: - drawing

/// A block as the vertex shader takes it: where it goes (x, y, w, h), where it comes from, and the
/// chroma samples it may use (first and last).
private struct Quad {
    var to: (Int16, Int16, Int16, Int16)
    var from: (Int16, Int16)
    var room: (Int16, Int16, Int16, Int16)
}

private let regionShaders = """
#include <metal_stdlib>
using namespace metal;

struct Quad { packed_short4 to; packed_short2 from; packed_short4 room; };
struct Block {
    float4 at [[position]];
    int2 shift [[flat]];
    int4 room [[flat]];
};

vertex Block vs(uint corner [[vertex_id]], uint i [[instance_id]], const device Quad *quads [[buffer(0)]],
                constant float2 &size [[buffer(1)]]) {
    short4 to = short4(quads[i].to);
    short2 from = short2(quads[i].from);
    float2 p = (float2(to.xy) + float2(to.zw) * float2(corner & 1, corner >> 1)) / size;
    Block b;
    b.at = float4(p * float2(2, -2) + float2(-1, 1), 0, 1);
    b.shift = int2(from) - int2(to.xy);
    b.room = int4(short4(quads[i].room));
    return b;
}

static int2 source(Block b) { return int2(b.at.xy) + b.shift; }

// A plane as it is.
fragment float4 same(Block b [[stage_in]], texture2d<float, access::read> plane [[texture(0)]]) {
    return plane.read(uint2(source(b)));
}

// BT.709, studio range, to full-range RGB.
static float4 rgb(float y, float2 c) {
    y = (y * 255 - 16) / 219;
    c = (c * 255 - 128) / 224;
    return float4(y + 1.5748 * c.y, y - 0.187324 * c.x - 0.468124 * c.y, y + 1.8556 * c.x, 1);
}

// Plan::packed_444: Y in the upper half of the luma and Cr in the lower one, Cb in the chroma's bytes.
fragment float4 packed(Block b [[stage_in]], texture2d<float, access::read> plane [[texture(0)]],
                       texture2d<float, access::read> chroma [[texture(1)]], constant int &cr [[buffer(0)]]) {
    int2 p = source(b);
    float2 cb = chroma.read(uint2(p.x >> 1, p.y)).rg;
    return rgb(plane.read(uint2(p)).r, float2((p.x & 1) ? cb.g : cb.r, plane.read(uint2(p.x, p.y + cr)).r));
}

// 4:2:0, a sample in the middle of its 2x2 pixels: from the four nearest ones within the room.
fragment float4 halved(Block b [[stage_in]], texture2d<float, access::read> plane [[texture(0)]],
                       texture2d<float, access::read> chroma [[texture(1)]]) {
    int2 p = source(b);
    int2 near = p >> 1;
    int2 far = clamp(near + (p & 1) * 2 - 1, b.room.xy, b.room.zw);
    float2 c = (chroma.read(uint2(near)).rg * 9 + chroma.read(uint2(far)).rg
        + (chroma.read(uint2(near.x, far.y)).rg + chroma.read(uint2(far.x, near.y)).rg) * 3) / 16;
    return rgb(plane.read(uint2(p)).r, c);
}
"""

/// Draws lists of blocks, each list in one go.
final class RegionPainter {
    private let device: MTLDevice
    private let queue: MTLCommandQueue
    private let cache: CVMetalTextureCache
    private let same: [MTLPixelFormat: MTLRenderPipelineState]
    private let packed: MTLRenderPipelineState
    private let halved: MTLRenderPipelineState

    static func make() -> RegionPainter? {
        do {
            return try RegionPainter()
        } catch {
            log("viewer: region painter unavailable: \(error)")
            return nil
        }
    }

    private init() throws {
        guard let device = screenGPU(), let queue = device.makeCommandQueue() else {
            throw RegionError("no Metal device")
        }
        var cache: CVMetalTextureCache?
        guard CVMetalTextureCacheCreate(nil, nil, device, nil, &cache) == kCVReturnSuccess, let cache else {
            throw RegionError("no Metal texture cache")
        }
        let library = try device.makeLibrary(source: regionShaders, options: nil)
        let vs = library.makeFunction(name: "vs")
        func pipeline(_ fragment: String, _ format: MTLPixelFormat) throws -> MTLRenderPipelineState {
            let d = MTLRenderPipelineDescriptor()
            d.vertexFunction = vs
            d.fragmentFunction = library.makeFunction(name: fragment)
            d.colorAttachments[0].pixelFormat = format
            return try device.makeRenderPipelineState(descriptor: d)
        }
        var same: [MTLPixelFormat: MTLRenderPipelineState] = [:]
        for f in [MTLPixelFormat.r8Unorm, .rg8Unorm, .bgra8Unorm] {
            same[f] = try pipeline("same", f)
        }
        self.device = device
        self.queue = queue
        self.cache = cache
        self.same = same
        packed = try pipeline("packed", .bgra8Unorm)
        halved = try pipeline("halved", .bgra8Unorm)
    }

    /// Plane `plane` of `pb` as a texture (kept in `keep` until the GPU is done with it).
    private func texture(_ pb: CVPixelBuffer, _ plane: Int, _ format: MTLPixelFormat, _ keep: inout [CVMetalTexture]) throws -> MTLTexture {
        let planar = CVPixelBufferIsPlanar(pb)
        let w = planar ? CVPixelBufferGetWidthOfPlane(pb, plane) : CVPixelBufferGetWidth(pb)
        let h = planar ? CVPixelBufferGetHeightOfPlane(pb, plane) : CVPixelBufferGetHeight(pb)
        let usage = MTLTextureUsage([.shaderRead, .renderTarget]).rawValue
        let attrs = [kCVMetalTextureUsage: usage] as CFDictionary
        var t: CVMetalTexture?
        guard CVMetalTextureCacheCreateTextureFromImage(nil, cache, pb, attrs, format, w, h, plane, &t) == kCVReturnSuccess,
              let t, let texture = CVMetalTextureGetTexture(t) else {
            throw RegionError("no texture for plane \(plane) of a \(w)x\(h) picture")
        }
        keep.append(t)
        return texture
    }

    /// `into` = `over` (when given), the moves read from it, then the patches. Waits for the GPU.
    func compose(over: CVPixelBuffer?, into: CVPixelBuffer, nv12: Bool, moves: [RegionBlock], patches: [RegionPatch]) throws {
        var keep: [CVMetalTexture] = []
        let planes: [(Int, MTLPixelFormat)] = nv12 ? [(0, .r8Unorm), (1, .rg8Unorm)] : [(0, .bgra8Unorm)]
        let targets = try planes.map { try texture(into, $0.0, $0.1, &keep) }
        let sources = try over.map { o in try planes.map { try texture(o, $0.0, $0.1, &keep) } }
        guard let cmd = queue.makeCommandBuffer() else { throw RegionError("no command buffer") }
        if let sources, let blit = cmd.makeBlitCommandEncoder() {
            for (s, t) in zip(sources, targets) {
                let size = MTLSize(width: min(s.width, t.width), height: min(s.height, t.height), depth: 1)
                blit.copy(from: s, sourceSlice: 0, sourceLevel: 0, sourceOrigin: MTLOrigin(), sourceSize: size,
                          to: t, destinationSlice: 0, destinationLevel: 0, destinationOrigin: MTLOrigin())
            }
            blit.endEncoding()
        }
        // Each picture's planes, made once.
        var pictures: [ObjectIdentifier: (MTLTexture, MTLTexture)] = [:]
        func planesOf(_ pb: CVPixelBuffer) throws -> (MTLTexture, MTLTexture) {
            if let p = pictures[ObjectIdentifier(pb)] { return p }
            let p = (try texture(pb, 0, .r8Unorm, &keep), try texture(pb, 1, .rg8Unorm, &keep))
            pictures[ObjectIdentifier(pb)] = p
            return p
        }
        for (i, target) in targets.enumerated() {
            let pass = MTLRenderPassDescriptor()
            pass.colorAttachments[0].texture = target
            pass.colorAttachments[0].loadAction = over == nil ? .dontCare : .load
            pass.colorAttachments[0].storeAction = .store
            guard let enc = cmd.makeRenderCommandEncoder(descriptor: pass) else { throw RegionError("no render encoder") }
            var size = SIMD2<Float>(Float(target.width), Float(target.height))
            enc.setViewport(MTLViewport(originX: 0, originY: 0, width: Double(target.width), height: Double(target.height),
                                        znear: 0, zfar: 1))
            enc.setVertexBytes(&size, length: MemoryLayout<SIMD2<Float>>.size, index: 1)
            let format = planes[i].1
            // NV12 planes: the chroma at half the coordinates (a move by an odd number of pixels
            // takes the chroma of the even sample pair, as the host expects).
            let shift = nv12 ? i : 0
            func quads(_ blocks: some Collection<RegionBlock>, room: (RegionBlock) -> (Int16, Int16, Int16, Int16)) -> [Quad] {
                blocks.map { m in
                    Quad(to: (Int16(m.x >> shift), Int16(m.y >> shift), Int16(m.w >> shift), Int16(m.h >> shift)),
                         from: (Int16(m.srcX >> shift), Int16(m.srcY >> shift)), room: room(m))
                }
            }
            let noRoom = { (_: RegionBlock) in (Int16(0), Int16(0), Int16(0), Int16(0)) }
            if let sources, !moves.isEmpty {
                enc.setRenderPipelineState(same[format]!)
                enc.setFragmentTexture(sources[i], index: 0)
                try draw(enc, quads(moves, room: noRoom))
            }
            for p in patches where !p.copies.isEmpty {
                let (luma, chroma) = try planesOf(p.picture)
                if nv12 {
                    enc.setRenderPipelineState(same[format]!)
                    enc.setFragmentTexture(i == 0 ? luma : chroma, index: 0)
                    try draw(enc, quads(p.copies, room: noRoom))
                    continue
                }
                enc.setRenderPipelineState(p.packed ? packed : halved)
                enc.setFragmentTexture(luma, index: 0)
                enc.setFragmentTexture(chroma, index: 1)
                var cr = Int32(p.h / 2)
                enc.setFragmentBytes(&cr, length: 4, index: 0)
                try draw(enc, quads(p.copies) { m in
                    let (x, y, w, h) = p.whole ? (0, 0, p.w, p.h) : (Int(m.srcX), Int(m.srcY), Int(m.w), Int(m.h))
                    return (Int16(x >> 1), Int16(y >> 1), Int16((x + w - 1) >> 1), Int16((y + h - 1) >> 1))
                })
            }
            enc.endEncoding()
        }
        cmd.commit()
        cmd.waitUntilCompleted()
        withExtendedLifetime(keep) {}
        if cmd.status != .completed {
            throw RegionError("composing failed: \(cmd.error.map { "\($0)" } ?? "status \(cmd.status.rawValue)")")
        }
    }

    private func draw(_ enc: MTLRenderCommandEncoder, _ quads: [Quad]) throws {
        guard !quads.isEmpty else { return }
        let length = quads.count * MemoryLayout<Quad>.stride
        if length <= 4096 {
            quads.withUnsafeBytes { enc.setVertexBytes($0.baseAddress!, length: length, index: 0) }
        } else {
            guard let buffer = quads.withUnsafeBytes({ device.makeBuffer(bytes: $0.baseAddress!, length: length, options: .storageModeShared) }) else {
                throw RegionError("no buffer for \(quads.count) blocks")
            }
            enc.setVertexBuffer(buffer, offset: 0, index: 0)
        }
        enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4, instanceCount: quads.count)
    }
}

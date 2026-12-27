import CoreVideo
import XCTest
@testable import UulanAppleCore

/// The Metal painter of region updates against the pixels the host meant, as the Windows viewer's
/// GPU tests do (client/src/win/regions.rs).
final class RegionComposeTests: XCTestCase {
    private var painter: RegionPainter!

    override func setUpWithError() throws {
        painter = try XCTUnwrap(RegionPainter.make(), "needs a Metal GPU")
    }

    // MARK: pictures

    private func nv12(_ w: Int, _ h: Int, luma: (Int, Int) -> UInt8, chroma: (Int, Int) -> (UInt8, UInt8)) throws -> CVPixelBuffer {
        let pb = try buffer(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, w, h)
        CVPixelBufferLockBaseAddress(pb, [])
        defer { CVPixelBufferUnlockBaseAddress(pb, []) }
        let y = CVPixelBufferGetBaseAddressOfPlane(pb, 0)!.assumingMemoryBound(to: UInt8.self)
        let ys = CVPixelBufferGetBytesPerRowOfPlane(pb, 0)
        for r in 0..<h { for c in 0..<w { y[r * ys + c] = luma(c, r) } }
        let uv = CVPixelBufferGetBaseAddressOfPlane(pb, 1)!.assumingMemoryBound(to: UInt8.self)
        let uvs = CVPixelBufferGetBytesPerRowOfPlane(pb, 1)
        for r in 0..<h / 2 {
            for c in 0..<w / 2 {
                let (u, v) = chroma(c, r)
                uv[r * uvs + 2 * c] = u
                uv[r * uvs + 2 * c + 1] = v
            }
        }
        return pb
    }

    private func buffer(_ format: OSType, _ w: Int, _ h: Int) throws -> CVPixelBuffer {
        let attrs: [CFString: Any] = [
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
            kCVPixelBufferMetalCompatibilityKey: true,
        ]
        var pb: CVPixelBuffer?
        XCTAssertEqual(CVPixelBufferCreate(nil, w, h, format, attrs as CFDictionary, &pb), kCVReturnSuccess)
        return try XCTUnwrap(pb)
    }

    /// Planes as tight rows: NV12 luma then chroma, or BGRA.
    private func bytes(_ pb: CVPixelBuffer) -> [UInt8] {
        CVPixelBufferLockBaseAddress(pb, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pb, .readOnly) }
        var out: [UInt8] = []
        let planes = CVPixelBufferIsPlanar(pb) ? CVPixelBufferGetPlaneCount(pb) : 1
        for p in 0..<planes {
            let planar = CVPixelBufferIsPlanar(pb)
            let base = (planar ? CVPixelBufferGetBaseAddressOfPlane(pb, p) : CVPixelBufferGetBaseAddress(pb))!
                .assumingMemoryBound(to: UInt8.self)
            let stride = planar ? CVPixelBufferGetBytesPerRowOfPlane(pb, p) : CVPixelBufferGetBytesPerRow(pb)
            let rows = planar ? CVPixelBufferGetHeightOfPlane(pb, p) : CVPixelBufferGetHeight(pb)
            let width = planar ? CVPixelBufferGetWidthOfPlane(pb, p) * (p == 0 ? 1 : 2) : CVPixelBufferGetWidth(pb) * 4
            for r in 0..<rows { out.append(contentsOf: UnsafeBufferPointer(start: base + r * stride, count: width)) }
        }
        return out
    }

    private func canvas(_ format: OSType, _ w: Int, _ h: Int) throws -> CVPixelBuffer { try buffer(format, w, h) }

    /// BT.709, studio range, as the host captures.
    private func bgra(_ y: UInt8, _ u: UInt8, _ v: UInt8) -> [UInt8] {
        let l = (Double(y) - 16) / 219
        let (cb, cr) = ((Double(u) - 128) / 224, (Double(v) - 128) / 224)
        return [l + 1.8556 * cb, l - 0.187324 * cb - 0.468124 * cr, l + 1.5748 * cr, 1]
            .map { UInt8(max(0, min(255, ($0 * 255).rounded()))) }
    }

    private func block(_ sx: Int, _ sy: Int, _ x: Int, _ y: Int, _ w: Int, _ h: Int) -> RegionBlock {
        RegionBlock(srcX: UInt16(sx), srcY: UInt16(sy), x: UInt16(x), y: UInt16(y), w: UInt16(w), h: UInt16(h))
    }

    // MARK: 4:2:0

    // Converting the atlas to RGB before pasting blended each block's colour with the block next
    // to it there (Windows, 2026-12-14): here the NV12 canvas takes the atlas' samples as they are.
    func testNV12CanvasTakesExactlyThePixelsTheHostSaw() throws {
        let (w, h) = (1280, 720)
        let screen = try nv12(w, h, luma: { x, y in UInt8(16 + (x * 5 + y * 3) % 200) },
                              chroma: { x, y in (UInt8(64 + (x * 7 + y) % 128), UInt8(64 + (x + y * 5) % 128)) })
        // A flat block next to a red one in the atlas, each pasted far from the other.
        let atlas = try nv12(256, 192, luma: { x, _ in x < 16 ? 120 : 82 }, chroma: { x, _ in x < 8 ? (140, 110) : (90, 240) })
        let next = try canvas(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, w, h)
        let copies = [block(0, 0, 96, 96, 16, 16), block(16, 0, 640, 320, 16, 16)]
        try painter.compose(over: screen, into: next, nv12: true, moves: [],
                            patches: [RegionPatch(picture: atlas, w: 256, h: 192, copies: copies[...], packed: false, whole: false)])
        var want = bytes(screen)
        for (x0, y0, l, u, v) in [(96, 96, UInt8(120), UInt8(140), UInt8(110)), (640, 320, 82, 90, 240)] {
            for r in y0..<y0 + 16 { for c in x0..<x0 + 16 { want[r * w + c] = l } }
            for r in y0 / 2..<y0 / 2 + 8 {
                for c in stride(from: x0, to: x0 + 16, by: 2) {
                    want[w * h + r * w + c] = u
                    want[w * h + r * w + c + 1] = v
                }
            }
        }
        XCTAssert(bytes(next) == want, "pasted blocks differ")

        // Moves by an odd and by an even number of pixels, both read from the canvas before:
        // the luma exactly, the chroma from the even sample pair.
        let moves = [block(259, 405, 256, 400, 64, 64), block(520, 386, 512, 400, 64, 64)]
        let moved = try canvas(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, w, h)
        try painter.compose(over: next, into: moved, nv12: true, moves: moves, patches: [])
        let before = want
        for m in moves {
            let (dx, dy, sx, sy) = (Int(m.x), Int(m.y), Int(m.srcX), Int(m.srcY))
            for r in 0..<64 {
                want.replaceSubrange((dy + r) * w + dx..<(dy + r) * w + dx + 64, with: before[(sy + r) * w + sx..<(sy + r) * w + sx + 64])
            }
            for r in 0..<32 {
                let to = w * h + (dy / 2 + r) * w + dx, from = w * h + (sy / 2 + r) * w + (sx & ~1)
                want.replaceSubrange(to..<to + 64, with: before[from..<from + 64])
            }
        }
        let got = bytes(moved)
        XCTAssert(got == want, "moved pixels differ first at byte \(String(describing: zip(got, want).enumerated().first { $0.1.0 != $0.1.1 }?.offset))")
    }

    // MARK: 4:4:4

    func testFullChromaCanvasShowsEveryPixelsColour() throws {
        let (w, h) = (1280, 720)
        // Every pixel another colour than the ones next to it.
        let colour = { (x: Int, y: Int) -> (UInt8, UInt8, UInt8) in
            (UInt8(60 + (x * 37 + y * 11) % 120), UInt8(90 + (x * 53 + y * 29) % 76), UInt8(90 + (x * 17 + y * 71) % 76))
        }
        let close = { (a: ArraySlice<UInt8>, b: [UInt8]) in zip(a, b).allSatisfy { abs(Int($0) - Int($1)) <= 1 } }
        func check(_ pb: CVPixelBuffer, _ want: [[UInt8]], _ what: String) {
            let got = bytes(pb)
            let wrong = (0..<w * h).first { !close(got[4 * $0..<4 * $0 + 4], want[$0]) }
            XCTAssertNil(wrong, "\(what): pixel \(wrong.map { ($0 % w, $0 / w, Array(got[4 * $0..<4 * $0 + 4]), want[$0]) } as Any)")
        }

        // A whole picture: converted, every pixel.
        let gray = try nv12(w, h, luma: { _, _ in 100 }, chroma: { _, _ in (128, 128) })
        let first = try canvas(kCVPixelFormatType_32BGRA, w, h)
        try painter.compose(over: nil, into: first, nv12: false, moves: [],
                            patches: [RegionPatch(picture: gray, w: w, h: h, copies: [block(0, 0, 0, 0, w, h)][...], packed: false, whole: true)])
        var want = [[UInt8]](repeating: bgra(100, 128, 128), count: w * h)
        check(first, want, "a whole picture")

        // Full chroma packed in an atlas (Plan::packed_444): Y in the upper half of the luma, Cr in
        // the lower one, Cb in the chroma's bytes. Each pixel its own, at the edges of blocks too.
        let (aw, ah) = (256, 192)
        let sources = [(96, 96), (640, 320)]
        func atlasPixel(_ x: Int, _ y: Int) -> (Int, Int)? {
            guard y < 16, x < 32 else { return nil }
            let (sx, sy) = sources[x / 16]
            return (sx + x % 16, sy + y)
        }
        let packed = try nv12(aw, ah, luma: { x, y in
            if y < ah / 2 { return atlasPixel(x, y).map { colour($0.0, $0.1).0 } ?? 16 }
            return atlasPixel(x, y - ah / 2).map { colour($0.0, $0.1).2 } ?? 128
        }, chroma: { cx, y in
            (atlasPixel(2 * cx, y).map { colour($0.0, $0.1).1 } ?? 128, atlasPixel(2 * cx + 1, y).map { colour($0.0, $0.1).1 } ?? 128)
        })
        let copies = [block(0, 0, 96, 96, 16, 16), block(16, 0, 640, 320, 16, 16)]
        let second = try canvas(kCVPixelFormatType_32BGRA, w, h)
        try painter.compose(over: first, into: second, nv12: false, moves: [],
                            patches: [RegionPatch(picture: packed, w: aw, h: ah, copies: copies[...], packed: true, whole: false)])
        for (x0, y0) in sources {
            for y in y0..<y0 + 16 { for x in x0..<x0 + 16 { let c = colour(x, y); want[y * w + x] = bgra(c.0, c.1, c.2) } }
        }
        check(second, want, "full chroma")

        // Moved by any number of pixels, all from the canvas as it was before.
        let before = bytes(second)
        let moves = [block(91, 93, 400, 400, 32, 32), block(401, 400, 88, 88, 32, 32)]
        let third = try canvas(kCVPixelFormatType_32BGRA, w, h)
        try painter.compose(over: second, into: third, nv12: false, moves: moves, patches: [])
        var moved = before
        for m in moves {
            for r in 0..<Int(m.h) {
                let to = 4 * ((Int(m.y) + r) * w + Int(m.x)), from = 4 * ((Int(m.srcY) + r) * w + Int(m.srcX))
                moved.replaceSubrange(to..<to + 4 * Int(m.w), with: before[from..<from + 4 * Int(m.w)])
            }
        }
        XCTAssert(bytes(third) == moved, "moved pixels differ")

        // Half chroma: blocks of one colour each, side by side in the atlas, don't blend.
        let colours: [(UInt8, UInt8, UInt8)] = [(120, 140, 110), (82, 90, 240)]
        let half = try nv12(aw, ah, luma: { x, y in y < 16 && x < 32 ? colours[x / 16].0 : 16 },
                            chroma: { cx, y in y < 8 && cx < 16 ? (colours[cx / 8].1, colours[cx / 8].2) : (128, 128) })
        let fourth = try canvas(kCVPixelFormatType_32BGRA, w, h)
        let spots = [(200, 200), (800, 200)]
        try painter.compose(over: third, into: fourth, nv12: false, moves: [],
                            patches: [RegionPatch(picture: half, w: aw, h: ah,
                                                  copies: [block(0, 0, 200, 200, 16, 16), block(16, 0, 800, 200, 16, 16)][...],
                                                  packed: false, whole: false)])
        want = moved.indices.filter { $0 % 4 == 0 }.map { Array(moved[$0..<$0 + 4]) }
        for (c, (x0, y0)) in zip(colours, spots) {
            for y in y0..<y0 + 16 { for x in x0..<x0 + 16 { want[y * w + x] = bgra(c.0, c.1, c.2) } }
        }
        check(fourth, want, "half chroma")
    }
}

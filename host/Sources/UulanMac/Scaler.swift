import CoreVideo
import Foundation
import Metal
import UulanAppleCore

/// Shrinks captured 4:2:0 frames to the stream size with area averaging on the GPU.
/// ScreenCaptureKit's own scaling is cheap but soft and aliased on HiDPI text; capturing at full
/// size and averaging here keeps a window-sized stream about as crisp as scaling on the client,
/// while the encoder still only sees the small picture.
final class Downscaler {
    /// --fast-scale: scale in ScreenCaptureKit instead (no extra latency, softer text).
    static var fastScale = false
    private static let shader = """
    #include <metal_stdlib>
    using namespace metal;
    // Each output texel averages an n x n grid of bilinear taps spread over its footprint in the
    // source; every tap already blends 2x2 texels, so n = ceil(ratio / 2) covers the whole area.
    kernel void area(texture2d<float, access::sample> src [[texture(0)]],
                     texture2d<float, access::write> dst [[texture(1)]],
                     constant int &n [[buffer(0)]],
                     uint2 gid [[thread_position_in_grid]]) {
        if (gid.x >= dst.get_width() || gid.y >= dst.get_height()) return;
        constexpr sampler s(coord::normalized, filter::linear, address::clamp_to_edge);
        float2 inv = 1.0 / float2(dst.get_width(), dst.get_height());
        float2 origin = float2(gid) * inv;
        float step = 1.0 / float(n);
        float4 acc = 0;
        for (int j = 0; j < n; j++) {
            for (int i = 0; i < n; i++) {
                acc += src.sample(s, origin + (float2(i, j) + 0.5) * step * inv);
            }
        }
        dst.write(acc / float(n * n), gid);
    }
    """

    private let lock = NSLock()
    private let device: MTLDevice
    private let queue: MTLCommandQueue
    private let pipeline: MTLComputePipelineState
    private var cache: CVMetalTextureCache?
    private var pool: CVPixelBufferPool?
    private var poolSize = (0, 0)
    private var dbgSum: UInt64 = 0
    private var dbgN = 0
    private var dbgGpu = 0.0
    private let debug = ProcessInfo.processInfo.environment["UULAN_SCALER_DEBUG"] != nil

    init?() {
        guard let dev = screenGPU(), let q = dev.makeCommandQueue() else { return nil }
        do {
            let lib = try dev.makeLibrary(source: Self.shader, options: nil)
            guard let fn = lib.makeFunction(name: "area") else { return nil }
            pipeline = try dev.makeComputePipelineState(function: fn)
        } catch {
            log("scaler: Metal setup failed: \(error)")
            return nil
        }
        device = dev
        queue = q
        CVMetalTextureCacheCreate(nil, nil, dev, nil, &cache)
        if cache == nil { return nil }
    }

    private func texture(_ pb: CVPixelBuffer, plane: Int, format: MTLPixelFormat) -> CVMetalTexture? {
        guard let cache = cache else { return nil }
        var t: CVMetalTexture?
        CVMetalTextureCacheCreateTextureFromImage(nil, cache, pb, nil, format,
                                                  CVPixelBufferGetWidthOfPlane(pb, plane),
                                                  CVPixelBufferGetHeightOfPlane(pb, plane), plane, &t)
        return t
    }

    func scale(_ src: CVPixelBuffer, width: Int, height: Int) -> CVPixelBuffer? {
        lock.lock(); defer { lock.unlock() }
        if pool == nil || poolSize != (width, height) {
            let attrs: [String: Any] = [
                kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                kCVPixelBufferWidthKey as String: width,
                kCVPixelBufferHeightKey as String: height,
                kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any],
                kCVPixelBufferMetalCompatibilityKey as String: true,
            ]
            var p: CVPixelBufferPool?
            CVPixelBufferPoolCreate(nil, [kCVPixelBufferPoolMinimumBufferCountKey as String: 4] as CFDictionary,
                                    attrs as CFDictionary, &p)
            pool = p
            poolSize = (width, height)
        }
        guard let pool = pool else { return nil }
        var out: CVPixelBuffer?
        guard CVPixelBufferPoolCreatePixelBuffer(nil, pool, &out) == kCVReturnSuccess, let dst = out else { return nil }
        CVBufferPropagateAttachments(src, dst)
        let t0 = Clock.nowUs()
        guard let sy = texture(src, plane: 0, format: .r8Unorm), let sc = texture(src, plane: 1, format: .rg8Unorm),
              let dy = texture(dst, plane: 0, format: .r8Unorm), let dc = texture(dst, plane: 1, format: .rg8Unorm),
              let sY = CVMetalTextureGetTexture(sy), let sC = CVMetalTextureGetTexture(sc),
              let dY = CVMetalTextureGetTexture(dy), let dC = CVMetalTextureGetTexture(dc),
              let cb = queue.makeCommandBuffer(), let enc = cb.makeComputeCommandEncoder() else { return nil }
        enc.setComputePipelineState(pipeline)
        let ratio = Double(CVPixelBufferGetWidth(src)) / Double(max(1, width))
        var n = Int32(max(1, min(4, Int((ratio / 2).rounded(.up)))))
        enc.setBytes(&n, length: 4, index: 0)
        for (s, d) in [(sY, dY), (sC, dC)] {
            enc.setTexture(s, index: 0)
            enc.setTexture(d, index: 1)
            let tg = MTLSize(width: 16, height: 16, depth: 1)
            let grid = MTLSize(width: (d.width + 15) / 16, height: (d.height + 15) / 16, depth: 1)
            enc.dispatchThreadgroups(grid, threadsPerThreadgroup: tg)
        }
        enc.endEncoding()
        cb.addCompletedHandler { [self] cb in
            // The pictures and their textures stay alive until the GPU is done. (Never `lock` here:
            // held while waiting below, for word that comes after this handler returns.)
            withExtendedLifetime((src, dst, sy, sc, dy, dc)) {}
            if let error = cb.error { log("scaler: \(error)") }
            if debug { debugLog(cb, since: t0) }
        }
        cb.commit()
        // Not until it is done: from here on the encoder waits for the GPU's writes by itself. (Not
        // before: now and then it encodes what the buffer held.)
        #if arch(x86_64)
        // On an Intel Mac the encoder may be another chip.
        cb.waitUntilCompleted()
        #else
        cb.waitUntilScheduled()
        #endif
        return dst
    }

    private func debugLog(_ cb: MTLCommandBuffer, since t0: UInt64) {
        // Metal calls the handlers one at a time.
        dbgSum &+= Clock.nowUs() &- t0; dbgN += 1
        dbgGpu += (cb.gpuEndTime - cb.gpuStartTime) * 1e6
        if dbgN == 100 { log("scaler: avg \(dbgSum / 100) us, gpu \(Int(dbgGpu / 100)) us"); dbgSum = 0; dbgN = 0; dbgGpu = 0 }
    }
}

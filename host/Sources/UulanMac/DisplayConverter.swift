import CoreVideo
import Foundation
import IOSurface
import Metal
import UulanAppleCore

/// CGDisplayStream's 8-bit YUV output rounds a translucent dark gradient to large
/// uniform patches. Keep RGB at display precision until the last step. Use the same
/// rounding pattern at every refresh so a still screen stays byte-for-byte still.
final class DisplayConverter {
    private static let shader = """
    #include <metal_stdlib>
    using namespace metal;

    // One threshold from each quartile per 2x2 cell. For every flat shade,
    // translating this pattern changes at most 10 of 16 samples (the 5/8
    // limit in regions::Noise). A shifted checkerboard can change all 16.
    float threshold(uint2 p) {
        constexpr float ranks[16] = {
             8, 12, 15,  2,
             5,  3,  6, 10,
            13,  0, 11,  1,
             7,  9, 14,  4
        };
        return (ranks[(p.y & 3) * 4 + (p.x & 3)] - 7.5f) / 16;
    }

    kernel void nv12(texture2d<float, access::read> rgb [[texture(0)]],
                     texture2d<float, access::write> y [[texture(1)]],
                     texture2d<float, access::write> uv [[texture(2)]],
                     uint2 p [[thread_position_in_grid]]) {
        if (p.x >= uv.get_width() || p.y >= uv.get_height()) return;
        constexpr float3 weights = float3(0.2126f, 0.7152f, 0.0722f);
        float2 chroma = 0;
        for (uint i = 0; i < 4; ++i) {
            uint2 q = p * 2 + uint2(i & 1, i >> 1);
            float3 c = rgb.read(q).rgb;
            float luma = dot(c, weights);
            y.write(float4((16 + 219 * luma + threshold(q)) / 255), q);
            chroma += c.br - luma;
        }
        // BT.709 video range. Average the four pixels before rounding Cb and Cr.
        float2 codes = 128 + chroma * (28 / (1 - weights.br));
        uv.write(float4((codes + threshold(p)) / 255, 0, 0), p);
    }
    """

    private static let pipeline: MTLComputePipelineState? = {
        guard let device = screenGPU() else { return nil }
        do {
            let library = try device.makeLibrary(source: shader, options: nil)
            guard let fn = library.makeFunction(name: "nv12") else { return nil }
            return try device.makeComputePipelineState(function: fn)
        } catch {
            log("capture: RGB conversion unavailable: \(error)")
            return nil
        }
    }()

    private let compute: MTLComputePipelineState
    private let queue: MTLCommandQueue
    private let pool: CVPixelBufferPool
    private let input, luma, chroma: MTLTextureDescriptor

    init?(width: Int, height: Int) {
        guard width.isMultiple(of: 2), height.isMultiple(of: 2),
              let compute = Self.pipeline, let queue = compute.device.makeCommandQueue() else { return nil }
        self.compute = compute
        self.queue = queue
        let attrs: [String: Any] = [
            kCVPixelBufferWidthKey as String: width, kCVPixelBufferHeightKey as String: height,
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferMetalCompatibilityKey as String: true,
            kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any],
        ]
        var p: CVPixelBufferPool?
        guard CVPixelBufferPoolCreate(nil, nil, attrs as CFDictionary, &p) == kCVReturnSuccess, let p else { return nil }
        pool = p
        func descriptor(_ format: MTLPixelFormat, _ w: Int, _ h: Int, _ usage: MTLTextureUsage) -> MTLTextureDescriptor {
            let d = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: format, width: w, height: h, mipmapped: false)
            #if arch(x86_64)
            d.storageMode = .managed
            #else
            d.storageMode = .shared
            #endif
            d.usage = usage
            return d
        }
        input = descriptor(.bgr10a2Unorm, width, height, .shaderRead)
        luma = descriptor(.r8Unorm, width, height, .shaderWrite)
        chroma = descriptor(.rg8Unorm, width / 2, height / 2, .shaderWrite)
    }

    func convert(_ source: IOSurfaceRef) -> CVPixelBuffer? {
        let device = compute.device
        var out: CVPixelBuffer?
        guard IOSurfaceGetPixelFormat(source) == kCVPixelFormatType_ARGB2101010LEPacked,
              IOSurfaceGetWidth(source) == input.width, IOSurfaceGetHeight(source) == input.height,
              CVPixelBufferPoolCreatePixelBuffer(nil, pool, &out) == kCVReturnSuccess, let out,
              let dst = CVPixelBufferGetIOSurface(out)?.takeUnretainedValue(),
              let rgb = device.makeTexture(descriptor: input, iosurface: source, plane: 0),
              let y = device.makeTexture(descriptor: luma, iosurface: dst, plane: 0),
              let uv = device.makeTexture(descriptor: chroma, iosurface: dst, plane: 1),
              let command = queue.makeCommandBuffer(), let encoder = command.makeComputeCommandEncoder() else { return nil }
        encoder.setComputePipelineState(compute)
        encoder.setTexture(rgb, index: 0)
        encoder.setTexture(y, index: 1)
        encoder.setTexture(uv, index: 2)
        encoder.dispatchThreadgroups(MTLSize(width: (uv.width + 15) / 16, height: (uv.height + 15) / 16, depth: 1),
                                     threadsPerThreadgroup: MTLSize(width: 16, height: 16, depth: 1))
        encoder.endEncoding()
        command.commit()
        // CoreGraphics can recycle the source when the callback returns. Region
        // comparison reads the output on the CPU as soon as we hand it over.
        command.waitUntilCompleted()
        return command.status == .completed ? out : nil
    }
}

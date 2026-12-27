import AppKit
import Foundation
import UulanAppleCore

/// Polls the system cursor shape and pushes changes to the client, which draws it
/// locally. The cursor itself therefore has zero network latency.
final class CursorMonitor {
    private var timer: Timer?
    private var lastId: UInt32 = 0
    private var sent: Set<UInt32> = []
    private var scale: Double
    private let send: (_ type: UInt8, _ payload: [UInt8]) -> Void
    private let lock = NSLock()
    private var stopped = false

    /// `scale` = cursor pixels per display point: the stream's, so that it matches the video, or more
    /// for a viewer that wants it in full detail.
    init(scale: Double, send: @escaping (_ type: UInt8, _ payload: [UInt8]) -> Void) {
        self.scale = scale
        self.send = send
    }

    private func state() -> (stopped: Bool, scale: Double) {
        lock.lock()
        defer { lock.unlock() }
        return (stopped, scale)
    }

    /// Updates the scale after a stream resize and pushes a re-scaled cursor.
    func updateScale(_ newScale: Double) {
        guard newScale.isFinite, newScale > 0 else { return }
        lock.lock()
        let shouldPoll = !stopped && newScale != scale
        if shouldPoll { scale = newScale }
        lock.unlock()
        if shouldPoll {
            DispatchQueue.main.async { [weak self] in self?.poll() }
        }
    }

    func start() {
        DispatchQueue.main.async { [weak self] in
            guard let self = self, !self.state().stopped else { return }
            let t = Timer(timeInterval: 0.03, repeats: true) { [weak self] _ in self?.poll() }
            RunLoop.main.add(t, forMode: .common)
            self.timer = t
            self.poll()
        }
    }

    func stop() {
        lock.lock()
        stopped = true
        lock.unlock()
        DispatchQueue.main.async {
            self.timer?.invalidate()
            self.timer = nil
        }
    }

    private func poll() {
        let (stopped, scale) = state()
        guard !stopped else { return }
        guard let cursor = NSCursor.currentSystem else { return }
        let image = cursor.image
        let size = image.size
        guard size.width > 0, size.height > 0 else { return }
        // At most 64 points, as large as Windows viewers can show it at 200 %.
        let limit = max(128, Int(64 * scale))
        let w = max(8, min(limit, Int((size.width * scale).rounded())))
        let h = max(8, min(limit, Int((size.height * scale).rounded())))
        // The system's pointers come in several sizes: the one made for this.
        var rect = CGRect(x: 0, y: 0, width: w, height: h)
        guard let cg = image.cgImage(forProposedRect: &rect, context: nil, hints: nil) else { return }
        var pixels = [UInt8](repeating: 0, count: w * h * 4)
        let info = CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
        let drawn: Bool = pixels.withUnsafeMutableBytes { buf in
            guard let ctx = CGContext(data: buf.baseAddress, width: w, height: h, bitsPerComponent: 8,
                                      bytesPerRow: w * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                      bitmapInfo: info) else { return false }
            ctx.interpolationQuality = .high
            ctx.draw(cg, in: CGRect(x: 0, y: 0, width: w, height: h))
            return true
        }
        guard drawn else { return }
        // BGRA premultiplied -> straight alpha (what Windows icons expect).
        for i in stride(from: 0, to: pixels.count, by: 4) {
            let a = Int(pixels[i + 3])
            if a > 0 && a < 255 {
                pixels[i] = UInt8(min(255, Int(pixels[i]) * 255 / a))
                pixels[i + 1] = UInt8(min(255, Int(pixels[i + 1]) * 255 / a))
                pixels[i + 2] = UInt8(min(255, Int(pixels[i + 2]) * 255 / a))
            }
        }
        let hx = UInt16(max(0, min(Double(w - 1), cursor.hotSpot.x * Double(w) / size.width)))
        let hy = UInt16(max(0, min(Double(h - 1), cursor.hotSpot.y * Double(h) / size.height)))

        // FNV-1a over shape + hotspot as the cursor id.
        var hash: UInt32 = 2_166_136_261
        func mix(_ b: UInt8) { hash = (hash ^ UInt32(b)) &* 16_777_619 }
        for b in pixels { mix(b) }
        for v in [UInt16(w), UInt16(h), hx, hy] { mix(UInt8(v & 0xff)); mix(UInt8(v >> 8)) }
        if hash == 0 { hash = 1 }
        guard hash != lastId else { return }
        lastId = hash

        var wr = Writer(capacity: 16)
        wr.u32(hash)
        if sent.contains(hash) {
            send(P.cursorSet, wr.bytes)
            return
        }
        sent.insert(hash)
        wr.u16(hx); wr.u16(hy); wr.u16(UInt16(w)); wr.u16(UInt16(h))
        wr.raw(pixels)
        send(P.cursorShape, wr.bytes)
    }
}

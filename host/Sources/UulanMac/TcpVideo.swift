import Darwin
import Foundation
import UulanAppleCore

/// Optional TCP video sender for the Mac host (`VIDEO_HELLO` / `VIDEO_READY` / `VIDEO_FRAME`).
///
/// Keeps high-bitrate video off UDP when cross-ISP UDP QoS throttles it, while audio, mouse
/// movement, ping/pong and telemetry continue on UDP. Uses a bounded 1 MiB kernel send buffer
/// and a drop-to-keyframe application queue so a slow link never builds up multi-second lag.
final class TcpVideoSender {
    struct IntervalStats {
        let frames: Int
        let bytes: Int
        let dropped: Int
        let sendErrors: Int
        let sendQueue: StageSummary
        let capToTx: StageSummary
    }

    private struct VideoJob {
        let data: [UInt8]
        let key: Bool
        let captureUs: UInt64
        let encodeDoneUs: UInt64
        let enqueuedUs: UInt64
        let frameId: UInt32
    }

    /// 1 MiB fits ~150 Mbps @ 50 ms WAN BDP without letting the kernel hoard seconds of old frames.
    private static let sndBufBytes: Int32 = 1 * 1024 * 1024
    private static let maxQueuedFrames = 3
    private static let maxQueueAgeUs: UInt64 = 100_000

    private let fd: Int32
    private let onReady: () -> Void
    private let onNeedKeyframe: () -> Void

    private let lock = NSLock()
    private var queue: [VideoJob] = []
    private var ready = false
    private var closed = false
    private var wakePending = false
    private let sendWake = DispatchSemaphore(value: 0)

    private let statsLock = NSLock()
    private var statFrames = 0
    private var statBytes = 0
    private var statDropped = 0
    private var statSendErrors = 0
    private var sendQueueSampler = StageSampler(capacity: 512)
    private var capToTxSampler = StageSampler(capacity: 512)

    init(fd: Int32, onReady: @escaping () -> Void, onNeedKeyframe: @escaping () -> Void) {
        self.fd = fd
        self.onReady = onReady
        self.onNeedKeyframe = onNeedKeyframe

        var one: Int32 = 1
        setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, socklen_t(MemoryLayout<Int32>.size))
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
        var sndbuf = Self.sndBufBytes
        setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &sndbuf, socklen_t(MemoryLayout<Int32>.size))
        var sndTv = timeval(tv_sec: 5, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &sndTv, socklen_t(MemoryLayout<timeval>.size))
    }

    /// Replies `VIDEO_HELLO status=0` and starts the high-priority send thread.
    func start() -> Bool {
        var w = Writer(capacity: 6)
        w.u32(2); w.u8(P.videoHello); w.u8(0)
        guard writeAll(w.bytes) else {
            close()
            return false
        }
        let t = Thread { [self] in self.run() }
        t.name = "uulan.tcp.video.send"
        t.qualityOfService = .userInteractive
        t.start()
        return true
    }

    var isClosed: Bool {
        lock.lock(); defer { lock.unlock() }
        return closed
    }

    func sendFrame(_ data: [UInt8], key: Bool, captureUs: UInt64, encodeDoneUs: UInt64, frameId: UInt32) {
        let now = Clock.nowUs()
        lock.lock()
        if closed || !ready {
            lock.unlock()
            return
        }
        queue.append(VideoJob(
            data: data,
            key: key,
            captureUs: captureUs,
            encodeDoneUs: encodeDoneUs,
            enqueuedUs: now,
            frameId: frameId
        ))
        let sig = !wakePending
        if sig { wakePending = true }
        lock.unlock()
        if sig { sendWake.signal() }
    }

    /// How long the oldest frame has been waiting in the TCP send queue (feeds `VideoEncoder.sendBacklogUs`).
    func videoBacklogUs() -> UInt64 {
        lock.lock()
        let oldest = queue.first?.enqueuedUs
        lock.unlock()
        guard let oldest else { return 0 }
        let now = Clock.nowUs()
        return now > oldest ? (now - oldest) : 0
    }

    func takeIntervalStats() -> IntervalStats {
        statsLock.lock()
        let out = IntervalStats(
            frames: statFrames,
            bytes: statBytes,
            dropped: statDropped,
            sendErrors: statSendErrors,
            sendQueue: sendQueueSampler.take(),
            capToTx: capToTxSampler.take()
        )
        statFrames = 0
        statBytes = 0
        statDropped = 0
        statSendErrors = 0
        statsLock.unlock()
        return out
    }

    func close() {
        lock.lock()
        if closed {
            lock.unlock()
            return
        }
        closed = true
        queue.removeAll(keepingCapacity: false)
        let sig = !wakePending
        if sig { wakePending = true }
        lock.unlock()
        if sig { sendWake.signal() }
        Darwin.shutdown(fd, SHUT_RDWR)
        Darwin.close(fd)
    }

    private func run() {
        // Wait up to 10 s for the viewer's VIDEO_READY so no frames are sent before its decoder attaches.
        var rcvTv = timeval(tv_sec: 10, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &rcvTv, socklen_t(MemoryLayout<timeval>.size))
        let readyMsg = UulanMac.readMessage(fd)
        rcvTv = timeval(tv_sec: 0, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &rcvTv, socklen_t(MemoryLayout<timeval>.size))
        guard let (ty, _) = readyMsg, ty == P.videoReady, !isClosed else {
            close()
            return
        }
        lock.lock()
        ready = true
        lock.unlock()
        onReady()

        var waitingKey = true
        var hdr = [UInt8](repeating: 0, count: 4 + P.tcpVideoFrameHeader)

        while true {
            var job: VideoJob?
            var needKf = false
            var droppedNow = 0

            lock.lock()
            if closed {
                lock.unlock()
                break
            }
            if !queue.isEmpty {
                let now = Clock.nowUs()
                let oldestAge = now > queue[0].enqueuedUs ? (now - queue[0].enqueuedUs) : 0
                if queue.count >= Self.maxQueuedFrames || oldestAge > Self.maxQueueAgeUs {
                    if let keyIdx = queue.lastIndex(where: { $0.key }) {
                        if keyIdx > 0 {
                            queue.removeFirst(keyIdx)
                            droppedNow += keyIdx
                        }
                        waitingKey = false
                    } else {
                        droppedNow += queue.count
                        queue.removeAll(keepingCapacity: true)
                        waitingKey = true
                        needKf = true
                    }
                }
                if !queue.isEmpty {
                    job = queue.removeFirst()
                }
            } else {
                wakePending = false
            }
            lock.unlock()

            if droppedNow > 0 {
                statsLock.lock()
                statDropped += droppedNow
                statsLock.unlock()
            }
            if needKf {
                onNeedKeyframe()
                continue
            }
            guard let frame = job else {
                _ = sendWake.wait(timeout: .now() + .milliseconds(50))
                continue
            }
            if waitingKey && !frame.key {
                statsLock.lock()
                statDropped += 1
                statsLock.unlock()
                continue
            }
            if frame.key {
                waitingKey = false
            }
            let frameLen = P.tcpVideoFrameHeader + frame.data.count
            if frameLen > P.maxVideoFrame {
                statsLock.lock()
                statDropped += 1
                statsLock.unlock()
                waitingKey = true
                onNeedKeyframe()
                continue
            }

            let tStart = Clock.nowUs()
            let l32 = UInt32(frameLen)
            hdr[0] = UInt8(truncatingIfNeeded: l32)
            hdr[1] = UInt8(truncatingIfNeeded: l32 >> 8)
            hdr[2] = UInt8(truncatingIfNeeded: l32 >> 16)
            hdr[3] = UInt8(truncatingIfNeeded: l32 >> 24)
            hdr[4] = P.videoFrame
            hdr[5] = frame.key ? 1 : 0
            let fid = frame.frameId
            hdr[6] = UInt8(truncatingIfNeeded: fid)
            hdr[7] = UInt8(truncatingIfNeeded: fid >> 8)
            hdr[8] = UInt8(truncatingIfNeeded: fid >> 16)
            hdr[9] = UInt8(truncatingIfNeeded: fid >> 24)
            let cap = frame.captureUs
            hdr[10] = UInt8(truncatingIfNeeded: cap)
            hdr[11] = UInt8(truncatingIfNeeded: cap >> 8)
            hdr[12] = UInt8(truncatingIfNeeded: cap >> 16)
            hdr[13] = UInt8(truncatingIfNeeded: cap >> 24)
            hdr[14] = UInt8(truncatingIfNeeded: cap >> 32)
            hdr[15] = UInt8(truncatingIfNeeded: cap >> 40)
            hdr[16] = UInt8(truncatingIfNeeded: cap >> 48)
            hdr[17] = UInt8(truncatingIfNeeded: cap >> 56)

            guard writeAll(hdr), writeAll(frame.data) else {
                statsLock.lock()
                statSendErrors += 1
                statsLock.unlock()
                break
            }
            let tDone = Clock.nowUs()
            let queueWait = tStart > frame.encodeDoneUs ? (tStart - frame.encodeDoneUs) : 0
            let capToTx = tDone > frame.captureUs ? (tDone - frame.captureUs) : 0
            statsLock.lock()
            statFrames += 1
            statBytes += 4 + frameLen
            sendQueueSampler.record(queueWait)
            capToTxSampler.record(capToTx)
            statsLock.unlock()
        }
        close()
    }

    private func writeAll(_ bytes: [UInt8]) -> Bool {
        var sent = 0
        let total = bytes.count
        while sent < total {
            let r = bytes.withUnsafeBytes { Darwin.send(fd, $0.baseAddress! + sent, total - sent, 0) }
            if r <= 0 {
                if r < 0 && errno == EINTR { continue }
                return false
            }
            sent += r
        }
        return true
    }
}

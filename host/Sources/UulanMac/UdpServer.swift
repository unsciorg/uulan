import Darwin
import Foundation
import UulanAppleCore

/// UDP side: video/audio out, mouse/NACK/ping/telemetry in.
/// Only packets carrying the current session token *and* coming from the
/// TCP-authenticated peer IP are accepted.
final class UdpServer {
    let port: UInt16
    private let fd: Int32

    // Session state (guarded by `lock`).
    private let lock = NSLock()
    private var clientAddr: sockaddr_in?
    private var token: UInt32 = 0
    private var allowedIP: UInt32 = 0
    private var telemetryEnabled = false
    private var lastMouseSeq: UInt32 = 0
    /// When the current session's client last sent anything (pings come every 50-200 ms).
    private var lastClientUs: UInt64 = 0
    /// The session's viewer asked for small video packets (P.smallPackets).
    private var smallPackets = false

    var onMouseMove: ((UInt16, UInt16) -> Void)?
    var onMouseRelative: ((Int16, Int16) -> Void)?
    var onClientReady: (() -> Void)?
    var onTelemetry: ((ClientTelemetry) -> Void)?

    // Priority send queues (guarded by `sendLock`).
    private struct NackJob {
        let frameId: UInt32
        let idxs: [UInt16]
        let token: UInt32
    }
    private struct AudioJob {
        let pkt: [UInt8]
        let token: UInt32
    }
    private struct VideoJob {
        let data: [UInt8]
        let key: Bool
        let captureUs: UInt64
        let encodeDoneUs: UInt64
        let frameId: UInt32
        let token: UInt32
    }

    /// Stored immutable AU for zero-churn fragment reassembly on send & NACK retransmit.
    private final class FrameHistoryEntry {
        let data: [UInt8]
        let key: Bool
        let captureUs: UInt64
        let frameId: UInt32
        let token: UInt32
        let count: Int
        /// Bytes per fragment: P.maxPayload or P.smallPayload.
        let unit: Int
        var sentCount: Int = 0

        init(data: [UInt8], key: Bool, captureUs: UInt64, frameId: UInt32, token: UInt32, count: Int, unit: Int) {
            self.data = data
            self.key = key
            self.captureUs = captureUs
            self.frameId = frameId
            self.token = token
            self.count = count
            self.unit = unit
        }
    }

    private let sendLock = NSLock()
    private var nackQueue: [NackJob] = []
    private var audioQueue: [AudioJob] = []
    private var videoQueue: [VideoJob] = []
    /// Video bytes not yet on the wire: queued frames + the rest of the frame being sent.
    private let backlogLock = NSLock()
    private var backlogBytes = 0
    private var audioSeq: UInt32 = 0
    private var sessionGen: UInt64 = 0
    private var wakePending = false
    private let sendWake = DispatchSemaphore(value: 0)

    // Owned exclusively by the `uulan.udp.send` thread.
    private var appliedSessionGen: UInt64 = 0
    private var history: [UInt32: FrameHistoryEntry] = [:]
    private var historyOrder: [UInt32] = []
    private let historyLimit = 32   // ~320 ms @ 100 fps (plenty for 60 ms recovery)
    private var lastFrameId: UInt32 = 0
    private var lastSendUs: UInt64 = 0
    private var paceNextNs: UInt64 = 0
    /// Pacing rate for video + retransmits. Set by the session's pace controller from client
    /// loss reports; read by the send thread once per frame.
    private let paceLock = NSLock()
    private var paceMbpsShared: UInt64 = UdpServer.defaultPaceMbps
    private var paceMbps: UInt64 = UdpServer.defaultPaceMbps
    static let defaultPaceMbps: UInt64 = 750
    private var pktScratch = [UInt8](repeating: 0, count: P.videoHeader + P.maxPayload)

    // Stats (guarded by `statsLock`; never blocks on send thread).
    private let statsLock = NSLock()
    private var statFrames = 0
    private var statBytes = 0
    private var statRetransmits = 0
    private var statSendErrors = 0
    private var sendQueueSampler = StageSampler(capacity: 512)
    private var txPaceSampler = StageSampler(capacity: 512)
    private var capToTxSampler = StageSampler(capacity: 512)

    struct IntervalStats {
        let frames: Int
        let bytes: Int
        let retransmits: Int
        let sendErrors: Int
        let sendQueue: StageSummary
        let txPace: StageSummary
        let capToTx: StageSummary
    }

    init(port: UInt16) throws {
        self.port = port
        fd = socket(AF_INET, SOCK_DGRAM, 0)
        guard fd >= 0 else { throw HostError.socket("udp socket: \(errno)") }
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, socklen_t(MemoryLayout<Int32>.size))
        var sndbuf: Int32 = 4 * 1024 * 1024
        setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &sndbuf, socklen_t(MemoryLayout<Int32>.size))
        var rcvbuf: Int32 = 1 * 1024 * 1024
        setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &rcvbuf, socklen_t(MemoryLayout<Int32>.size))
        // Low-delay DSCP (EF) so Wi-Fi WMM puts us in the voice/video queue.
        var tos: Int32 = 0xB8
        setsockopt(fd, IPPROTO_IP, IP_TOS, &tos, socklen_t(MemoryLayout<Int32>.size))

        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = port.bigEndian
        addr.sin_addr.s_addr = INADDR_ANY
        let r = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        guard r == 0 else { throw bindFailed("UDP", port: port, errno: errno) }
    }

    func start() {
        let recvThread = Thread { [weak self] in self?.recvLoop() }
        recvThread.name = "uulan.udp.recv"
        recvThread.qualityOfService = .userInteractive
        recvThread.start()

        let sendThread = Thread { [weak self] in self?.sendLoop() }
        sendThread.name = "uulan.udp.send"
        sendThread.qualityOfService = .userInteractive
        sendThread.start()
    }

    func beginSession(token: UInt32, peerIP: UInt32, telemetryEnabled: Bool) {
        lock.lock()
        self.token = token
        allowedIP = peerIP
        self.telemetryEnabled = telemetryEnabled
        clientAddr = nil
        lastMouseSeq = 0
        lastClientUs = Clock.nowUs()
        smallPackets = false
        lock.unlock()

        sendLock.lock()
        nackQueue.removeAll(keepingCapacity: true)
        audioQueue.removeAll(keepingCapacity: true)
        videoQueue.removeAll(keepingCapacity: true)
        backlogLock.lock(); backlogBytes = 0; backlogLock.unlock()
        audioSeq = 0
        sessionGen &+= 1
        let sig = !wakePending
        if sig { wakePending = true }
        sendLock.unlock()
        if sig { sendWake.signal() }
    }

    /// P.smallPackets of session `token`: for the frames from here on (one already sent keeps its
    /// fragments, so it can still be repaired).
    func setSmallPackets(token: UInt32, on: Bool) {
        lock.lock()
        if self.token == token { smallPackets = on }
        lock.unlock()
    }

    /// How long the client of session `token` has been silent (nil: not the current session).
    func clientSilenceUs(token: UInt32) -> UInt64? {
        lock.lock(); defer { lock.unlock() }
        guard self.token == token, token != 0 else { return nil }
        let now = Clock.nowUs()
        return now > lastClientUs ? now - lastClientUs : 0
    }

    func endSession(token: UInt32) {
        lock.lock()
        let ended = self.token == token
        if ended {
            self.token = 0
            clientAddr = nil
            telemetryEnabled = false
        }
        lock.unlock()
        if ended {
            sendLock.lock()
            nackQueue.removeAll(keepingCapacity: true)
            audioQueue.removeAll(keepingCapacity: true)
            videoQueue.removeAll(keepingCapacity: true)
            sessionGen &+= 1
            let sig = !wakePending
            if sig { wakePending = true }
            sendLock.unlock()
            if sig { sendWake.signal() }
        }
    }

    // MARK: - Receive

    private func recvLoop() {
        var buf = [UInt8](repeating: 0, count: 2048)
        while true {
            var from = sockaddr_in()
            var fromLen = socklen_t(MemoryLayout<sockaddr_in>.size)
            let n = buf.withUnsafeMutableBytes { bp in
                withUnsafeMutablePointer(to: &from) { fp in
                    fp.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                        recvfrom(fd, bp.baseAddress, bp.count, 0, $0, &fromLen)
                    }
                }
            }
            let recvUs = Clock.nowUs()
            if n < P.udpHeader { continue }
            handle(buf, count: n, from: from, recvUs: recvUs)
        }
    }

    private func handle(_ buf: [UInt8], count: Int, from: sockaddr_in, recvUs: UInt64) {
        var r = Reader(Array(buf[0..<count]))
        guard r.u16() == P.magic, let type = r.u8(), r.u8() != nil, let tok = r.u32() else { return }
        lock.lock()
        let cur = token
        let telem = telemetryEnabled
        let ours = cur != 0 && tok == cur && from.sin_addr.s_addr == allowedIP
        if ours { lastClientUs = recvUs }
        lock.unlock()
        guard ours else { return }

        switch type {
        case P.udpHello:
            lock.lock()
            let isNew = clientAddr == nil || clientAddr!.sin_port != from.sin_port
            clientAddr = from
            lock.unlock()
            if isNew {
                log("client UDP endpoint \(ipString(from.sin_addr.s_addr)):\(UInt16(bigEndian: from.sin_port))")
                onClientReady?()
            }
        case P.mouseMove:
            guard let seq = r.u32(), let x = r.u16(), let y = r.u16() else { return }
            lock.lock()
            // Drop reordered (older) moves; tolerate wrap-around.
            if seq &- lastMouseSeq > (1 << 31) || seq == lastMouseSeq {
                lock.unlock()
                return
            }
            lastMouseSeq = seq
            lock.unlock()
            onMouseMove?(x, y)
        case P.mouseRelative:
            // Relative motion must not be dropped or reordered-away: deltas add up.
            guard r.u32() != nil, let dx = r.i16(), let dy = r.i16() else { return }
            onMouseRelative?(dx, dy)
        case P.nack:
            guard let fid = r.u32(), let n = r.u16() else { return }
            // Reject truncated NACK packets cleanly so a malformed packet never triggers a full-frame resend.
            guard r.remaining >= Int(n) * 2 else { return }
            var idxs: [UInt16] = []
            idxs.reserveCapacity(Int(n))
            for _ in 0..<n {
                guard let i = r.u16() else { return }
                idxs.append(i)
            }
            guard idxs.count == Int(n) else { return }
            sendLock.lock()
            nackQueue.append(NackJob(frameId: fid, idxs: idxs, token: cur))
            let sig = !wakePending
            if sig { wakePending = true }
            sendLock.unlock()
            if sig { sendWake.signal() }
        case P.ping:
            guard let t0 = r.u64() else { return }
            if telem {
                var w = Writer(capacity: 32)
                w.udpHeader(type: P.pong, flags: 0, token: cur)
                w.u64(t0)
                w.u64(recvUs)
                w.u64(Clock.nowUs())
                sendOnceNonBlocking(w.bytes, to: from)
            } else {
                var w = Writer(capacity: 24)
                w.udpHeader(type: P.pong, flags: 0, token: cur)
                w.u64(t0)
                w.u64(Clock.nowUs())
                sendOnceNonBlocking(w.bytes, to: from)
            }
        case P.telemetry:
            if let t = ClientTelemetry.parse(from: &r) {
                onTelemetry?(t)
            }
        default:
            break
        }
    }

    // MARK: - Enqueue Sends

    /// Enqueues one encoded access unit for immediate packetization and transmission.
    /// Captures `token` at call time so packets can never leak across sessions.
    func sendFrame(_ data: [UInt8], key: Bool, captureUs: UInt64, encodeDoneUs: UInt64, frameId: UInt32, token: UInt32) {
        backlogLock.lock(); backlogBytes += data.count; backlogLock.unlock()
        sendLock.lock()
        videoQueue.append(VideoJob(
            data: data, key: key, captureUs: captureUs, encodeDoneUs: encodeDoneUs,
            frameId: frameId, token: token
        ))
        let sig = !wakePending
        if sig { wakePending = true }
        sendLock.unlock()
        if sig { sendWake.signal() }
    }

    /// Interleaved s16 PCM, prioritized ahead of video frames. Not retransmitted.
    func sendAudio(_ pcm: [Int16], channels: Int, sampleRate: Int, captureUs: UInt64, token: UInt32) {
        guard channels > 0, token != 0 else { return }
        sendLock.lock()
        audioSeq &+= 1
        let seq = audioSeq
        sendLock.unlock()

        var w = Writer(capacity: 32 + pcm.count * 2)
        w.udpHeader(type: P.audio, flags: 0, token: token)
        w.u32(seq)
        w.u64(captureUs)
        w.u32(UInt32(sampleRate))
        w.u8(UInt8(channels))
        w.u16(UInt16(pcm.count / channels))
        for v in pcm { w.u16(UInt16(bitPattern: v)) }

        sendLock.lock()
        audioQueue.append(AudioJob(pkt: w.bytes, token: token))
        let sig = !wakePending
        if sig { wakePending = true }
        sendLock.unlock()
        if sig { sendWake.signal() }
    }

    // MARK: - Priority Send Loop

    private func sendLoop() {
        while true {
            var didWork = false
            // Reset history if a new session started or ended.
            sendLock.lock()
            let gen = sessionGen
            sendLock.unlock()
            if gen != appliedSessionGen {
                appliedSessionGen = gen
                history.removeAll(keepingCapacity: true)
                historyOrder.removeAll(keepingCapacity: true)
                lastFrameId = 0
                lastSendUs = 0
                paceNextNs = 0
            }
            paceLock.lock()
            paceMbps = max(20, paceMbpsShared)
            paceLock.unlock()

            // 1. Always drain NACK retransmits and audio first.
            if drainHighPriority() {
                didWork = true
            }

            // 2. Pop at most one video frame so NACKs/audio preempt between frames too.
            var nextVideo: VideoJob?
            sendLock.lock()
            if !videoQueue.isEmpty {
                nextVideo = videoQueue.removeFirst()
            }
            sendLock.unlock()

            if let job = nextVideo {
                didWork = true
                processVideo(job)
            }

            // 3. Idle heartbeat ~20 ms after lastSendUs.
            let nowUs = Clock.nowUs()
            if lastFrameId != 0 && lastSendUs > 0 && nowUs &- lastSendUs >= 20_000 {
                sendHeartbeat()
            }

            if didWork { continue }

            // Compute next wake timeout (20 ms idle heartbeat cadence when active).
            let waitNs: Int
            if lastFrameId != 0 && lastSendUs > 0 {
                let elapsedUs = Clock.nowUs() &- lastSendUs
                let remUs = elapsedUs >= 20_000 ? 1_000 : (20_000 - elapsedUs)
                waitNs = Int(remUs) * 1_000
            } else {
                waitNs = 50_000_000
            }

            sendLock.lock()
            let hasMore = !nackQueue.isEmpty || !audioQueue.isEmpty || !videoQueue.isEmpty || sessionGen != appliedSessionGen
            sendLock.unlock()
            if hasMore { continue }

            if sendWake.wait(timeout: .now() + .nanoseconds(waitNs)) == .success {
                sendLock.lock()
                wakePending = false
                sendLock.unlock()
            }
        }
    }

    /// How long the video bytes still waiting to be sent take at the current pacing rate.
    /// The encoder holds new frames back while this is high (slow Wi-Fi): it then sends the
    /// newest picture once the link catches up instead of queueing stale ones.
    func videoBacklogUs() -> UInt64 {
        backlogLock.lock(); let b = backlogBytes; backlogLock.unlock()
        paceLock.lock(); let mbps = max(20, paceMbpsShared); paceLock.unlock()
        return UInt64(max(0, b)) * 8 / mbps
    }

    /// Sets the pacing rate (Mbit/s on the wire). Takes effect from the next packet batch.
    func setPaceMbps(_ mbps: Int) {
        paceLock.lock()
        paceMbpsShared = UInt64(max(20, min(2_000, mbps)))
        paceLock.unlock()
    }

    /// Absolute monotonic byte-based pacing schedule at `paceMbps` (default 750 on 1 Gbps en0)
    /// with 16 KB max burst credit. Self-corrects for macOS timer oversleep and charges both
    /// video and NACK retransmits uniformly.
    private func chargePacing(wireBytes: Int, allowSleep: Bool) {
        let nowNs = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
        let mbps = paceMbps
        // 16 KB of burst credit at the current rate (~175 us at 750 Mbps).
        let maxBurstNs: UInt64 = 16_384 * 8_000 / mbps
        if paceNextNs == 0 || (nowNs > maxBurstNs && paceNextNs < nowNs - maxBurstNs) {
            paceNextNs = nowNs > maxBurstNs ? (nowNs - maxBurstNs) : 0
        }
        paceNextNs &+= UInt64(wireBytes) * 8_000 / mbps
        guard allowSleep, paceNextNs > nowNs else { return }
        let waitNs = paceNextNs - nowNs
        if waitNs >= 80_000 {
            let sleepUs = min(UInt32(waitNs / 1_000), 2_000)
            usleep(sleepUs)
        }
    }

    /// Writes the 24-byte video header + fragment slice into the reusable 1,400 B scratch buffer
    /// (zero per-packet heap allocations) and sends it. Returns UDP payload length.
    private func sendVideoFragment(_ entry: FrameHistoryEntry, idx: Int, to addr: sockaddr_in) -> Int {
        let start = idx * entry.unit
        let end = min(entry.data.count, start + entry.unit)
        let payloadLen = max(0, end - start)
        let totalLen = P.videoHeader + payloadLen

        // 8-byte UDP common header: magic(u16), type(u8), flags(u8), token(u32)
        pktScratch[0] = UInt8(truncatingIfNeeded: P.magic)
        pktScratch[1] = UInt8(truncatingIfNeeded: P.magic >> 8)
        pktScratch[2] = P.video
        pktScratch[3] = (entry.key ? P.videoFlagKey : 0) | (entry.unit == P.smallPayload ? P.videoFlagSmall : 0)
        let tok = entry.token
        pktScratch[4] = UInt8(truncatingIfNeeded: tok)
        pktScratch[5] = UInt8(truncatingIfNeeded: tok >> 8)
        pktScratch[6] = UInt8(truncatingIfNeeded: tok >> 16)
        pktScratch[7] = UInt8(truncatingIfNeeded: tok >> 24)

        // 16-byte video header: frame_id(u32), idx(u16), count(u16), capture_us(u64)
        let fid = entry.frameId
        pktScratch[8] = UInt8(truncatingIfNeeded: fid)
        pktScratch[9] = UInt8(truncatingIfNeeded: fid >> 8)
        pktScratch[10] = UInt8(truncatingIfNeeded: fid >> 16)
        pktScratch[11] = UInt8(truncatingIfNeeded: fid >> 24)
        let i16 = UInt16(idx)
        pktScratch[12] = UInt8(truncatingIfNeeded: i16)
        pktScratch[13] = UInt8(truncatingIfNeeded: i16 >> 8)
        let c16 = UInt16(entry.count)
        pktScratch[14] = UInt8(truncatingIfNeeded: c16)
        pktScratch[15] = UInt8(truncatingIfNeeded: c16 >> 8)
        let cap = entry.captureUs
        pktScratch[16] = UInt8(truncatingIfNeeded: cap)
        pktScratch[17] = UInt8(truncatingIfNeeded: cap >> 8)
        pktScratch[18] = UInt8(truncatingIfNeeded: cap >> 16)
        pktScratch[19] = UInt8(truncatingIfNeeded: cap >> 24)
        pktScratch[20] = UInt8(truncatingIfNeeded: cap >> 32)
        pktScratch[21] = UInt8(truncatingIfNeeded: cap >> 40)
        pktScratch[22] = UInt8(truncatingIfNeeded: cap >> 48)
        pktScratch[23] = UInt8(truncatingIfNeeded: cap >> 56)

        if payloadLen > 0 {
            entry.data.withUnsafeBytes { src in
                pktScratch.withUnsafeMutableBytes { dst in
                    if let sb = src.baseAddress, let db = dst.baseAddress {
                        memcpy(db + P.videoHeader, sb + start, payloadLen)
                    }
                }
            }
        }
        sendRawBuffer(pktScratch, length: totalLen, to: addr)
        return totalLen
    }

    @discardableResult
    private func drainHighPriority() -> Bool {
        sendLock.lock()
        let nacks = nackQueue
        let audios = audioQueue
        if !nacks.isEmpty { nackQueue.removeAll(keepingCapacity: true) }
        if !audios.isEmpty { audioQueue.removeAll(keepingCapacity: true) }
        sendLock.unlock()
        guard !nacks.isEmpty || !audios.isEmpty else { return false }

        lock.lock()
        let addr = clientAddr
        let curTok = token
        lock.unlock()
        guard let addr = addr, curTok != 0 else { return true }

        // Audio first (tiny 5 ms packets, ultra latency-sensitive).
        for aj in audios where aj.token == curTok {
            sendRawBuffer(aj.pkt, length: aj.pkt.count, to: addr)
        }

        // NACK retransmits: only resend indices < entry.sentCount, charged to the shared 750 Mbps pacer.
        var retransCount = 0
        for nj in nacks where nj.token == curTok {
            guard let entry = history[nj.frameId], entry.token == curTok else { continue }
            let limit = entry.sentCount
            guard limit > 0 else { continue }
            if nj.idxs.isEmpty {
                for idx in 0..<limit {
                    let len = sendVideoFragment(entry, idx: idx, to: addr)
                    retransCount += 1
                    chargePacing(wireBytes: len + 42, allowSleep: limit > 4)
                }
            } else {
                let paceNack = nj.idxs.count > 4
                for i in nj.idxs {
                    let idx = Int(i)
                    guard idx < limit else { continue }
                    let len = sendVideoFragment(entry, idx: idx, to: addr)
                    retransCount += 1
                    chargePacing(wireBytes: len + 42, allowSleep: paceNack)
                }
            }
        }
        if retransCount > 0 {
            statsLock.lock()
            statRetransmits += retransCount
            statsLock.unlock()
        }
        return true
    }

    private func processVideo(_ job: VideoJob) {
        lock.lock()
        let addr = clientAddr
        let curTok = token
        let unit = smallPackets ? P.smallPayload : P.maxPayload
        lock.unlock()
        var unsent = job.data.count
        defer { backlogLock.lock(); backlogBytes = max(0, backlogBytes - unsent); backlogLock.unlock() }
        guard let addr = addr, curTok != 0, job.token == curTok else { return }

        let count = max(1, (job.data.count + unit - 1) / unit)
        guard count <= Int(UInt16.max) else { return }

        let txStartUs = Clock.nowUs()
        let sendQueueUs = txStartUs > job.encodeDoneUs ? txStartUs - job.encodeDoneUs : 0
        // Measure capture -> first packet send start to align with client's capture -> first packet rx.
        let capToTxUs = txStartUs > job.captureUs ? txStartUs - job.captureUs : 0

        // Register immutable AU in history BEFORE sending packet 0 so mid-frame NACKs
        // for already-sent fragments (< sentCount) are served immediately instead of dropped.
        let entry = FrameHistoryEntry(
            data: job.data, key: job.key, captureUs: job.captureUs,
            frameId: job.frameId, token: job.token, count: count, unit: unit
        )
        history[job.frameId] = entry
        historyOrder.append(job.frameId)
        if historyOrder.count > historyLimit {
            history.removeValue(forKey: historyOrder.removeFirst())
        }

        // Keep tiny frames (<= 16 pkts) unpaced; pace larger frames to ~750 Mbps via absolute monotonic schedule.
        let paceBurst = count > 16
        for i in 0..<count {
            let len = sendVideoFragment(entry, idx: i, to: addr)
            entry.sentCount = i + 1
            let payload = len - P.videoHeader
            unsent -= payload
            backlogLock.lock(); backlogBytes = max(0, backlogBytes - payload); backlogLock.unlock()
            if paceBurst {
                if (i + 1) % 4 == 0 && (i + 1) < count {
                    _ = drainHighPriority()
                    paceLock.lock()
                    paceMbps = max(20, paceMbpsShared)
                    paceLock.unlock()
                }
                chargePacing(wireBytes: len + 42, allowSleep: (i + 1) < count)
            } else {
                chargePacing(wireBytes: len + 42, allowSleep: false)
            }
        }

        let txDoneUs = Clock.nowUs()
        let txPaceUs = txDoneUs > txStartUs ? txDoneUs - txStartUs : 0
        lastFrameId = job.frameId
        lastSendUs = txDoneUs
        // The viewer then knows the whole frame is sent and NACKs a lost last fragment at once,
        // not a frame interval later when the next frame shows up.
        sendHeartbeat()

        statsLock.lock()
        statFrames += 1
        statBytes += job.data.count
        sendQueueSampler.record(sendQueueUs)
        txPaceSampler.record(txPaceUs)
        capToTxSampler.record(capToTxUs)
        statsLock.unlock()
    }

    /// U_HEARTBEAT with the last frame sent: right after each frame, and every 20 ms when idle.
    private func sendHeartbeat() {
        lock.lock()
        let addr = clientAddr
        let curTok = token
        lock.unlock()
        guard let addr = addr, curTok != 0, lastFrameId != 0 else { return }
        var w = Writer(capacity: 12)
        w.udpHeader(type: P.heartbeat, flags: 0, token: curTok)
        w.u32(lastFrameId)
        sendRawBuffer(w.bytes, length: w.bytes.count, to: addr)
        lastSendUs = Clock.nowUs()
    }

    func takeIntervalStats() -> IntervalStats {
        statsLock.lock()
        let frames = statFrames
        let bytes = statBytes
        let retrans = statRetransmits
        let errs = statSendErrors
        statFrames = 0
        statBytes = 0
        statRetransmits = 0
        statSendErrors = 0
        let sq = sendQueueSampler.take()
        let tp = txPaceSampler.take()
        let c2t = capToTxSampler.take()
        statsLock.unlock()
        return IntervalStats(
            frames: frames, bytes: bytes, retransmits: retrans, sendErrors: errs,
            sendQueue: sq, txPace: tp, capToTx: c2t
        )
    }

    /// Single non-blocking send used on `recvLoop` (Pong replies) — never sleeps or stalls recvLoop.
    private func sendOnceNonBlocking(_ pkt: [UInt8], to addr: sockaddr_in) {
        var a = addr
        let r = pkt.withUnsafeBytes { bp in
            withUnsafePointer(to: &a) { ap in
                ap.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    sendto(fd, bp.baseAddress, bp.count, MSG_DONTWAIT, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
                }
            }
        }
        if r < 0 && errno != EAGAIN && errno != EWOULDBLOCK {
            statsLock.lock()
            statSendErrors += 1
            statsLock.unlock()
        }
    }

    /// Tightly capped send retry (max 3 short yields = <= 150 us) to avoid sendQueue stalls.
    private func sendRawBuffer(_ pkt: [UInt8], length: Int, to addr: sockaddr_in) {
        var a = addr
        var tries = 0
        while true {
            let r = pkt.withUnsafeBytes { bp in
                withUnsafePointer(to: &a) { ap in
                    ap.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                        sendto(fd, bp.baseAddress, length, 0, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
                    }
                }
            }
            if r >= 0 { return }
            if (errno == ENOBUFS || errno == EAGAIN) && tries < 3 {
                tries += 1
                usleep(50)
                continue
            }
            statsLock.lock()
            statSendErrors += 1
            statsLock.unlock()
            return
        }
    }
}

enum HostError: Error, CustomStringConvertible {
    case socket(String)
    case capture(String)
    case encoder(String)

    var description: String {
        switch self {
        case .socket(let s), .capture(let s), .encoder(let s): return s
        }
    }
}

func ipString(_ sAddr: UInt32) -> String {
    var a = in_addr(s_addr: sAddr)
    var buf = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
    inet_ntop(AF_INET, &a, &buf, socklen_t(INET_ADDRSTRLEN))
    return String(cString: buf)
}

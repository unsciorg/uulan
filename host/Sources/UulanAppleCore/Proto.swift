import Foundation

/// Wire constants. Keep in sync with client/src/proto.rs and PROTOCOL.md.
public enum P {
    public static let version: UInt16 = 2
    public static let magic: UInt16 = 0x4C53
    public static let maxPayload = 1376
    /// Video bytes per fragment once the viewer asked for small packets (smallPackets).
    public static let smallPayload = 1176
    /// Video packet flags: keyframe; fragments of smallPayload bytes.
    public static let videoFlagKey: UInt8 = 1 << 0
    public static let videoFlagSmall: UInt8 = 1 << 1
    public static let udpHeader = 8
    public static let videoHeader = 24

    // TCP
    public static let hello: UInt8 = 0x01
    public static let helloAck: UInt8 = 0x02
    public static let key: UInt8 = 0x03
    public static let mouseButton: UInt8 = 0x04
    public static let scroll: UInt8 = 0x05
    /// Scroll flags: continuous (trackpad, touch); and coasting on after the fingers.
    public static let scrollPrecise: UInt8 = 1 << 0
    public static let scrollCoasting: UInt8 = 1 << 1
    public static let requestKeyframe: UInt8 = 0x06
    public static let cursorShape: UInt8 = 0x07
    public static let cursorSet: UInt8 = 0x08
    public static let releaseAll: UInt8 = 0x09
    public static let clipboard: UInt8 = 0x0A
    /// Host -> client before it closes a session: u8 reason (1 replaced by another viewer, 2 closed on the Mac).
    public static let bye: UInt8 = 0x0B
    public static let byeReplaced: UInt8 = 1
    public static let byeClosedOnHost: UInt8 = 2
    /// Host -> client active target fps/bitrate update (12 B LE payload, when flagTelemetry granted).
    public static let streamTargets: UInt8 = 0x0C
    public static let streamTargetsSchema: UInt8 = 1
    /// Client -> host: u8 1 = window visible, 0 = minimized (drop to `hiddenFps`).
    public static let visibility: UInt8 = 0x0D
    /// Client -> host: u16 w, u16 h = the window's video area in physical pixels (0,0 = no limit).
    /// The host fits the stream inside it (same aspect ratio, never above the session size).
    public static let viewport: UInt8 = 0x0E
    /// Host -> client: u16 w, u16 h, u32 first frame id encoded at that size (starts with a keyframe).
    public static let streamSize: UInt8 = 0x0F
    /// Client -> host: u8 1 = privacy screen on, 0 = off. Host -> client: u8 privacyOff / On /
    /// Unsupported after every change.
    public static let privacy: UInt8 = 0x20
    public static let privacyOff: UInt8 = 0
    public static let privacyOn: UInt8 = 1
    public static let privacyUnsupported: UInt8 = 2
    /// Host -> viewer: the displays are dark (熄屏).
    public static let privacyDisplaysOff: UInt8 = 3
    /// Host -> viewer: someone at the host turned it off (Ctrl+Alt+P / ⌃⌥P there).
    public static let privacyOffAtHost: UInt8 = 4
    /// Viewer -> host modes: 0 off, 1 black cover, 2 displays dark (older hosts take 2 as off).
    public static let privacyModeOff: UInt8 = 0
    public static let privacyModeCover: UInt8 = 1
    public static let privacyModeDisplaysOff: UInt8 = 2

    /// ViewerInfo.caps: what the host can do (crates/core/src/proto.rs CAP_*).
    public static let capPrivacyCover: UInt32 = 1 << 0
    public static let capDisplaysOff: UInt32 = 1 << 1
    public static let capSuperScreen: UInt32 = 1 << 2
    public static let capPrivacyImage: UInt32 = 1 << 3
    public static let capFilePull: UInt32 = 1 << 6
    /// Client -> host: send the files on your clipboard over the file connection.
    public static let filePull: UInt8 = 0x21
    /// Host -> client right before the host ends a session because of a problem on its side:
    /// u8 flags (hostErrorRetry: reconnecting may help), then UTF-8 text for the user.
    public static let hostError: UInt8 = 0x24
    public static let hostErrorRetry: UInt8 = 1
    /// Client -> host: picture for the host's privacy screen in chunks (u32 total_len, u32 offset, bytes).
    public static let privacyImage: UInt8 = 0x25
    /// Host -> client: chroma subsampling changed mid-session (u8 0 = 4:2:0, 1 = 4:4:4).
    public static let chroma: UInt8 = 0x26
    /// Client -> host: u8 1 = video in small packets (smallPayload) from the next frame on.
    public static let smallPackets: UInt8 = 0x27
    /// First message of a file connection (u32 session token) instead of `hello`. The rest of
    /// that connection is handled in Rust (crates/core/src/files.rs). Reply: u8 0 ok,
    /// 1 no such session, 2 file transfer not available in this host.
    public static let fileHello: UInt8 = 0x40
    /// Optional TCP video connection to the control port (u32 session token). Reply: u8 0 ok, 1 no such session.
    public static let videoHello: UInt8 = 0x50
    /// Client -> host on the TCP video connection once decoder/renderer are ready.
    public static let videoReady: UInt8 = 0x51
    /// Host -> client on the TCP video connection: u8 flags(bit0=key), u32 frame_id, u64 capture_us, Annex-B AU.
    public static let videoFrame: UInt8 = 0x52
    public static let tcpVideoFrameHeader = 14
    public static let maxVideoFrame = 16 << 20
    /// Starting bitrate cap (kbps) when video runs over TCP.
    public static let tcpVideoStartKbps = 30_000
    public static let hiddenFps = 10
    public static let reasonInit: UInt8 = 0
    public static let reasonEncode: UInt8 = 1
    public static let reasonDecode: UInt8 = 2
    public static let reasonNetwork: UInt8 = 3
    public static let reasonProbe: UInt8 = 4
    public static let reasonRollback: UInt8 = 5

    // Hello flags (client -> host) / granted flags (HelloAck)
    public static let flagCursorInVideo: UInt8 = 1 << 0
    public static let flagAudio: UInt8 = 1 << 1
    public static let flagClipboard: UInt8 = 1 << 2
    public static let flagTelemetry: UInt8 = 1 << 3
    /// Files copied on either side paste on the other (needs flagClipboard; PROTOCOL.md).
    public static let flagFileClip: UInt8 = 1 << 4
    /// The viewer may browse this Mac's files and download them (the file connection's FILE_DIR /
    /// FILE_FETCH, answered in Rust).
    public static let flagFileBrowse: UInt8 = 1 << 5
    /// Bidirectional virtual file clipboard (C->H as well as H->C; needs flagFileClip).
    public static let flagFileClipBidir: UInt8 = 1 << 6
    /// 4:4:4 chroma subsampling (HEVC Main 4:4:4 / AYUV).
    public static let flagChroma444: UInt8 = 1 << 7
    /// Clipboard message formats (the payload's first byte; a payload without one is text).
    public static let clipText: UInt8 = 0
    public static let clipFiles: UInt8 = 1
    /// A copied picture: the clipFiles payload with one PNG, fetched and put on the pasteboard.
    public static let clipImage: UInt8 = 2

    // UDP
    public static let video: UInt8 = 0x10
    public static let udpHello: UInt8 = 0x11
    public static let mouseMove: UInt8 = 0x12
    public static let nack: UInt8 = 0x13
    public static let ping: UInt8 = 0x14
    public static let pong: UInt8 = 0x15
    public static let heartbeat: UInt8 = 0x16
    public static let mouseRelative: UInt8 = 0x17
    public static let audio: UInt8 = 0x18
    public static let telemetry: UInt8 = 0x19
    public static let telemetryPayloadLen = 104
    public static let telemetrySchema: UInt8 = 2   // 1 is still accepted
    /// Frames with more fragments than this count as large in the telemetry loss split.
    public static let bigFramePkts = 48

    // LAN discovery (UDP, port + 2)
    public static let discoverRequest: UInt8 = 0x30
    public static let discoverReply: UInt8 = 0x31

    /// HelloAck / discovery trailer: the host's OS.
    public static let osMac: UInt8 = 0
    public static let osWindows: UInt8 = 1

    /// TCP message length cap.
    public static let maxMessage = 1 << 20

    public static let audioRate = 48_000
    /// Most frames of sound in a packet (5.3 ms): a small-MTU path takes it, and it is half of what
    /// Core Audio hands over at a time.
    public static let audioChunkFrames = 256
}

public struct Writer {
    public var bytes: [UInt8] = []

    public init(capacity: Int = 64) { bytes.reserveCapacity(capacity) }

    public mutating func u8(_ v: UInt8) { bytes.append(v) }
    public mutating func u16(_ v: UInt16) {
        bytes.append(UInt8(truncatingIfNeeded: v))
        bytes.append(UInt8(truncatingIfNeeded: v >> 8))
    }
    public mutating func i16(_ v: Int16) { u16(UInt16(bitPattern: v)) }
    public mutating func u32(_ v: UInt32) {
        for i in 0..<4 { bytes.append(UInt8(truncatingIfNeeded: v >> (8 * UInt32(i)))) }
    }
    public mutating func u64(_ v: UInt64) {
        for i in 0..<8 { bytes.append(UInt8(truncatingIfNeeded: v >> (8 * UInt64(i)))) }
    }
    public mutating func raw<S: Sequence>(_ b: S) where S.Element == UInt8 { bytes.append(contentsOf: b) }

    /// u8 length + UTF-8 (truncated to 255 bytes on a character boundary).
    public mutating func str8(_ s: String) {
        var utf8 = Array(s.utf8)
        if utf8.count > 255 {
            utf8 = Array(utf8[0..<255])
            while let last = utf8.last, last & 0xC0 == 0x80 { utf8.removeLast() }
            if let last = utf8.last, last & 0x80 != 0 { utf8.removeLast() }
        }
        u8(UInt8(utf8.count)); raw(utf8)
    }

    /// UDP common header.
    public mutating func udpHeader(type: UInt8, flags: UInt8, token: UInt32) {
        u16(P.magic); u8(type); u8(flags); u32(token)
    }
}

public struct Reader {
    public let b: [UInt8]
    public var pos: Int

    public init(_ b: [UInt8], pos: Int = 0) { self.b = b; self.pos = pos }

    public var remaining: Int { b.count - pos }

    public mutating func u8() -> UInt8? {
        guard pos + 1 <= b.count else { return nil }
        defer { pos += 1 }
        return b[pos]
    }
    public mutating func u16() -> UInt16? {
        guard pos + 2 <= b.count else { return nil }
        defer { pos += 2 }
        return UInt16(b[pos]) | UInt16(b[pos + 1]) << 8
    }
    public mutating func i16() -> Int16? { u16().map { Int16(bitPattern: $0) } }
    public mutating func u32() -> UInt32? {
        guard pos + 4 <= b.count else { return nil }
        var v: UInt32 = 0
        for i in 0..<4 { v |= UInt32(b[pos + i]) << (8 * UInt32(i)) }
        pos += 4
        return v
    }
    public mutating func u64() -> UInt64? {
        guard pos + 8 <= b.count else { return nil }
        var v: UInt64 = 0
        for i in 0..<8 { v |= UInt64(b[pos + i]) << (8 * UInt64(i)) }
        pos += 8
        return v
    }
    public mutating func bytes(_ n: Int) -> [UInt8]? {
        guard n >= 0, pos + n <= b.count else { return nil }
        defer { pos += n }
        return Array(b[pos..<pos + n])
    }
}

public enum Clock {
    private static let timebase: mach_timebase_info_data_t = {
        var tb = mach_timebase_info_data_t()
        mach_timebase_info(&tb)
        return tb
    }()

    /// Monotonic microseconds (same base as mach_absolute_time).
    public static func nowUs() -> UInt64 { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1000 }

    public static func machToUs(_ t: UInt64) -> UInt64 {
        // ticks * numer / denom = ns. No overflow for years of uptime.
        t &* UInt64(timebase.numer) / UInt64(timebase.denom) / 1000
    }
}

public func log(_ s: String) {
    let ts = String(format: "%.3f", Date().timeIntervalSince1970.truncatingRemainder(dividingBy: 100_000))
    print("[\(ts)] \(s)")
}

/// Parsed UDP 0x19 Telemetry packet (104 B LE payload for schema 1, 112 B for schema 2).
public struct ClientTelemetry {
    public let schema: UInt8
    public let flags: UInt8
    public let intervalMs: UInt16
    public let seq: UInt32
    public let lastFrameId: UInt32
    public let rttMinUs: UInt32
    public let rttP95Us: UInt32
    public let capToRxAvgUs: UInt32
    public let capToRxP95Us: UInt32
    public let reasmAvgUs: UInt32
    public let reasmP95Us: UInt32
    public let queueAvgUs: UInt32
    public let queueP95Us: UInt32
    public let decodeAvgUs: UInt32
    public let decodeP95Us: UInt32
    public let presentAvgUs: UInt32
    public let presentP95Us: UInt32
    public let e2eAvgUs: UInt32
    public let e2eP95Us: UInt32
    // Cumulative counters (u32 wrapping).
    public let framesRx: UInt32
    public let framesRendered: UInt32
    public let dropsNet: UInt32
    public let dropsDecode: UInt32
    public let nacksSent: UInt32
    public let keyframeReqs: UInt32
    public let pktsExpected: UInt32
    public let pktsMissingOrig: UInt32
    // Window max queue depths.
    public let mftQueuedMax: UInt16
    public let decodeQueueMax: UInt16
    // Schema 2: the same loss counters for large frames only (0 from a schema-1 client).
    public var pktsExpectedBig: UInt32 = 0
    public var pktsMissingBig: UInt32 = 0

    public var clockValid: Bool { flags & 0x01 != 0 }
    public var vsync: Bool { flags & 0x02 != 0 }
    public var tearing: Bool { flags & 0x04 != 0 }

    public static func parse(from reader: inout Reader) -> ClientTelemetry? {
        guard reader.remaining >= P.telemetryPayloadLen else { return nil }
        guard let schema = reader.u8(), schema >= 1,
              let flags = reader.u8(),
              let intervalMs = reader.u16(),
              let seq = reader.u32(),
              let lastFrameId = reader.u32(),
              let rttMinUs = reader.u32(),
              let rttP95Us = reader.u32(),
              let capToRxAvgUs = reader.u32(),
              let capToRxP95Us = reader.u32(),
              let reasmAvgUs = reader.u32(),
              let reasmP95Us = reader.u32(),
              let queueAvgUs = reader.u32(),
              let queueP95Us = reader.u32(),
              let decodeAvgUs = reader.u32(),
              let decodeP95Us = reader.u32(),
              let presentAvgUs = reader.u32(),
              let presentP95Us = reader.u32(),
              let e2eAvgUs = reader.u32(),
              let e2eP95Us = reader.u32(),
              let framesRx = reader.u32(),
              let framesRendered = reader.u32(),
              let dropsNet = reader.u32(),
              let dropsDecode = reader.u32(),
              let nacksSent = reader.u32(),
              let keyframeReqs = reader.u32(),
              let pktsExpected = reader.u32(),
              let pktsMissingOrig = reader.u32(),
              let mftQueuedMax = reader.u16(),
              let decodeQueueMax = reader.u16() else { return nil }
        var t = ClientTelemetry(
            schema: schema, flags: flags, intervalMs: intervalMs, seq: seq, lastFrameId: lastFrameId,
            rttMinUs: rttMinUs, rttP95Us: rttP95Us,
            capToRxAvgUs: capToRxAvgUs, capToRxP95Us: capToRxP95Us,
            reasmAvgUs: reasmAvgUs, reasmP95Us: reasmP95Us,
            queueAvgUs: queueAvgUs, queueP95Us: queueP95Us,
            decodeAvgUs: decodeAvgUs, decodeP95Us: decodeP95Us,
            presentAvgUs: presentAvgUs, presentP95Us: presentP95Us,
            e2eAvgUs: e2eAvgUs, e2eP95Us: e2eP95Us,
            framesRx: framesRx, framesRendered: framesRendered,
            dropsNet: dropsNet, dropsDecode: dropsDecode,
            nacksSent: nacksSent, keyframeReqs: keyframeReqs,
            pktsExpected: pktsExpected, pktsMissingOrig: pktsMissingOrig,
            mftQueuedMax: mftQueuedMax, decodeQueueMax: decodeQueueMax
        )
        if schema >= 2, let eb = reader.u32(), let mb = reader.u32() {
            t.pktsExpectedBig = eb
            t.pktsMissingBig = mb
        }
        return t
    }
}

/// Encodes TCP 0x0C StreamTargets (exact 12 B LE payload).
public enum StreamTargetsPacket {
    public static func encode(reason: UInt8, fps: UInt16, kbps: UInt32, revision: UInt32) -> [UInt8] {
        var w = Writer(capacity: 12)
        w.u8(P.streamTargetsSchema)
        w.u8(reason)
        w.u16(fps)
        w.u32(kbps)
        w.u32(revision)
        return w.bytes
    }

    public static func reasonName(_ r: UInt8) -> String {
        switch r {
        case P.reasonInit: return "init"
        case P.reasonEncode: return "encode"
        case P.reasonDecode: return "decode"
        case P.reasonNetwork: return "network"
        case P.reasonProbe: return "probe"
        case P.reasonRollback: return "rollback"
        default: return "unknown(\(r))"
        }
    }
}

/// Compact per-stage duration sampler (microseconds) yielding count, avg, p95, max.
public struct StageSummary {
    public let count: Int
    public let sumUs: UInt64
    public let avgUs: UInt64
    public let p95Us: UInt64
    public let maxUs: UInt64

    public init(count: Int, sumUs: UInt64, avgUs: UInt64, p95Us: UInt64, maxUs: UInt64) {
        self.count = count
        self.sumUs = sumUs
        self.avgUs = avgUs
        self.p95Us = p95Us
        self.maxUs = maxUs
    }
}

public struct StageSampler {
    private var samples: [UInt64] = []
    private var count = 0
    private var sumUs: UInt64 = 0
    private var maxUs: UInt64 = 0
    private let cap: Int

    public init(capacity: Int = 512) {
        self.cap = capacity
        samples.reserveCapacity(min(capacity, 128))
    }

    public mutating func record(_ us: UInt64) {
        count += 1
        sumUs &+= us
        if us > maxUs { maxUs = us }
        if samples.count < cap {
            samples.append(us)
        } else {
            // Simple stride overwrite to keep bounded memory without allocation.
            samples[count % cap] = us
        }
    }

    public mutating func take() -> StageSummary {
        defer {
            samples.removeAll(keepingCapacity: true)
            count = 0
            sumUs = 0
            maxUs = 0
        }
        guard count > 0 else {
            return StageSummary(count: 0, sumUs: 0, avgUs: 0, p95Us: 0, maxUs: 0)
        }
        let avg = sumUs / UInt64(count)
        let p95: UInt64
        if samples.isEmpty {
            p95 = avg
        } else {
            samples.sort()
            let idx = min(samples.count - 1, max(0, (samples.count * 95 + 99) / 100 - 1))
            p95 = samples[idx]
        }
        return StageSummary(count: count, sumUs: sumUs, avgUs: avg, p95Us: p95, maxUs: maxUs)
    }
}

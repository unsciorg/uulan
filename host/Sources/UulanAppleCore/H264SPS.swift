/// An H.264 sequence parameter set (SPS), read as far as its last field.
public struct H264SPS {
    private struct Invalid: Error {}
    /// What follows the NAL header, emulation prevention bytes removed.
    private var bits: [Bool] = []
    private var position = 0

    /// `nal` (an SPS without start code) with the promise added that pictures come out in the order they
    /// went in. Without it a decoder has to allow for reordering and may hold pictures back: Media
    /// Foundation's gave none for the first of a 4K stream, which region updates can't do with, as each
    /// builds on the picture before. Anything else is returned as it is: another NAL, an SPS that
    /// already says (VideoToolbox's low-latency one), or one this can't read to the end.
    public static func withoutReordering(_ nal: [UInt8]) -> [UInt8] {
        guard let header = nal.first, header & 0x9f == 7, header & 0x60 != 0,
              nal.count <= 8192, nal.last != 0 else { return nal }
        do {
            var sps = H264SPS()
            var zeros = 0
            for index in 1..<nal.count {
                let byte = nal[index]
                if zeros == 2, byte <= 3 {
                    guard byte == 3, index + 1 < nal.count, nal[index + 1] <= 3 else { return nal }
                    zeros = 0
                    continue
                }
                zeros = byte == 0 ? zeros + 1 : 0
                for shift in (0..<8).reversed() { sps.bits.append(byte >> shift & 1 != 0) }
            }
            guard let stop = sps.bits.lastIndex(of: true) else { return nal }
            sps.bits.removeSubrange(stop...)
            let references = try sps.readSequence()
            let hasVUI = try sps.flag()
            if hasVUI {
                try sps.readVUI()
                if try sps.flag() { return nal }
            }
            guard sps.position == stop else { return nal }
            // The flag read last (bitstream_restriction, or with no VUI the one for it) is now set.
            sps.bits[stop - 1] = true
            if !hasVUI {
                // Nothing else in it, then bitstream_restriction_flag.
                sps.bits.append(contentsOf: repeatElement(false, count: 8))
                sps.bits.append(true)
            }
            // motion_vectors_over_pic_boundaries, no limits on sizes and motion vectors,
            // max_num_reorder_frames 0, max_dec_frame_buffering.
            sps.bits.append(true)
            for value in [0, 0, 15, 15, 0, max(1, references)] { sps.appendUE(value) }
            return sps.finish(header)
        } catch {
            return nal
        }
    }

    @discardableResult
    private mutating func read(_ count: Int) throws -> Int {
        guard position + count <= bits.count else { throw Invalid() }
        defer { position += count }
        return bits[position..<(position + count)].reduce(0) { ($0 << 1) | ($1 ? 1 : 0) }
    }

    private mutating func flag() throws -> Bool { try read(1) != 0 }

    @discardableResult
    private mutating func ue(_ limit: Int = Int.max) throws -> Int {
        var zeros = 0
        while try !flag() {
            zeros += 1
            guard zeros <= 31 else { throw Invalid() }
        }
        let value = try (1 << zeros) - 1 + read(zeros)
        guard value <= limit else { throw Invalid() }
        return value
    }

    /// Up to the VUI; the number of reference frames.
    private mutating func readSequence() throws -> Int {
        let profile = try read(8)
        guard try read(8) & 3 == 0 else { throw Invalid() }
        try read(8)
        try ue(31)
        switch profile {
        case 66, 77, 88: break
        case 100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135:
            let chroma = try ue(3)
            if chroma == 3 { try read(1) }
            try ue(6)
            try ue(6)
            try read(1)
            if try flag() {
                for index in 0..<(chroma == 3 ? 12 : 8) where try flag() {
                    var scale = 8
                    for _ in 0..<(index < 6 ? 16 : 64) {
                        let code = try ue(256)
                        let delta = code.isMultiple(of: 2) ? -code / 2 : (code + 1) / 2
                        guard delta <= 127 else { throw Invalid() }
                        scale = (scale + delta + 256) % 256
                        if scale == 0 { break }
                    }
                }
            }
        default: throw Invalid()
        }
        try ue(12)
        switch try ue(2) {
        case 0: try ue(12)
        case 1:
            try read(1)
            try ue()
            try ue()
            for _ in 0..<(try ue(255)) { try ue() }
        default: break
        }
        let references = try ue(16)
        try read(1)
        try ue(65535)
        try ue(65535)
        if try !flag() { try read(1) }
        try read(1)
        if try flag() { for _ in 0..<4 { try ue() } }
        return references
    }

    /// The VUI up to bitstream_restriction_flag.
    private mutating func readVUI() throws {
        if try flag(), try read(8) == 255 { try read(32) }
        if try flag() { try read(1) }
        if try flag() {
            try read(4)
            if try flag() { try read(24) }
        }
        if try flag() { try ue(5); try ue(5) }
        if try flag() {
            guard try read(32) != 0, try read(32) != 0 else { throw Invalid() }
            try read(1)
        }
        let nalHRD = try readHRD()
        let vclHRD = try readHRD()
        if nalHRD || vclHRD { try read(1) }
        try read(1)
    }

    private mutating func readHRD() throws -> Bool {
        guard try flag() else { return false }
        let countMinusOne = try ue(31)
        try read(8)
        for _ in 0...countMinusOne { try ue(); try ue(); try read(1) }
        try read(20)
        return true
    }

    private mutating func appendUE(_ value: Int) {
        let width = Int.bitWidth - (value + 1).leadingZeroBitCount
        bits.append(contentsOf: repeatElement(false, count: width - 1))
        for shift in (0..<width).reversed() { bits.append((value + 1) >> shift & 1 != 0) }
    }

    private mutating func finish(_ header: UInt8) -> [UInt8] {
        bits.append(true)
        while !bits.count.isMultiple(of: 8) { bits.append(false) }
        var nal = [header]
        var zeros = 0
        for start in stride(from: 0, to: bits.count, by: 8) {
            let byte = bits[start..<(start + 8)].reduce(UInt8(0)) { ($0 << 1) | ($1 ? 1 : 0) }
            if zeros == 2, byte <= 3 { nal.append(3); zeros = 0 }
            nal.append(byte)
            zeros = byte == 0 ? zeros + 1 : 0
        }
        return nal
    }
}

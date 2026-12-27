import XCTest
@testable import UulanAppleCore

/// Parameter sets of VideoToolbox (M4) and made-up ones with the rarer fields, as hex.
final class H264SPSTests: XCTestCase {
    private let uhd = "27640c34ac56803c0043e9a808080810"
    private let timing = "27640c34ac56803c0043e840000003004000001e21"
    /// Scaling matrix, picture order count type 1, cropping, both HRDs, 3 reference frames.
    private let hrd = "27640c34ad844024b6d1003c0043fb97ff00010001f5010101f000000300100000078e0001f5005dfa5294c0003ea00bbf4a52"

    private func bytes(_ hex: String) -> [UInt8] {
        stride(from: 0, to: hex.count, by: 2).map { i in
            let at = hex.index(hex.startIndex, offsetBy: i)
            return UInt8(hex[at..<hex.index(at, offsetBy: 2)], radix: 16)!
        }
    }

    func testPromisesNoReordering() {
        for (name, sps, expected) in [
            ("4K, BT.709", uhd, "27640c34ac56803c0043e9a80808083c2010a8"),
            ("no VUI", "27640c34ac56803c0043e4", "27640c34ac56803c0043e807840215"),
            ("emulation prevention", timing, "27640c34ac56803c0043e840000003004000001e23c2010a80"),
            ("every field", hrd + "8a", hrd + "8f84021240"),
            ("Baseline, no references", "67420034dc03c0043e40", "67420034dc03c0043e8078402150"),
        ] {
            XCTAssertEqual(H264SPS.withoutReordering(bytes(sps)), bytes(expected), name)
            XCTAssertEqual(H264SPS.withoutReordering(bytes(expected)), bytes(expected), "\(name), said already")
        }
    }

    func testLeavesOthersAlone() {
        let base = bytes(uhd)
        // A low-latency session's says it; then not an SPS, or broken ones.
        for nal in [bytes("27640c29ac131480801069a80808083c2010a8"), [], [0x28] + base.dropFirst(),
                    [0x27, 0xff] + base.dropFirst(2), base + [0], base + [0x80],
                    bytes("27640c34ac56803c0043e840000003044000001e21"), bytes("27640c340000030000030080")] {
            XCTAssertEqual(H264SPS.withoutReordering(nal), nal)
        }
        for nal in [base, bytes(timing), bytes(hrd + "8a")] {
            for length in nal.indices {
                let cut = Array(nal.prefix(length))
                XCTAssertEqual(H264SPS.withoutReordering(cut), cut, "cut to \(length)")
            }
        }
    }
}

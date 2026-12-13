import Foundation
import UulanAppleCore

/// Per-interval deltas computed from cumulative u32 counters in ClientTelemetry.
struct ClientTelemetryDelta {
    let raw: ClientTelemetry
    let receivedUs: UInt64
    let dFramesRx: UInt32
    let dFramesRendered: UInt32
    let dDropsNet: UInt32
    let dDropsDecode: UInt32
    let dNacksSent: UInt32
    let dKeyframeReqs: UInt32
    let dPktsExpected: UInt32
    let dPktsMissingOrig: UInt32
    var dPktsExpectedBig: UInt32 = 0
    var dPktsMissingBig: UInt32 = 0

    var lossRate: Double {
        dPktsExpected > 0 ? Double(dPktsMissingOrig) / Double(dPktsExpected) : 0.0
    }
}

/// Aggregated 1-second metrics fed into AdaptiveController.
struct OneSecMetrics {
    // Host-side metrics (always available).
    var capFrames: Int = 0
    var encFrames: Int = 0
    var encSuperseded: Int = 0
    var encQueueP95Us: UInt64 = 0
    var encodeAvgUs: UInt64 = 0
    var encodeP95Us: UInt64 = 0
    var sendQueueP95Us: UInt64 = 0
    var sendErrors: Int = 0

    // Client-side metrics (valid only when `clientFresh == true`).
    var clientFresh: Bool = false
    var rttMinUs: UInt64 = 0
    var rttP95Us: UInt64 = 0
    var queueP95Us: UInt64 = 0
    var decodeP95Us: UInt64 = 0
    var dropsNet: UInt32 = 0
    var dropsDecode: UInt32 = 0
    var pktsExpected: UInt32 = 0
    var pktsMissingOrig: UInt32 = 0
    var pktsExpectedBig: UInt32 = 0
    var pktsMissingBig: UInt32 = 0
    var decodeQueueMax: UInt16 = 0
    /// The pace controller can't slow the send rate any further, so client loss now means
    /// the bitrate itself is too high for the link.
    var paceAtFloor: Bool = false
    /// Video frames are currently carried over TCP instead of UDP.
    var tcpVideo: Bool = false
    /// Frames dropped by the TCP video sender's bounded queue during this second.
    var tcpDrops: Int = 0
}

/// Picks the UDP pacing rate from client loss reports (1 Hz). Large frames (keyframes, scene
/// changes, 4K) are sent at this rate. A hop slower than the Mac's gigabit port (Wi-Fi, a
/// 100 Mbit port, a NIC ring) drops the tail of a line-rate burst: that loss shows up in large
/// frames only. Then the rate goes down 30 %; after 3 clean seconds (and 15 s after the last
/// cut) it goes back up 15 %, between 100 and 900 Mbit/s. Loss that hits small frames as much
/// as large ones is random, not bursts: slowing down wouldn't help, NACKs handle it.
final class PaceController {
    static let minMbps = 100
    /// Upper bound; --pace-mbps lowers it (and the starting rate with it).
    static var maxMbps = 900
    private(set) var mbps = min(Int(UdpServer.defaultPaceMbps), PaceController.maxMbps)
    private var cleanSecs = 0
    private var holdUntilUs: UInt64 = 0
    private var probeHoldUntilUs: UInt64 = 0
    private var randomLossUntilUs: UInt64 = 0

    /// Pacing can't help with the current loss: let the bitrate controller act on it.
    func bitrateMayCut(nowUs: UInt64) -> Bool {
        mbps <= Self.minMbps || nowUs < randomLossUntilUs
    }

    /// Returns the new rate when it changed.
    func tick(expected: UInt32, missing: UInt32, expectedBig: UInt32, missingBig: UInt32,
              fresh: Bool, nowUs: UInt64) -> Int? {
        // Judge only with fresh reports and enough large-frame traffic (an idle desktop sends little).
        guard fresh, expectedBig >= 200 else { return nil }
        let lossBig = Double(min(missingBig, expectedBig)) / Double(expectedBig)
        let expSmall = expected >= expectedBig ? expected - expectedBig : 0
        let missSmall = missing >= missingBig ? missing - missingBig : 0
        // Not enough small frames to compare against: assume bursts (the usual cause).
        let lossSmall = expSmall >= 200 ? Double(min(missSmall, expSmall)) / Double(expSmall) : 0
        if lossBig > 0.02 {
            cleanSecs = 0
            guard lossBig > 2 * lossSmall + 0.005 else {
                randomLossUntilUs = nowUs &+ 5_000_000
                return nil
            }
            // Reports lag by up to a second: let a cut show up before cutting again.
            guard nowUs >= holdUntilUs else { return nil }
            let new = max(Self.minMbps, mbps * 7 / 10)
            guard new != mbps else { return nil }
            holdUntilUs = nowUs &+ 1_500_000
            probeHoldUntilUs = nowUs &+ 15_000_000
            mbps = new
            return new
        }
        guard lossBig < 0.003 else { cleanSecs = 0; return nil }
        cleanSecs += 1
        guard cleanSecs >= 3, mbps < Self.maxMbps, nowUs >= probeHoldUntilUs else { return nil }
        cleanSecs = 0
        mbps = min(Self.maxMbps, mbps * 115 / 100)
        return mbps
    }
}

struct RateChange {
    let oldFps: Int
    let oldKbps: Int
    let newFps: Int
    let newKbps: Int
    let netCapKbps: Int
    let reason: UInt8
    let revision: UInt32
}

/// Non-oscillating 1 Hz adaptive FPS & bitrate controller.
final class AdaptiveController {
    private static let baseLadder = [30, 40, 48, 60, 72, 90, 100, 120, 144]

    private let ladder: [Int]
    private let ceilingFps: Int
    private let ceilingKbps: Int
    private let floorKbps: Int

    private(set) var rungIdx: Int
    private(set) var currentFps: Int
    private(set) var netCapKbps: Int
    private(set) var currentKbps: Int
    private(set) var revision: UInt32 = 1

    private var baselineRttUs: UInt64 = 0
    private var badNetStreak = 0
    private var badEncodeStreak = 0
    private var badDecodeStreak = 0
    private var cleanStreak = 0

    // Timestamps in monotonic microseconds.
    private var settleUntilUs: UInt64 = 0
    private var increaseHoldUntilUs: UInt64 = 0

    private enum Lever { case bitrate, fps }
    private struct ActiveProbe {
        let lever: Lever
        let preRungIdx: Int
        let preFps: Int
        let preNetCapKbps: Int
        let preKbps: Int
        var remainingSecs: Int
    }
    private var probe: ActiveProbe?
    private var bitrateBackoffSec: UInt64 = 30
    private var fpsBackoffSec: UInt64 = 30
    private var bitrateSuppressUntilUs: UInt64 = 0
    private var fpsSuppressUntilUs: UInt64 = 0
    /// The last evaluated window looked network-congested (loss or queueing delay).
    private(set) var lastNetBad = false
    /// Bitrate the session started with (Wi-Fi resolution step-down compares against it).
    private(set) var initialKbps = 0
    /// The network cap the session started with: after a cut, a clean link returns to it.
    private var startNetCapKbps = 0
    /// Seconds in a row with fresh telemetry and no network trouble, busy or not.
    private var netCleanSecs = 0

    init(width: Int, height: Int, hevc: Bool, reqFps: Int, negotiatedFps: Int, negotiatedKbps: Int) {
        self.ceilingFps = max(10, negotiatedFps)
        self.ceilingKbps = max(2_000, negotiatedKbps)
        let pixels = width * height
        let is4K = pixels > 2560 * 1600
        self.floorKbps = (is4K && self.ceilingKbps >= 8_000) ? 8_000 : min(2_000, self.ceilingKbps)

        let low = min(30, max(10, reqFps))
        let high = self.ceilingFps
        var rungs = Self.baseLadder.filter { $0 >= low && $0 <= high }
        if !rungs.contains(low) { rungs.append(low) }
        if !rungs.contains(high) { rungs.append(high) }
        rungs.sort()
        self.ladder = rungs

        // Start at the top rung. If this machine's encoder can't keep up at this resolution,
        // the encode-bound rule below drops straight to the rate it managed within a few seconds.
        self.rungIdx = rungs.count - 1
        self.currentFps = rungs[self.rungIdx]
        // Smart initial high-res bitrate cap: 80 Mbps avoids frame-1 burst congestion on 1 Gbps LAN
        // while ceilingKbps still allows probing upward when clean.
        self.netCapKbps = is4K ? min(self.ceilingKbps, 80_000) : self.ceilingKbps
        self.currentKbps = Self.coupledBitrate(
            targetFps: self.currentFps, ceilingFps: self.ceilingFps,
            netCapKbps: self.netCapKbps, ceilingKbps: self.ceilingKbps, floorKbps: self.floorKbps
        )
        self.initialKbps = self.currentKbps
        self.startNetCapKbps = self.netCapKbps
        let now = Clock.nowUs()
        // 4 s initial settle window: hardware encoders take a second or two to clock up after a
        // cold start, and the first seconds would otherwise read as encode-bound.
        self.settleUntilUs = now &+ 4_000_000
        self.increaseHoldUntilUs = now &+ 8_000_000
    }

    private static func coupledBitrate(
        targetFps: Int, ceilingFps: Int, netCapKbps: Int, ceilingKbps: Int, floorKbps: Int
    ) -> Int {
        let scaled = Int(Int64(ceilingKbps) * Int64(targetFps) / Int64(max(1, ceilingFps)))
        let raw = min(netCapKbps, scaled)
        return max(floorKbps, min(ceilingKbps, raw))
    }

    /// Caps the starting bitrate when video starts or switches to TCP so cross-ISP WAN links
    /// start gently (30 Mbps) and probe upward cleanly without initial bufferbloat.
    func clampForTcp(capKbps: Int = P.tcpVideoStartKbps, nowUs: UInt64 = Clock.nowUs()) -> RateChange? {
        let cap = max(floorKbps, min(ceilingKbps, capKbps))
        guard netCapKbps > cap || currentKbps > cap else { return nil }
        let newNetCap = min(netCapKbps, cap)
        resetStreaks()
        probe = nil
        let change = apply(newRungIdx: rungIdx, newNetCap: newNetCap, reason: P.reasonNetwork, nowUs: nowUs)
        initialKbps = min(initialKbps, currentKbps)
        return change
    }

    /// Evaluates one 1-second window. Returns a `RateChange` if `(fps, kbps)` changed.
    func tick(_ m: OneSecMetrics, nowUs: UInt64 = Clock.nowUs()) -> RateChange? {
        // Update RTT baseline when fresh client telemetry reports RTT.
        if m.clientFresh && m.rttMinUs > 0 {
            if baselineRttUs == 0 {
                baselineRttUs = m.rttMinUs
            } else if m.rttMinUs < baselineRttUs {
                baselineRttUs = m.rttMinUs
            } else {
                // Slow upward drift tracking (5%).
                baselineRttUs = (baselineRttUs * 19 + m.rttMinUs) / 20
            }
        }

        let active = m.encFrames >= 10
        let frameIntervalUs = 1_000_000 / UInt64(max(1, currentFps))
        let lossRate = m.pktsExpected > 0 ? Double(m.pktsMissingOrig) / Double(m.pktsExpected) : 0.0

        // 1. Network-bound (local send queue/sustained send errors always active; client loss/drops when fresh).
        // Under TCP video on ~50 ms WAN links a large keyframe write can legitimately queue >5 ms,
        // so judge local TCP congestion at >25 ms queue wait or actual bounded-queue frame drops.
        let localNetBad = m.tcpVideo
            ? (m.sendQueueP95Us > 25_000 || m.tcpDrops > 0 || m.sendErrors >= 3)
            : (m.sendQueueP95Us > 5_000 || m.sendErrors >= 3)
        let clientRttThreshold = baselineRttUs + max(2_000, baselineRttUs / 2)
        // Client loss cuts the bitrate only once pacing is at its floor: until then the pace
        // controller handles it (bursts, not the average rate, are what a slow hop drops).
        let lossBad = !m.tcpVideo && m.clientFresh && m.paceAtFloor && (
            (m.pktsExpected >= 200 && lossRate > 0.01 && m.rttP95Us > clientRttThreshold) ||
            m.dropsNet > 0
        )
        // Delay-based: judge purely by queueing delay above the baseline RTT so both 1 ms LANs
        // and ~50 ms cross-ISP links work without falsely treating a 50 ms baseline as congestion.
        let queueUs = m.rttMinUs > baselineRttUs ? m.rttMinUs - baselineRttUs : 0
        let delayBad = m.clientFresh && m.rttMinUs > 0 && baselineRttUs > 0 &&
            queueUs > max(15_000, baselineRttUs / 2)
        let clientNetBad = lossBad || delayBad
        lastNetBad = clientNetBad || localNetBad
        let netBad = localNetBad || clientNetBad
        if netBad || (m.clientFresh && lossRate >= 0.01) {
            netCleanSecs = 0
        } else if m.clientFresh {
            netCleanSecs += 1
        }

        // 2. Mac encode-bound (always active locally).
        // With inFlight = 2 async HEVC pipelining and 144 Hz fractional vblank beats (6.94 ms ticks),
        // normal 100/120 fps capture can show ~5-6 ms pending queue wait and ~15-16 ms residence
        // with zero drops (sup == 0). Trigger only on genuine drops (> 5% superseded) or sustained
        // queue stall (> max(frameInterval, 10 ms)) coupled with deep inFlight=2 residence (> 1.8x).
        let encSupersededRate = m.capFrames >= 10 ? Double(m.encSuperseded) / Double(m.capFrames) : 0.0
        let encBad = encSupersededRate > 0.05 ||
                     (m.encQueueP95Us > max(frameIntervalUs, 10_000) && m.encodeP95Us > frameIntervalUs * 180 / 100)

        // 3. Windows decode-bound (only when client telemetry is fresh).
        let decBad = m.clientFresh && (
            (m.queueP95Us > frameIntervalUs * 50 / 100 && m.decodeP95Us > frameIntervalUs * 80 / 100) ||
            (m.dropsDecode > 0 && (m.decodeP95Us > frameIntervalUs * 65 / 100 || m.decodeQueueMax > 3))
        )

        // Handle active probe observation (3 s).
        if var p = probe {
            if !m.clientFresh {
                // Telemetry went stale during probe: roll back conservatively.
                probe = nil
                return rollback(p, nowUs: nowUs)
            }
            if !active {
                return nil
            }
            if netBad || encBad || decBad {
                probe = nil
                return rollback(p, nowUs: nowUs)
            }
            p.remainingSecs -= 1
            if p.remainingSecs <= 0 {
                // Probe succeeded: reset lever backoff and hold off further increases for 8 s.
                switch p.lever {
                case .bitrate: bitrateBackoffSec = 30
                case .fps: fpsBackoffSec = 30
                }
                probe = nil
                increaseHoldUntilUs = nowUs &+ 8_000_000
                cleanStreak = 0
            } else {
                probe = p
            }
            return nil
        }

        // Settling ignore window (2 s) after non-probe changes.
        if nowUs < settleUntilUs {
            resetStreaks()
            return nil
        }

        // After a network cut, once the link has been clean for 10 s go back toward the starting
        // cap, busy or not. The probes below need a busy window at nearly the full frame rate,
        // which a desktop seldom has, so one cut used to stay for the rest of the session. If the
        // link really is slower, the next busy stretch shows a queue again and cuts it.
        if netCapKbps < startNetCapKbps && netCleanSecs >= 10 && nowUs >= increaseHoldUntilUs {
            netCleanSecs = 0
            resetStreaks()
            let newCap = min(startNetCapKbps, max(netCapKbps + 2_000, netCapKbps * 125 / 100))
            return apply(newRungIdx: rungIdx, newNetCap: newCap, reason: P.reasonProbe, nowUs: nowUs)
        }

        guard active else {
            return nil
        }

        // Update consecutive bad streaks (only count active windows).
        badNetStreak = netBad ? (badNetStreak + 1) : 0
        badEncodeStreak = encBad ? (badEncodeStreak + 1) : 0
        badDecodeStreak = decBad ? (badDecodeStreak + 1) : 0

        // Priority 1: Network-bound -> cut bitrate only (20% from active bitrate ceiling).
        if badNetStreak >= 2 {
            let baseKbps = min(netCapKbps, currentKbps)
            let newNetCap = max(floorKbps, baseKbps * 80 / 100)
            resetStreaks()
            if newNetCap < netCapKbps {
                return apply(newRungIdx: rungIdx, newNetCap: newNetCap, reason: P.reasonNetwork, nowUs: nowUs)
            }
            return nil
        }

        // Priority 2: Mac encode-bound -> drop FPS. When the encoder is dropping frames it did
        // no more than encFrames this second: go straight to the highest rung at or below that
        // instead of one rung at a time, so a start above what this encoder can do settles fast.
        if badEncodeStreak >= 2 {
            resetStreaks()
            guard rungIdx > 0 else { return nil }
            var target = rungIdx - 1
            if encSupersededRate > 0.05, let fit = ladder.lastIndex(where: { $0 <= m.encFrames }), fit < target {
                target = fit
            }
            return apply(newRungIdx: target, newNetCap: netCapKbps, reason: P.reasonEncode, nowUs: nowUs)
        }

        // Priority 3: Windows decode-bound -> drop 1 FPS rung.
        if badDecodeStreak >= 2 {
            resetStreaks()
            if rungIdx > 0 {
                return apply(newRungIdx: rungIdx - 1, newNetCap: netCapKbps, reason: P.reasonDecode, nowUs: nowUs)
            }
            return nil
        }

        // Recovery / upward probing requires fresh client telemetry and expired increase hold-down.
        guard m.clientFresh, nowUs >= increaseHoldUntilUs else {
            cleanStreak = 0
            return nil
        }

        let isClean = !netBad && !encBad && !decBad &&
            m.encQueueP95Us < 7_000 &&
            encSupersededRate < 0.01 &&
            Double(m.encFrames) >= Double(currentFps) * 0.75 &&
            m.decodeP95Us < frameIntervalUs * 70 / 100 &&
            m.queueP95Us < frameIntervalUs * 25 / 100 &&
            m.dropsNet == 0 && m.dropsDecode == 0 &&
            lossRate < 0.002

        if isClean {
            cleanStreak += 1
        } else {
            cleanStreak = 0
        }

        guard cleanStreak >= 6 else { return nil }

        func tryProbeFps() -> RateChange? {
            guard rungIdx + 1 < ladder.count, nowUs >= fpsSuppressUntilUs else { return nil }
            let nextFps = ladder[rungIdx + 1]
            let nextIntervalUs = 1_000_000 / UInt64(max(1, nextFps))
            // Gate FPS-up probing on actual throughput & queue pressure rather than inFlight=2
            // residence p95 (144 Hz vblank pairs naturally make vtDoneUs-submitUs read 15-18 ms
            // even with 0 ms queue wait); 2.15x leaves room for two frames in flight at the
            // next rung while guarding against genuine inFlight=2 saturation.
            guard m.encQueueP95Us < 7_000,
                  encSupersededRate < 0.01,
                  Double(m.encFrames) >= Double(currentFps) * 0.75,
                  m.decodeP95Us < nextIntervalUs * 75 / 100,
                  m.encodeAvgUs < nextIntervalUs * 215 / 100 else { return nil }
            let pre = ActiveProbe(
                lever: .fps, preRungIdx: rungIdx, preFps: currentFps,
                preNetCapKbps: netCapKbps, preKbps: currentKbps, remainingSecs: 3
            )
            probe = pre
            cleanStreak = 0
            return apply(newRungIdx: rungIdx + 1, newNetCap: netCapKbps, reason: P.reasonProbe, nowUs: nowUs, isProbe: true)
        }

        // Probe one lever at a time: prioritize FPS recovery whenever bitrate is already comfortable
        // (>= 40 Mbps) so 80M -> 400M bitrate probing cannot starve FPS recovery for ~10 minutes.
        if currentKbps >= 40_000, let r = tryProbeFps() {
            return r
        }

        if netCapKbps < ceilingKbps && nowUs >= bitrateSuppressUntilUs {
            let step = max(500, min(5_000, netCapKbps * 5 / 100))
            let candidateCap = min(ceilingKbps, netCapKbps + step)
            let candidateKbps = Self.coupledBitrate(
                targetFps: currentFps, ceilingFps: ceilingFps,
                netCapKbps: candidateCap, ceilingKbps: ceilingKbps, floorKbps: floorKbps
            )
            if candidateCap > netCapKbps && candidateKbps > currentKbps {
                let pre = ActiveProbe(
                    lever: .bitrate, preRungIdx: rungIdx, preFps: currentFps,
                    preNetCapKbps: netCapKbps, preKbps: currentKbps, remainingSecs: 3
                )
                probe = pre
                cleanStreak = 0
                return apply(newRungIdx: rungIdx, newNetCap: candidateCap, reason: P.reasonProbe, nowUs: nowUs, isProbe: true)
            }
        }

        if currentKbps < 40_000, let r = tryProbeFps() {
            return r
        }

        return nil
    }

    private func resetStreaks() {
        badNetStreak = 0
        badEncodeStreak = 0
        badDecodeStreak = 0
        cleanStreak = 0
    }

    private func rollback(_ p: ActiveProbe, nowUs: UInt64) -> RateChange? {
        switch p.lever {
        case .bitrate:
            bitrateSuppressUntilUs = nowUs &+ bitrateBackoffSec * 1_000_000
            bitrateBackoffSec = min(120, bitrateBackoffSec * 2)
        case .fps:
            fpsSuppressUntilUs = nowUs &+ fpsBackoffSec * 1_000_000
            fpsBackoffSec = min(120, fpsBackoffSec * 2)
        }
        resetStreaks()
        return apply(newRungIdx: p.preRungIdx, newNetCap: p.preNetCapKbps, reason: P.reasonRollback, nowUs: nowUs)
    }

    private func apply(
        newRungIdx: Int, newNetCap: Int, reason: UInt8, nowUs: UInt64, isProbe: Bool = false
    ) -> RateChange? {
        let oldFps = currentFps
        let oldKbps = currentKbps
        let clampedRung = max(0, min(ladder.count - 1, newRungIdx))
        let newFps = ladder[clampedRung]
        let clampedCap = max(floorKbps, min(ceilingKbps, newNetCap))
        let newKbps = Self.coupledBitrate(
            targetFps: newFps, ceilingFps: ceilingFps,
            netCapKbps: clampedCap, ceilingKbps: ceilingKbps, floorKbps: floorKbps
        )
        rungIdx = clampedRung
        currentFps = newFps
        netCapKbps = clampedCap
        currentKbps = newKbps

        if !isProbe {
            settleUntilUs = nowUs &+ 2_000_000
            increaseHoldUntilUs = nowUs &+ 8_000_000
        }

        guard newFps != oldFps || newKbps != oldKbps else { return nil }
        revision &+= 1
        return RateChange(
            oldFps: oldFps, oldKbps: oldKbps,
            newFps: newFps, newKbps: newKbps,
            netCapKbps: netCapKbps, reason: reason, revision: revision
        )
    }
}

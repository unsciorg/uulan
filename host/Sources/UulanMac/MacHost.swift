import AppKit
import ApplicationServices
import CoreGraphics
import Darwin
import Foundation
import UulanAppleCore

/// Addresses for the log and the app's 本机 page ("192.168.1.20 (en0)").
func localIPv4s() -> [String] {
    var result: [String] = []
    var ifap: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&ifap) == 0, let first = ifap else { return result }
    defer { freeifaddrs(ifap) }
    var p: UnsafeMutablePointer<ifaddrs>? = first
    while let cur = p {
        let ifa = cur.pointee
        if let sa = ifa.ifa_addr, sa.pointee.sa_family == UInt8(AF_INET),
           (Int32(ifa.ifa_flags) & IFF_LOOPBACK) == 0, (Int32(ifa.ifa_flags) & IFF_UP) != 0 {
            let name = String(cString: ifa.ifa_name)
            let addr = sa.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { $0.pointee.sin_addr.s_addr }
            let ip = ipString(addr)
            if !ip.hasPrefix("198.18.") && !ip.hasPrefix("169.254.") {   // skip proxy TUN / link-local
                result.append("\(ip) (\(name))")
            }
        }
        p = ifa.ifa_next
    }
    return result
}

/// Screen Recording + Accessibility, which the host needs to capture and to inject input.
enum HostPermissions {
    static var screenRecording: Bool { CGPreflightScreenCaptureAccess() }
    static var accessibility: Bool { AXIsProcessTrusted() }

    /// Asks once per missing permission (the system shows its own prompt).
    static func request() {
        if !CGPreflightScreenCaptureAccess() {
            log("Screen Recording permission missing — requesting (System Settings > Privacy & Security > Screen Recording)")
            CGRequestScreenCaptureAccess()
        }
        let axOptions = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
        if !AXIsProcessTrustedWithOptions(axOptions) {
            log("Accessibility permission missing — keyboard/mouse control won't work until it is granted " +
                "(System Settings > Privacy & Security > Accessibility)")
        }
    }

    static func openSettings(_ kind: Int32) {
        let pane = kind == 0 ? "Privacy_ScreenCapture" : "Privacy_Accessibility"
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(pane)") {
            NSWorkspace.shared.open(url)
        }
    }
}

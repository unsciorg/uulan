import AppKit
import CoreGraphics
import Foundation
import SystemConfiguration
import UulanAppleCore

/// A display as advertised to clients (discovery + HelloAck).
struct DisplayInfo {
    let id: CGDirectDisplayID
    let pixelWidth: Int
    let pixelHeight: Int
    let isMain: Bool
    let name: String

    /// Main display first, then the rest in CoreGraphics order. While every display is asleep the
    /// active list is empty; the online list still has them (without mirrors folded together), so
    /// discovery keeps showing the Mac's displays and a session can wake the one it wants.
    static func all() -> [DisplayInfo] {
        var count: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &count)
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
        CGGetActiveDisplayList(count, &ids, &count)
        ids = Array(ids.prefix(Int(count)))
        if ids.isEmpty {
            ids = DisplayWake.onlineDisplays().filter { CGDisplayMirrorsDisplay($0) == kCGNullDirectDisplay }
        }
        let names = screenNames()
        var list = ids.map { id -> DisplayInfo in
            let (w, h) = displayPixelSize(id)
            return DisplayInfo(id: id, pixelWidth: w, pixelHeight: h, isMain: CGDisplayIsMain(id) != 0,
                               name: names[id] ?? VirtualScreen.spec(of: id)?.name ?? "Display \(id)")
        }
        list.sort { a, b in a.isMain && !b.isMain }
        return list
    }

    /// u8 count, then per display: u32 id, u16 w, u16 h, u8 main, str8 name.
    static func encode(_ list: [DisplayInfo], into w: inout Writer) {
        w.u8(UInt8(min(list.count, 16)))
        for d in list.prefix(16) {
            w.u32(d.id)
            w.u16(UInt16(clamping: d.pixelWidth)); w.u16(UInt16(clamping: d.pixelHeight))
            w.u8(d.isMain ? 1 : 0)
            w.str8(d.name)
        }
    }

    private static func screenNames() -> [CGDirectDisplayID: String] {
        let read = { () -> [CGDirectDisplayID: String] in
            var out: [CGDirectDisplayID: String] = [:]
            for s in NSScreen.screens {
                if let n = s.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber {
                    out[CGDirectDisplayID(n.uint32Value)] = s.localizedName
                }
            }
            return out
        }
        return Thread.isMainThread ? read() : DispatchQueue.main.sync(execute: read)
    }
}

/// "Studio MacBook Pro" — from System Settings > Sharing, without DNS lookups.
func computerName() -> String {
    (SCDynamicStoreCopyComputerName(nil, nil) as String?) ?? (ProcessInfo.processInfo.hostName)
}

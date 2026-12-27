import CoreGraphics
import Metal

/// The GPU for pictures from or to the screen. An Intel Mac may have two: the one that drives the main
/// display has them already, the other would get each over PCIe (and asking for the default one
/// wakes a MacBook Pro's discrete GPU). Apple silicon has one.
public func screenGPU() -> MTLDevice? {
    #if os(macOS) && arch(x86_64)
    if let device = CGDirectDisplayCopyCurrentMetalDevice(CGMainDisplayID()) { return device }
    #endif
    return MTLCreateSystemDefaultDevice()
}

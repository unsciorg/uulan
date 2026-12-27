// swift-tools-version:5.9
import PackageDescription

// UulanAppleCore: cross-Apple (macOS + iOS/iPadOS) viewer protocol, video/audio pipeline,
// scancode/UI models and reconnect coordinator.
// UulanMac: the Mac host and viewer, as a static library for the Rust `uulan` app
// (client/, which links it from build.rs).
let package = Package(
    name: "UulanHost",
    platforms: [.macOS(.v14), .iOS(.v16)],
    products: [
        .library(name: "UulanAppleCore", targets: ["UulanAppleCore"]),
        .library(name: "UulanMac", type: .static, targets: ["UulanMac"]),
    ],
    targets: [
        // The C interface of the Rust functions Swift calls (crates/mobile-ffi, client/src/mac).
        .target(name: "CUulan", path: "Sources/CUulan"),
        // CoreGraphics' private virtual display, for a Mac host with no display (VirtualScreen.swift).
        .target(
            name: "CVirtualDisplay",
            path: "Sources/CVirtualDisplay",
            linkerSettings: [.linkedFramework("CoreGraphics"), .linkedFramework("Foundation")]
        ),
        .target(
            name: "UulanAppleCore",
            dependencies: [
                .target(name: "CUulan", condition: .when(platforms: [.macOS])),
            ],
            path: "Sources/UulanAppleCore",
            linkerSettings: [
                .linkedFramework("AVFoundation"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("Metal"),
                .linkedFramework("VideoToolbox"),
            ]
        ),
        // `swift test`: the region compositor's pixels (ViewerRegions.swift) on this Mac's GPU. The Rust
        // functions CUulan declares aren't linked here (nothing in the tests calls them).
        .testTarget(
            name: "UulanAppleCoreTests",
            dependencies: ["UulanAppleCore"],
            path: "Tests/UulanAppleCoreTests",
            linkerSettings: [.unsafeFlags(["-Xlinker", "-undefined", "-Xlinker", "dynamic_lookup"])]
        ),
        .target(
            name: "UulanMac",
            dependencies: ["CUulan", "CVirtualDisplay", "UulanAppleCore"],
            path: "Sources/UulanMac",
            linkerSettings: [
                .linkedFramework("ScreenCaptureKit"),
                .linkedFramework("CoreAudio"),
                .linkedFramework("VideoToolbox"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("AppKit"),
                .linkedFramework("IOKit"),
                .linkedFramework("IOSurface"),
                .linkedFramework("SystemConfiguration"),
            ]
        ),
    ]
)

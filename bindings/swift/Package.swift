// swift-tools-version:5.9
// Swift bindings for pirateface. Build the binary target first: scripts/build-xcframework.sh
import PackageDescription

let package = Package(
    name: "Pirateface",
    platforms: [.macOS(.v12)],
    products: [
        .library(name: "Pirateface", targets: ["Pirateface"]),
    ],
    targets: [
        .binaryTarget(name: "PiratefaceFFI", path: "PiratefaceFFI.xcframework"),
        .target(
            name: "Pirateface",
            dependencies: ["PiratefaceFFI"],
            path: "Sources/Pirateface",
            linkerSettings: [
                // TLS trust (rustls-platform-verifier) and proxy/network settings used by reqwest.
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration"),
                .linkedFramework("CoreFoundation"),
            ]
        ),
        .testTarget(name: "PiratefaceTests", dependencies: ["Pirateface"]),
    ]
)

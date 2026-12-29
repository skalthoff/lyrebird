// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "Lyrebird",
    platforms: [.macOS("27.0")],
    targets: [
        // Built by Scripts/build-core.sh, like the generated Swift beside it.
        .binaryTarget(name: "LyrebirdFFI", path: "build/LyrebirdFFI.xcframework"),
        .target(
            name: "LyrebirdCore",
            dependencies: ["LyrebirdFFI"],
            exclude: ["README.md"],
            // UniFFI's generated code isn't written for Swift 6 mode.
            swiftSettings: [.swiftLanguageMode(.v5)],
            linkerSettings: [
                .linkedFramework("AudioToolbox"),
                .linkedFramework("CoreAudio"),
                .linkedFramework("IOKit"),
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration"),
            ]
        ),
        .executableTarget(
            name: "Lyrebird",
            dependencies: ["LyrebirdCore"],
            swiftSettings: [.swiftLanguageMode(.v6), .defaultIsolation(MainActor.self)]
        ),
        .testTarget(
            name: "LyrebirdTests",
            dependencies: ["Lyrebird"],
            swiftSettings: [.swiftLanguageMode(.v6), .defaultIsolation(MainActor.self)]
        ),
    ]
)

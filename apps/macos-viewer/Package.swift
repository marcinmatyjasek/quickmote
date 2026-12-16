// swift-tools-version: 5.9

import PackageDescription

let package = Package(
    name: "QuickmoteViewer",
    platforms: [
        .macOS(.v13),
    ],
    products: [
        .library(
            name: "QuickmoteViewerCore",
            targets: ["QuickmoteViewerCore"]
        ),
        .executable(
            name: "QuickmoteViewer",
            targets: ["QuickmoteViewer"]
        ),
    ],
    targets: [
        .target(
            name: "QuickmoteViewerCore",
            path: "Sources/QuickmoteViewerCore"
        ),
        .executableTarget(
            name: "QuickmoteViewer",
            dependencies: ["QuickmoteViewerCore"],
            path: "Sources/QuickmoteViewer"
        ),
        .testTarget(
            name: "QuickmoteViewerTests",
            dependencies: ["QuickmoteViewerCore"],
            path: "Tests/QuickmoteViewerTests"
        ),
    ]
)

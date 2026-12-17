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
        .library(
            name: "QuickmoteMacCaptureCore",
            targets: ["QuickmoteMacCaptureCore"]
        ),
        .executable(
            name: "QuickmoteMacCapture",
            targets: ["QuickmoteMacCapture"]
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
        .target(
            name: "QuickmoteMacCaptureCore",
            path: "Sources/QuickmoteMacCaptureCore"
        ),
        .executableTarget(
            name: "QuickmoteMacCapture",
            dependencies: ["QuickmoteMacCaptureCore"],
            path: "Sources/QuickmoteMacCapture"
        ),
        .testTarget(
            name: "QuickmoteMacCaptureTests",
            dependencies: ["QuickmoteMacCaptureCore"],
            path: "Tests/QuickmoteMacCaptureTests"
        ),
    ]
)

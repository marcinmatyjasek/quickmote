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
        .library(
            name: "QuickmoteAppCore",
            targets: ["QuickmoteAppCore"]
        ),
        .executable(
            name: "Quickmote",
            targets: ["Quickmote"]
        ),
    ],
    dependencies: [.package(path: "../desktop")],
    targets: [
        .target(
            name: "QuickmoteViewerCore",
            path: "Sources/QuickmoteViewerCore"
        ),
        .target(
            name: "QuickmoteViewerUI",
            dependencies: ["QuickmoteViewerCore"],
            path: "Sources/QuickmoteViewerUI"
        ),
        .executableTarget(
            name: "QuickmoteViewer",
            dependencies: ["QuickmoteViewerCore", "QuickmoteViewerUI"],
            path: "Sources/QuickmoteViewer"
        ),
        .testTarget(
            name: "QuickmoteViewerTests",
            dependencies: ["QuickmoteViewerCore", "QuickmoteViewerUI"],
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
        .target(
            name: "QuickmoteAppCore",
            path: "Sources/QuickmoteAppCore"
        ),
        .executableTarget(
            name: "Quickmote",
            dependencies: [
                "QuickmoteAppCore", "QuickmoteViewerCore", "QuickmoteViewerUI",
                .product(name: "QuickmoteDesktop", package: "desktop")
            ],
            path: "Sources/QuickmoteApp"
        ),
        .testTarget(
            name: "QuickmoteAppTests",
            dependencies: ["QuickmoteAppCore", "Quickmote"],
            path: "Tests/QuickmoteAppTests"
        ),
    ]
)

// swift-tools-version: 5.9
import PackageDescription

// The GTK desktop reads these same resources directly from the checkout.
let package = Package(
    name: "QuickmoteDesktop",
    platforms: [.macOS(.v13)],
    products: [.library(name: "QuickmoteDesktop", targets: ["QuickmoteDesktop"])],
    targets: [
        .target(name: "QuickmoteDesktop", path: ".", resources: [.copy("Artwork")])
    ]
)

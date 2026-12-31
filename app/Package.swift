// swift-tools-version:5.9
// For opening the app in Xcode. scripts/make-app.sh builds it without SwiftPM.
import PackageDescription

let package = Package(
    name: "Fridge68",
    platforms: [.macOS(.v13)],
    targets: [
        .target(name: "CFridge"),
        .executableTarget(
            name: "Fridge68",
            dependencies: ["CFridge"],
            linkerSettings: [.linkedLibrary("fridge_ffi")]),
    ])

// swift-tools-version:5.9
// Build with scripts/make-app.sh, which builds the Rust engine first.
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

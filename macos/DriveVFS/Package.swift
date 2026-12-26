// swift-tools-version: 5.9

import PackageDescription

let package = Package(
    name: "DriveVFS",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .executable(name: "DriveVFS", targets: ["DriveVFS"])
    ],
    targets: [
        .executableTarget(
            name: "DriveVFS",
            path: "Sources/DriveVFS"
        ),
        .testTarget(
            name: "DriveVFSTests",
            dependencies: ["DriveVFS"],
            path: "Tests/DriveVFSTests"
        )
    ]
)

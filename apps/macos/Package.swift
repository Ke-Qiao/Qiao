// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "QiaoMac",
    defaultLocalization: "zh-Hans",
    platforms: [
        .macOS(.v15)
    ],
    products: [
        .library(name: "QiaoKit", targets: ["QiaoKit"]),
        .library(name: "QiaoUI", targets: ["QiaoUI"]),
        .executable(name: "Qiao", targets: ["QiaoWorkbench"]),
        .executable(name: "qiao-snapshots", targets: ["QiaoSnapshots"])
    ],
    targets: [
        .target(name: "QiaoKit"),
        .target(name: "QiaoUI", dependencies: ["QiaoKit"]),
        .executableTarget(name: "QiaoWorkbench", dependencies: ["QiaoKit", "QiaoUI"]),
        // Renders fixture states off-screen so visual changes can be reviewed without a live run.
        .executableTarget(name: "QiaoSnapshots", dependencies: ["QiaoKit", "QiaoUI"]),
        .testTarget(name: "QiaoKitTests", dependencies: ["QiaoKit"]),
        .testTarget(name: "QiaoUITests", dependencies: ["QiaoKit", "QiaoUI"])
    ]
)

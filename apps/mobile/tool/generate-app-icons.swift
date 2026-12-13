// 从仓库根目录运行 swift apps/mobile/tool/generate-app-icons.swift。
// 使用桌面标记的路径生成各平台资源。iOS 在系统蒙版下铺满，旧版 Android 自带圆角。
// 仅更新图标时需在 macOS 上运行。客户端构建直接使用已提交的资源。
import CoreGraphics
import Foundation
import ImageIO

let app = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
    .deletingLastPathComponent().appendingPathComponent("app")
let ios = app.appendingPathComponent("ios/Runner/Assets.xcassets/AppIcon.appiconset")
let android = app.appendingPathComponent("android/app/src/main/res")
let srgb = CGColorSpace(name: CGColorSpace.sRGB)!

func color(_ hex: Int) -> CGColor {
    let rgb = [16, 8, 0].map { CGFloat((hex >> $0) & 255) / 255 }
    return CGColor(colorSpace: srgb, components: rgb + [1])!
}

func export(_ url: URL, size: Int, rounded: Bool) throws {
    let alpha: CGImageAlphaInfo = rounded ? .premultipliedLast : .noneSkipLast
    let ctx = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8,
                        bytesPerRow: 0, space: srgb, bitmapInfo: alpha.rawValue)!
    ctx.translateBy(x: 0, y: CGFloat(size))
    ctx.scaleBy(x: CGFloat(size) / 1024, y: -CGFloat(size) / 1024)
    if rounded {
        ctx.addPath(CGPath(roundedRect: CGRect(x: 34, y: 34, width: 956, height: 956),
                           cornerWidth: 210, cornerHeight: 210, transform: nil))
        ctx.clip()
    }
    let background = CGGradient(colorsSpace: srgb, colors: [color(0x21252B), color(0x111317)] as CFArray, locations: nil)!
    ctx.drawLinearGradient(background, start: .zero, end: CGPoint(x: 0, y: 1024), options: [])

    ctx.translateBy(x: 512, y: 512)
    let zoom: CGFloat = rounded ? 1.13 : 1.22
    ctx.scaleBy(x: zoom, y: zoom)
    ctx.translateBy(x: -512, y: -512)
    ctx.setLineCap(.round)
    ctx.setLineJoin(.round)
    ctx.setLineWidth(68)
    ctx.setStrokeColor(color(0xF5F6F8))
    ctx.move(to: CGPoint(x: 326, y: 374))
    ctx.addLine(to: CGPoint(x: 488, y: 512))
    ctx.addLine(to: CGPoint(x: 326, y: 650))
    ctx.strokePath()
    ctx.setFillColor(color(0xF5F6F8))
    ctx.fillEllipse(in: CGRect(x: 654, y: 374, width: 48, height: 48))
    ctx.setLineWidth(64)
    ctx.setStrokeColor(color(0xB1B7C0))
    ctx.move(to: CGPoint(x: 550, y: 618))
    ctx.addLine(to: CGPoint(x: 690, y: 618))
    ctx.strokePath()

    let png = NSMutableData()
    let destination = CGImageDestinationCreateWithData(png, "public.png" as CFString, 1, nil)!
    CGImageDestinationAddImage(destination, ctx.makeImage()!, nil)
    precondition(CGImageDestinationFinalize(destination))
    try (png as Data).write(to: url, options: .atomic)
}

struct Catalog: Decodable {
    struct Entry: Decodable {
        let size, scale, filename: String
    }
    let images: [Entry]
}

let data = try Data(contentsOf: ios.appendingPathComponent("Contents.json"))
for entry in try JSONDecoder().decode(Catalog.self, from: data).images {
    let points = Double(entry.size.split(separator: "x")[0])!
    let scale = Double(entry.scale.dropLast())!
    try export(ios.appendingPathComponent(entry.filename), size: Int(points * scale), rounded: false)
}
for (density, size) in [("mdpi", 48), ("hdpi", 72), ("xhdpi", 96), ("xxhdpi", 144), ("xxxhdpi", 192)] {
    try export(android.appendingPathComponent("mipmap-\(density)/ic_launcher.png"), size: size, rounded: true)
}

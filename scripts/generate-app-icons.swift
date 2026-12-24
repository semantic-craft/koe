import AppKit

let arguments = Array(CommandLine.arguments.dropFirst())
let checkOnly: Bool
switch arguments {
case []:
    checkOnly = false
case ["--check"]:
    checkOnly = true
default:
    fputs("Usage: swift scripts/generate-app-icons.swift [--check]\n", stderr)
    exit(2)
}

struct IconMasterSet {
    let defaultMaster: URL
    let darkMaster: URL
    let tintedMaster: URL
    let androidForeground: URL
}

func loadCGImage(from url: URL) -> CGImage {
    guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
          let cgImage = CGImageSourceCreateImageAtIndex(source, 0, nil) else {
        fatalError("Cannot read approved icon artwork: \(url.path)")
    }
    return cgImage
}

let root = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
let artworkDir = root.appendingPathComponent("assets/artwork", isDirectory: true)
let masters = IconMasterSet(
    defaultMaster: artworkDir.appendingPathComponent("koe-dayring-icon.png"),
    darkMaster: artworkDir.appendingPathComponent("koe-dayring-icon-dark.png"),
    tintedMaster: artworkDir.appendingPathComponent("koe-dayring-icon-tinted.png"),
    androidForeground: artworkDir.appendingPathComponent("koe-dayring-foreground.png")
)
let macArtworkInsetRatio: CGFloat = 100.0 / 1024.0
let androidAdaptiveForegroundMarginRatio: CGFloat = 1.0 / 18.0

let defaultImage = loadCGImage(from: masters.defaultMaster)
let darkImage = loadCGImage(from: masters.darkMaster)
let tintedImage = loadCGImage(from: masters.tintedMaster)
let androidForegroundImage = loadCGImage(from: masters.androidForeground)

let srgb = CGColorSpace(name: CGColorSpace.sRGB)!

func makeContext(pixels: Int, alpha: CGImageAlphaInfo) -> CGContext {
    let context = CGContext(
        data: nil,
        width: pixels,
        height: pixels,
        bitsPerComponent: 8,
        bytesPerRow: pixels * 4,
        space: srgb,
        bitmapInfo: alpha.rawValue
    )!
    context.interpolationQuality = .high
    return context
}

func pngData(from context: CGContext) -> Data {
    NSBitmapImageRep(cgImage: context.makeImage()!).representation(using: .png, properties: [:])!
}

func writeIfChanged(_ data: Data, to url: URL) throws {
    try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
    if (try? Data(contentsOf: url)) == data {
        return
    }
    try data.write(to: url, options: .atomic)
}

func relativePath(of url: URL) -> String {
    let prefix = root.path.hasSuffix("/") ? root.path : root.path + "/"
    return url.path.hasPrefix(prefix) ? String(url.path.dropFirst(prefix.count)) : url.path
}

struct DecodedImage: Equatable {
    let width: Int
    let height: Int
    let rgba: Data
}

func decodedPixels(from data: Data) -> DecodedImage? {
    guard let source = CGImageSourceCreateWithData(data as CFData, nil),
          let cgImage = CGImageSourceCreateImageAtIndex(source, 0, nil) else {
        return nil
    }
    let width = cgImage.width
    let height = cgImage.height
    guard width > 0, height > 0 else { return nil }
    let bytesPerRow = width * 4
    var rgba = Data(count: bytesPerRow * height)
    let drawn = rgba.withUnsafeMutableBytes { rawBuffer -> Bool in
        guard let baseAddress = rawBuffer.baseAddress,
              let context = CGContext(
                  data: baseAddress,
                  width: width,
                  height: height,
                  bitsPerComponent: 8,
                  bytesPerRow: bytesPerRow,
                  space: srgb,
                  bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
              ) else {
            return false
        }
        context.draw(cgImage, in: CGRect(x: 0, y: 0, width: width, height: height))
        return true
    }
    guard drawn else { return nil }
    return DecodedImage(width: width, height: height, rgba: rgba)
}

func imagesMatch(expected: Data, actual: Data) -> Bool {
    if expected == actual {
        return true
    }
    guard let expectedPixels = decodedPixels(from: expected),
          let actualPixels = decodedPixels(from: actual) else {
        return false
    }
    return expectedPixels == actualPixels
}

func syncTrackedIcon(_ data: Data, to url: URL, mismatches: inout [String]) throws {
    if checkOnly {
        guard let existing = try? Data(contentsOf: url), imagesMatch(expected: data, actual: existing) else {
            mismatches.append(relativePath(of: url))
            return
        }
        return
    }
    try writeIfChanged(data, to: url)
}

// Rasterize the same vectors as Icon Composer for the legacy ICNS fallback.
// The SVG fills supply the flat palette on systems without glass effects.
let macLayers = ["arc-recent", "arc-earlier", "bars", "bead"].map { name -> NSImageRep in
    let url = artworkDir.appendingPathComponent("AppIcon.icon/Assets/\(name).svg")
    guard let image = NSImageRep(contentsOf: url) else {
        fatalError("Cannot load macOS icon layer: \(url.path)")
    }
    return image
}

func renderMacIcon(pixels: Int) -> Data {
    let context = makeContext(pixels: pixels, alpha: .premultipliedLast)
    let side = CGFloat(pixels)
    let canvas = CGRect(x: 0, y: 0, width: side, height: side)
    let inset = side * macArtworkInsetRatio
    let bounds = canvas.insetBy(dx: inset, dy: inset)
    context.addPath(
        CGPath(
            roundedRect: bounds,
            cornerWidth: bounds.width * 2 / 9,
            cornerHeight: bounds.height * 2 / 9,
            transform: nil
        )
    )
    context.clip()
    let background = CGGradient(
        colorSpace: srgb,
        colorComponents: [0.175, 0.180, 0.205, 1, 0.082, 0.086, 0.102, 1],
        locations: nil, count: 2
    )!
    context.drawLinearGradient(background, start: CGPoint(x: 0, y: bounds.maxY),
                               end: CGPoint(x: 0, y: bounds.minY), options: [])
    NSGraphicsContext.saveGraphicsState()
    defer { NSGraphicsContext.restoreGraphicsState() }
    NSGraphicsContext.current = NSGraphicsContext(cgContext: context, flipped: false)
    for layer in macLayers {
        guard layer.draw(in: bounds) else { fatalError("Cannot draw macOS icon layer") }
    }
    return pngData(from: context)
}

func renderIOSIcon(from image: CGImage, pixels: Int) -> Data {
    let context = makeContext(pixels: pixels, alpha: .noneSkipLast)
    let side = CGFloat(pixels)
    context.draw(image, in: CGRect(x: 0, y: 0, width: side, height: side))
    return pngData(from: context)
}

func renderAndroidAdaptiveIcons(pixels: Int) -> (foreground: Data, monochrome: Data) {
    let context = makeContext(pixels: pixels, alpha: .premultipliedLast)
    let side = CGFloat(pixels)
    let margin = side * androidAdaptiveForegroundMarginRatio
    let bounds = CGRect(x: 0, y: 0, width: side, height: side).insetBy(dx: margin, dy: margin)
    context.draw(androidForegroundImage, in: bounds)
    let foreground = pngData(from: context)

    let monoRep = NSBitmapImageRep(
        bitmapDataPlanes: nil,
        pixelsWide: pixels,
        pixelsHigh: pixels,
        bitsPerSample: 8,
        samplesPerPixel: 4,
        hasAlpha: true,
        isPlanar: false,
        colorSpaceName: .calibratedRGB,
        bitmapFormat: .alphaNonpremultiplied,
        bytesPerRow: pixels * 4,
        bitsPerPixel: 32
    )!.retagging(with: .sRGB)!

    let fgBytes = context.data!.assumingMemoryBound(to: UInt8.self)
    let monoBytes = monoRep.bitmapData!
    for idx in 0..<(pixels * pixels) {
        let off = idx * 4
        let alpha = fgBytes[off + 3]
        if alpha == 0 {
            monoBytes[off] = 0
            monoBytes[off + 1] = 0
            monoBytes[off + 2] = 0
            monoBytes[off + 3] = 0
        } else {
            monoBytes[off] = 255
            monoBytes[off + 1] = 255
            monoBytes[off + 2] = 255
            monoBytes[off + 3] = alpha
        }
    }
    let monochrome = monoRep.representation(using: .png, properties: [:])!
    return (foreground, monochrome)
}

let iconsetDir = root.appendingPathComponent("build/macos/AppIcon.iconset", isDirectory: true)
let macSpecs: [(String, Int)] = [
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
]

// The pulse must survive at Finder and Dock sizes. Scan through the middle
// third, ignoring antialiased edges between bright strokes and dark gaps.
func hasDistinctPulse(_ png: Data) -> Bool {
    guard let image = decodedPixels(from: png) else { return false }
    let row = image.width * (image.height / 2)
    var bands: [Bool] = []
    for x in (image.width / 3)..<(image.width - image.width / 3) {
        let green = image.rgba[(row + x) * 4 + 1]
        guard green < 64 || green > 224 else { continue }
        let bright = green > 224
        if bands.last != bright { bands.append(bright) }
    }
    return bands == [false, true, false, true, false, true, false]
}

for (filename, pixels) in macSpecs {
    let png = renderMacIcon(pixels: pixels)
    if checkOnly && (32...128).contains(pixels) && !hasDistinctPulse(png) {
        fputs("FAIL: macos: \(filename) lacks three distinct high-contrast pulse bars\n", stderr)
        exit(1)
    }
    try writeIfChanged(png, to: iconsetDir.appendingPathComponent(filename))
    print("macos: \(filename) (\(pixels) px)")
}

var trackedMismatches: [String] = []

let iosIconsetDir = root.appendingPathComponent("platforms/ios/App/Assets.xcassets/AppIcon.appiconset", isDirectory: true)
let iosSpecs: [(String, CGImage)] = [
    ("AppIcon.png", defaultImage),
    ("AppIcon-Dark.png", darkImage),
    ("AppIcon-Tinted.png", tintedImage),
]
for (filename, image) in iosSpecs {
    try syncTrackedIcon(
        renderIOSIcon(from: image, pixels: 1024),
        to: iosIconsetDir.appendingPathComponent(filename),
        mismatches: &trackedMismatches
    )
    print("ios: \(filename) (1024 px)")
}

let androidResDir = root.appendingPathComponent("platforms/android/gradle-app/app/src/main/res", isDirectory: true)
let androidSpecs: [(String, Int)] = [
    ("mdpi", 108),
    ("hdpi", 162),
    ("xhdpi", 216),
    ("xxhdpi", 324),
    ("xxxhdpi", 432),
]

for (density, pixels) in androidSpecs {
    let dir = androidResDir.appendingPathComponent("mipmap-\(density)", isDirectory: true)
    let layers = renderAndroidAdaptiveIcons(pixels: pixels)
    try syncTrackedIcon(layers.foreground, to: dir.appendingPathComponent("ic_launcher_foreground.png"), mismatches: &trackedMismatches)
    try syncTrackedIcon(layers.monochrome, to: dir.appendingPathComponent("ic_launcher_monochrome.png"), mismatches: &trackedMismatches)
    print("android: mipmap-\(density)/ic_launcher_{foreground,monochrome}.png (\(pixels) px)")
}

if !trackedMismatches.isEmpty {
    for path in trackedMismatches {
        fputs("FAIL: tracked icon out of sync with artwork: \(path)\n", stderr)
    }
    fputs("Run `swift scripts/generate-app-icons.swift` to regenerate tracked icons.\n", stderr)
    exit(1)
}

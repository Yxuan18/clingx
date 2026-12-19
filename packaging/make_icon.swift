import AppKit

guard CommandLine.arguments.count >= 2 else { exit(2) }
let outURL = URL(fileURLWithPath: CommandLine.arguments[1])
let px = 1024
guard let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: px, pixelsHigh: px,
                                 bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true,
                                 isPlanar: false, colorSpaceName: .deviceRGB,
                                 bytesPerRow: 0, bitsPerPixel: 0),
      let ctx = NSGraphicsContext(bitmapImageRep: rep) else { exit(3) }

NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = ctx

let side = CGFloat(px)
let inset: CGFloat = 88
let rect = NSRect(x: inset, y: inset, width: side - inset * 2, height: side - inset * 2)
let path = NSBezierPath(roundedRect: rect, xRadius: 190, yRadius: 190)

let colors = [
    NSColor(calibratedRed: 0.12, green: 0.47, blue: 0.95, alpha: 1),
    NSColor(calibratedRed: 0.37, green: 0.24, blue: 0.86, alpha: 1)
]
NSGradient(colors: colors)?.draw(in: path, angle: -65)

NSColor.white.withAlphaComponent(0.13).setFill()
let gloss = NSBezierPath(roundedRect: NSRect(x: rect.minX + 28, y: rect.midY + 50,
                                             width: rect.width - 56, height: rect.height / 2 - 80),
                         xRadius: 160, yRadius: 160)
gloss.fill()

NSColor.white.withAlphaComponent(0.24).setStroke()
path.lineWidth = 10
path.stroke()

if let symbol = NSImage(systemSymbolName: "magnifyingglass", accessibilityDescription: nil) {
    let base = NSImage.SymbolConfiguration(pointSize: 380, weight: .semibold)
    let palette = NSImage.SymbolConfiguration(paletteColors: [NSColor.white])
    if let img = symbol.withSymbolConfiguration(base.applying(palette)) {
        let s = img.size
        let scale = min((rect.width * 0.62) / s.width, (rect.height * 0.62) / s.height)
        let w = s.width * scale
        let h = s.height * scale
        img.draw(in: NSRect(x: (side - w) / 2, y: (side - h) / 2, width: w, height: h),
                 from: .zero, operation: .sourceOver, fraction: 1,
                 respectFlipped: true, hints: nil)
    }
}

NSGraphicsContext.restoreGraphicsState()

guard let png = rep.representation(using: .png, properties: [:]) else { exit(4) }
try png.write(to: outURL)

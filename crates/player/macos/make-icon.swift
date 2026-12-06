// Draws the app icon (1024×1024 PNG): a rounded square in a deep blue-to-violet gradient with a white play triangle
// and two motion strokes for the "flick". Run once: `swift crates/player/macos/make-icon.swift <out.png>`; the bundle
// script turns the PNG into AppIcon.icns. Original artwork, MIT like the rest of the repository.
import AppKit

let size = 1024.0
let out = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "icon.png"
let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size), pixelsHigh: Int(size), bitsPerSample: 8,
                           samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
                           bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)

// macOS icon grid: the shape sits inside a 824-point square with a 185-point corner radius.
let inset = (size - 824) / 2
let body = NSBezierPath(roundedRect: NSRect(x: inset, y: inset, width: 824, height: 824), xRadius: 185, yRadius: 185)
NSGradient(colors: [NSColor(srgbRed: 0.16, green: 0.35, blue: 0.95, alpha: 1),
                    NSColor(srgbRed: 0.47, green: 0.22, blue: 0.86, alpha: 1)])!.draw(in: body, angle: -60)

// Play triangle, slightly right of centre so it looks centred.
let tri = NSBezierPath()
tri.move(to: NSPoint(x: 420, y: 330))
tri.line(to: NSPoint(x: 420, y: 694))
tri.line(to: NSPoint(x: 722, y: 512))
tri.close()
tri.lineJoinStyle = .round
tri.lineWidth = 36
NSColor.white.setFill()
NSColor.white.setStroke()
tri.fill()
tri.stroke()

// Two motion strokes to the left of the triangle.
for (y, x0) in [(420.0, 250.0), (604.0, 290.0)] {
  let s = NSBezierPath()
  s.move(to: NSPoint(x: x0, y: y))
  s.line(to: NSPoint(x: 360, y: y))
  s.lineWidth = 40
  s.lineCapStyle = .round
  NSColor(white: 1, alpha: 0.75).setStroke()
  s.stroke()
}

NSGraphicsContext.restoreGraphicsState()
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: out))

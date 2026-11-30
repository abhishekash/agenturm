// Snapshot exactly one visible window belonging to our test emulator PID.
// Never request screen-recording permission, capture the desktop, or select by title alone.
import AppKit
import CoreGraphics

func fail(_ reason: String) -> Never {
    FileHandle.standardError.write(Data((reason + "\n").utf8))
    exit(1)
}

let args = CommandLine.arguments
guard args.count == 5, let pid = Int(args[1]), let cols = Int(args[2]),
      let rows = Int(args[3]) else { fail("usage: capture-window GUI_PID COLS ROWS NEW.png") }
let file = URL(fileURLWithPath: args[4])
guard !FileManager.default.fileExists(atPath: file.path) else { fail("output already exists") }
let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                                         kCGNullWindowID) as? [[String: Any]] ?? []
let owned = windows.filter {
    ($0[kCGWindowOwnerPID as String] as? Int) == pid && ($0[kCGWindowLayer as String] as? Int) == 0
}
guard owned.count == 1, let id = owned[0][kCGWindowNumber as String] as? Int, id > 0 else {
    fail("expected one on-screen WezTerm window owned by the test GUI; found \(owned.count)")
}
let capture = Process()
capture.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
capture.arguments = ["-x", "-o", "-l\(id)", file.path]
try capture.run()
capture.waitUntilExit()
guard capture.terminationStatus == 0, let data = try? Data(contentsOf: file),
      let image = NSBitmapImageRep(data: data), image.pixelsWide >= 5 * cols,
      image.pixelsHigh >= 8 * rows else { fail("native window capture unavailable; not a visual pass") }
// Reject empty/solid/interstitial frames rather than trusting a successful screenshot exit.
var bright = 0, dark = 0
for y in stride(from: 2, to: image.pixelsHigh, by: 4) {
    for x in stride(from: 2, to: image.pixelsWide, by: 4) {
        guard let c = image.colorAt(x: x, y: y)?.usingColorSpace(.sRGB), c.alphaComponent > 0.9 else { continue }
        let light = (c.redComponent + c.greenComponent + c.blueComponent) / 3
        if light > 0.6 { bright += 1 }
        if light < 0.4 { dark += 1 }
    }
}
guard bright >= 30 && dark >= 30 else { fail("native capture lacks visible foreground/background") }
print("\(image.pixelsWide)x\(image.pixelsHigh)")

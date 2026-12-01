// Drive the same AppKit terminal view that hosts a local shell in SwiftTerm.
// Only this view draws into the bitmap; never read WindowServer, the desktop or other apps.
import AppKit
import Darwin
import SwiftTerm

struct Failure: LocalizedError {
    let errorDescription: String?
    init(_ reason: String) { errorDescription = reason }
}
func require(_ ok: Bool, _ why: String) throws { if !ok { throw Failure(why) } }

func run() throws {
    let args = CommandLine.arguments
    let env = ProcessInfo.processInfo.environment
    guard args.count == 6, let cols = Int(args[2]), let rows = Int(args[3]),
          let home = env["HOME"], let canary = env["AGENTURM_FIXTURE_CANARY"], !canary.isEmpty,
          FileManager.default.fileExists(atPath: home + "/.cockpit-visual-fixture") else {
        throw Failure("Use macos_terminal.py to create a fresh synthetic capture.")
    }
    let dir = URL(fileURLWithPath: args[4], isDirectory: true)
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let rect = NSRect(x: 0, y: 0, width: 720, height: 420)
    let window = NSWindow(contentRect: rect, styleMask: [.borderless], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    let view = LocalProcessTerminalView(frame: rect)
    guard let font = NSFont(name: "Menlo", size: 12) else { throw Failure("Menlo is unavailable") }
    view.font = font
    view.nativeForegroundColor = .white
    view.nativeBackgroundColor = .black
    window.contentView = view
    // Ask the view for its real cell advance; the scrollbar or side gutter is not a cell.
    view.resize(cols: cols + 1, rows: rows)
    let wider = view.getOptimalFrameSize().width
    view.resize(cols: cols, rows: rows)
    let size = view.getOptimalFrameSize().size
    let cellWidth = wider - size.width
    try require(cellWidth >= 5, "invalid native cell width")
    window.setContentSize(size)
    view.setFrameSize(size)
    let terminal = view.getTerminal()
    try require(terminal.cols == cols && terminal.rows == rows, "native grid is \(terminal.cols)x\(terminal.rows), expected \(cols)x\(rows)")
    // Never inherit a CI credential, a user's discovery root, or a terminal socket.
    let allowed = ["HOME","LANG","PATH","TERM","COLORTERM","TMPDIR","NO_COLOR","XDG_CONFIG_HOME",
                   "XDG_DATA_HOME","XDG_CACHE_HOME","XDG_STATE_HOME","XDG_RUNTIME_DIR"]
    view.startProcess(executable: args[1], args: ["cockpit", "--db", home + "/history.sqlite"],
                      environment: allowed.compactMap { key in env[key].map { key + "=" + $0 } },
                      currentDirectory: home)
    defer { if view.process.running { view.terminate() } }
    try require(view.process.shellPid > 0 && isatty(view.process.childfd) == 1, "no live native child PTY")

    // Use the emulator's width for continuation cells, not Unicode scalar count.
    func lines(_ style: CharacterStyle? = nil) -> [String] {
        (0..<rows).map { row in
            var line = "", col = 0
            while col < cols {
                guard let cell = terminal.getCharData(col: col, row: row) else { break }
                let ch = terminal.getCharacter(for: cell)
                line += ch == "\0" || !(style.map { cell.attribute.style.contains($0) } ?? true) ? " " : String(ch)
                col += max(1, Int(cell.width))
            }
            return line
        }
    }
    func wait(_ label: String, _ match: ([String]) -> Bool) throws -> [String] {
        let until = Date().addingTimeInterval(12)
        repeat {
            RunLoop.current.run(until: Date().addingTimeInterval(0.04))
            let frame = lines()
            try require(!frame.joined(separator: "\n").contains(canary), "private fixture canary visible; refusing capture")
            if match(frame) { return frame }
        } while view.process.running && Date() < until
        throw Failure("no \(label) in native view (child running: \(view.process.running), grid: \(terminal.cols)x\(terminal.rows))")
    }
    func roster(_ frame: [String]) -> Bool {
        frame.contains { $0.contains("›") && $0.contains("Checkout review") } &&
        !frame.contains { $0.contains("Command palette") || $0.contains("Loading task details") }
    }
    func save(_ name: String, _ frame: [String]) throws {
        let w = Int(ceil(view.bounds.width)), h = Int(ceil(view.bounds.height))
        guard let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h, bitsPerSample: 8,
                                            samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
                                            bytesPerRow: 0, bitsPerPixel: 0),
              let context = NSGraphicsContext(bitmapImageRep: bitmap) else { throw Failure("no AppKit bitmap") }
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = context
        view.nativeBackgroundColor.setFill()
        NSBezierPath(rect: view.bounds).fill()
        // The production TerminalView.draw implementation renders its own live terminal
        // buffer with Core Text. No ANSI replay or replacement text renderer is involved.
        view.draw(view.bounds)
        NSGraphicsContext.restoreGraphicsState()
        var dark = 0, bright = 0
        for y in stride(from: 2, to: h, by: 4) {
            for x in stride(from: 2, to: w, by: 4) {
                guard let c = bitmap.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) else { continue }
                let l = (c.redComponent + c.greenComponent + c.blueComponent) / 3
                if l < 0.4 { dark += 1 }; if l > 0.6 { bright += 1 }
            }
        }
        try require(bright > 30 && dark > 30, "empty native raster")
        if args[5].hasPrefix("after-") && (cols == 120 || name == "palette") {
            // A cell export can be correct even if the native renderer draws its box
            // glyph over the preceding age column. Look for its ink INSIDE its own cell.
            let row = rows / 2
            guard let col = (0..<cols).last(where: { terminal.getCharacter(col: $0, row: row) == "│" }),
                  let data = terminal.getCharData(col: col, row: row) else { throw Failure("native separator missing") }
            let ink: (CGFloat, CGFloat, CGFloat)
            switch data.attribute.fg {
            case let .trueColor(r, g, b): ink = (CGFloat(r)/255, CGFloat(g)/255, CGFloat(b)/255)
            case .defaultColor, .defaultInvertedColor: ink = (1, 1, 1)
            default: throw Failure("unexpected separator color")
            }
            let samples = Array(stride(from: h / 4, to: 3 * h / 4, by: 3))
            let aligned = (Int(floor(CGFloat(col) * cellWidth))..<Int(ceil(CGFloat(col + 1) * cellWidth))).contains { x in
                samples.filter { y in
                    guard let c = bitmap.colorAt(x: x, y: y)?.usingColorSpace(.sRGB), c.alphaComponent > 0.9 else { return false }
                    return abs(c.redComponent - ink.0) < 0.035 && abs(c.greenComponent - ink.1) < 0.035 && abs(c.blueComponent - ink.2) < 0.035
                }.count * 4 > samples.count * 3
            }
            try require(aligned, "vertical rule painted outside column \(col + 1) in the \(name) raster")
        }
        guard let png = bitmap.representation(using: .png, properties: [:]) else { throw Failure("PNG encode failed") }
        let base = args[5] + "-" + name
        try png.write(to: dir.appendingPathComponent(base + ".png"), options: .withoutOverwriting)
        try frame.joined(separator: "\n").write(to: dir.appendingPathComponent(base + ".txt"), atomically: true, encoding: .utf8)
    }
    let first = try wait("selected task", roster)
    let row = first.firstIndex { $0.contains("›") && $0.contains("Checkout review") }!
    try require(first.joined().contains("[All 5]") && first.joined().contains("支払い") && first.joined().contains("Ready"), "missing scope, Unicode or lifecycle")
    let before = args[5].hasPrefix("before-")
    if !before {
        try require(lines(.underline)[1].contains("1 Agents") && !lines(.underline)[1].contains("2 Activity"), "wrong native destination underline")
        try require(first.joined().contains("◇ Ready"), "missing recorded-state marker")
        let mono = env["NO_COLOR"] != nil
        var backgrounds = Set<Attribute.Color>()
        for y in 0..<rows { for x in 0..<cols {
            if let c = terminal.getCharData(col: x, row: y) { backgrounds.insert(c.attribute.bg) }
        } }
        if mono {
            try require(lines(.inverse)[row].contains("Checkout review") &&
                        backgrounds.allSatisfy { $0 == .defaultInvertedColor || $0 == .defaultColor },
                        "native monochrome selection or background is incorrect")
        } else {
            let canvas: Attribute.Color = args[5].contains("-bright-") ? .trueColor(red: 255, green: 255, blue: 255) : .trueColor(red: 21, green: 26, blue: 23)
            try require(backgrounds.contains(canvas), "saved theme canvas missing")
        }
        if cols == 120 { try require(first.joined().contains("Selected task"), "wide preview missing") }
    } else { try require(first.joined().contains("[1 Agents]"), "not the previous renderer") }
    if cols == 80 { try require(row + 1 == (before ? 9 : 8), "selected row was \(row + 1)") }
    try save("agents", first)
    if cols == 80 {
        view.send(txt: ":")
        let palette = try wait("command palette") { $0.joined().contains("Command palette") && $0.joined().contains("Search") }
        try save("palette", palette)
        view.send([27])
        let restored = try wait("restored roster", roster)
        let identity: (String) -> String = { $0.replacingOccurrences(of: #"\b\d+[smh] ago\b"#, with: "<age>", options: .regularExpression) }
        try require(identity(first[row]) == identity(restored[row]), "dismissal changed selection")
    }
    view.send(txt: "q")
    let deadline = Date().addingTimeInterval(3)
    while view.process.running && Date() < deadline { RunLoop.current.run(until: Date().addingTimeInterval(0.04)) }
    try require(!view.process.running, "fixture cockpit did not exit on q")
    print("Selected row \(row + 1); \(cols)x\(rows) via child PTY; native raster \(Int(ceil(size.width)))x\(Int(ceil(size.height)))")
}
do { try run() } catch {
    FileHandle.standardError.write(Data((error.localizedDescription + "\n").utf8))
    exit(1)
}

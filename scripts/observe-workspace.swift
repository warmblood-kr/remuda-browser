import AppKit
import Metal
let pid = Int(CommandLine.arguments[1])!
print("displays=\(NSScreen.screens.count) metal=\(MTLCreateSystemDefaultDevice() != nil) capture=\(CGPreflightScreenCaptureAccess()) input=\(CGPreflightPostEventAccess())")
var count = 0
for _ in 0..<80 {
    if kill(Int32(pid), 0) != 0 { break }
    let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
    let visible = windows.contains { w in
        guard w["kCGWindowOwnerPID"] as? Int == pid, w["kCGWindowLayer"] as? Int == 0,
              let box = w["kCGWindowBounds"] as? [String: Any],
              let width = box["Width"] as? Int, let height = box["Height"] as? Int,
              width > 400, height > 250, (w["kCGWindowAlpha"] as? Double ?? 0) > 0 else { return false }
        if count == 0 { print("owned onscreen window=\(width)x\(height)") }
        return true
    }
    count = visible ? count + 1 : 0
    if count >= 12 { print("stable owned workspace window"); exit(0) }
    Thread.sleep(forTimeInterval: 0.25)
}
print("no stable owned workspace window")
exit(1)

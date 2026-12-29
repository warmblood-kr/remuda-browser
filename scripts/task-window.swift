import AppKit
import Vision
let pid = Int32(CommandLine.arguments[1])!
func fail(_ label:String) -> Never { print("workspace check failed: " + label); exit(1) }
guard CGPreflightScreenCaptureAccess(), CGPreflightPostEventAccess(),
      let app = NSRunningApplication(processIdentifier: pid) else { fail("preflight") }
let image = URL(fileURLWithPath: CommandLine.arguments[2])
func pause(_ t: Double) { Thread.sleep(forTimeInterval:t) }
var bounds = CGRect.zero
var windowID = 0
func frame() -> [(String, CGPoint)] {
    let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly,.excludeDesktopElements], kCGNullWindowID) as? [[String:Any]] ?? []
    guard let w = windows.first(where:{ ($0["kCGWindowOwnerPID"] as? Int32) == pid && ($0["kCGWindowLayer"] as? Int) == 0 }),
          let id = w["kCGWindowNumber"] as? Int,
          let box = w["kCGWindowBounds"] as? NSDictionary,
          let b = CGRect(dictionaryRepresentation:box), b.width > 400, b.height > 250 else { return [] }
    if windowID != 0 && id != windowID { fail("changed window") }
    windowID = id
    bounds = b
    let p=Process()
    p.executableURL=URL(fileURLWithPath:"/usr/sbin/screencapture")
    p.arguments=["-x","-o","-l\(id)",image.path]
    try! p.run()
    p.waitUntilExit()
    guard p.terminationStatus == 0 else { fail("capture") }
    defer { try? FileManager.default.removeItem(at:image) }
    let request=VNRecognizeTextRequest()
    request.recognitionLevel = .accurate
    request.usesLanguageCorrection = false
    request.recognitionLanguages = ["en-US"]
    try! VNImageRequestHandler(url:image,options:[:]).perform([request])
    return (request.results ?? []).compactMap { observation in
        guard let text=observation.topCandidates(1).first else { return nil }
        var rect=observation.boundingBox
        if let range=text.string.range(of:"Tasks",options:.caseInsensitive),
           let sub=try? text.boundingBox(for:range) { rect=sub.boundingBox }
        return (text.string.lowercased().filter{$0.isLetter},CGPoint(x:b.minX+rect.midX*b.width,y:b.maxY-rect.midY*b.height))
    }
}
func click(_ target:String) {
    for i in 0..<10 {
        let rows=frame()
        if let row=rows.first(where:{$0.0.contains(target) && $0.1.x < bounds.minX+bounds.width*0.52 && (target != "tasks" || $0.1.y < bounds.minY+120)}) {
            guard app.isActive else { fail("focus") }
            for type in [CGEventType.mouseMoved,.leftMouseDown,.leftMouseUp] {
                CGEvent(mouseEventSource:nil,mouseType:type,mouseCursorPosition:row.1,mouseButton:.left)!.post(tap:.cghidEventTap)
                pause(0.09)
            }
            print("Selected " + target)
            pause(1.2)
            return
        }
        if i==9 { print("labels=\(rows.count)"); diagnostics(rows) }
        pause(0.6)
    }
    fail(target)
}
func diagnostics(_ rows:[(String,CGPoint)]) {
    let all=rows.map{$0.0}.joined()
    for key in ["sessions","chat","tasks","drive","summer","report","refresh","chosen","calendar","meadow","unavailable","denied","loading","failed","install","timeout","notconfigured","newtask","result","reply"] where all.contains(key) { print("visible " + key) }
}
pause(2)
app.activate(options:[.activateAllWindows])
pause(0.6)
click("tasks")
click("summerreport")
var seen=Set<String>()
for i in 0..<15 {
    let rows=frame()
    let all=rows.map{$0.0}.joined()
    for key in ["chosenresult","bluemeadow","calendarconfirmed"] where all.contains(key) { seen.insert(key) }
    if seen.count == 3 { print("Visible chosen result, exact synthetic answer and reason"); exit(0) }
    if i==0 || i==14 { diagnostics(rows) }
    if i>1 && app.isActive {
        let pt=CGPoint(x:bounds.minX+155,y:bounds.midY)
        let event=CGEvent(scrollWheelEvent2Source:nil,units:.pixel,wheelCount:1,wheel1:-100,wheel2:0,wheel3:0)!
        event.location=pt
        event.post(tap:.cghidEventTap)
    }
    pause(0.45)
}
fail("chosen result")

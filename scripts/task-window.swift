import AppKit
import Vision
let pid = Int32(CommandLine.arguments[1])!
func fail(_ label:String) -> Never { print("workspace check failed: " + label); exit(1) }
print("capture=\(CGPreflightScreenCaptureAccess()) input=\(CGPreflightPostEventAccess()) registeredAtLaunch=\(NSRunningApplication(processIdentifier:pid) != nil)")
guard CGPreflightScreenCaptureAccess() else { fail("capture permission") }
guard CGPreflightPostEventAccess() else { fail("input permission") }
for _ in 0..<80 {
    if NSRunningApplication(processIdentifier:pid) != nil { break }
    if kill(pid,0) != 0 { fail("app exited") }
    RunLoop.current.run(until:Date(timeIntervalSinceNow:0.15))
}
guard let app=NSRunningApplication(processIdentifier:pid) else { fail("app registration") }
print("registered candidate")
let image = URL(fileURLWithPath: CommandLine.arguments[2])
func pause(_ t: Double) { RunLoop.current.run(until:Date(timeIntervalSinceNow:t)) }
var bounds = CGRect.zero
var windowID = 0
func frame() -> [(String, CGPoint)] {
    let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly,.excludeDesktopElements], kCGNullWindowID) as? [[String:Any]] ?? []
    guard let w = windows.first(where:{ ($0["kCGWindowOwnerPID"] as? Int32) == pid && ($0["kCGWindowLayer"] as? Int) == 0 }),
          let id = w["kCGWindowNumber"] as? Int,
          let box = w["kCGWindowBounds"] as? NSDictionary,
          let b = CGRect(dictionaryRepresentation:box), b.width > 400, b.height > 250 else { return [] }
    if windowID != 0 && id != windowID { fail("changed window") }
    if windowID == 0 { print("owned window=\(b.width)x\(b.height)") }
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
    request.usesLanguageCorrection = true
    request.customWords = ["Tasks","Summer report","Blue meadow","Calendar confirmed","Chosen result","Choose this Inbox reply","Start with Codex"]
    request.recognitionLanguages = ["en-US"]
    guard let source=CIImage(contentsOf:image) else { fail("window image") }
    let scaled=source.transformed(by:CGAffineTransform(scaleX:2,y:2))
    try! VNImageRequestHandler(ciImage:scaled,options:[:]).perform([request])
    return (request.results ?? []).compactMap { observation in
        guard let text=observation.topCandidates(1).first else { return nil }
        var rect=observation.boundingBox
        if let key=focusWord, let range=text.string.range(of:key,options:.caseInsensitive),
           let sub=try? text.boundingBox(for:range) { rect=sub.boundingBox }
        return (text.string.lowercased().filter{$0.isLetter},CGPoint(x:b.minX+rect.midX*b.width,y:b.maxY-rect.midY*b.height))
    }
}
func diagnostics(_ rows:[(String,CGPoint)]) {
    let all=rows.map{$0.0}.joined()
    for key in ["sessions","chat","tasks","drive","summer","report","refresh","chosen","calendar","meadow","unavailable","denied","loading","failed","install","timeout","notconfigured","newtask","result","reply","start","codex","what","newlocal","confirm","cancel","choose","why","waiting","error","ready","inbox","assistant","assignment","history"] where all.contains(key) { print("visible " + key) }
}
var focusWord:String?
func front() {
    guard NSWorkspace.shared.frontmostApplication?.processIdentifier == pid else { fail("focus") }
}
func tap(_ pt:CGPoint) {
    front()
    for type in [CGEventType.mouseMoved,.leftMouseDown,.leftMouseUp] {
        CGEvent(mouseEventSource:nil,mouseType:type,mouseCursorPosition:pt,mouseButton:.left)!.post(tap:.cghidEventTap)
        pause(0.09)
    }
    pause(0.7)
}
func paste(_ value:String) {
    front()
    let board=NSPasteboard.general
    board.clearContents()
    board.setString(value,forType:.string)
    for down in [true,false] {
        let e=CGEvent(keyboardEventSource:nil,virtualKey:9,keyDown:down)!
        e.flags = .maskCommand
        e.post(tap:.cghidEventTap)
        pause(0.15)
    }
    pause(0.4)
    board.clearContents()
}
@discardableResult
func find(_ target:String, _ word:String?=nil, click:Bool=false, lower:Bool=false) -> CGPoint {
    focusWord=word
    defer { focusWord=nil }
    for i in 0..<14 {
        let rows=frame()
        let candidates=rows.filter { row in
            row.0.contains(target) && row.1.x < bounds.minX+bounds.width*0.52
        }.sorted { $0.1.y < $1.1.y }
        if let row=lower ? candidates.last : candidates.first,
           !lower || row.1.y > bounds.minY+54 {
            print("Observed " + target)
            if click { tap(row.1) }
            return row.1
        }
        if i==13 { diagnostics(rows) }
        pause(0.55)
    }
    fail(target)
}
pause(2)
app.activate(options:[.activateAllWindows])
pause(0.6)
find("tasks","Tasks",click:true)
let start=find("startwithcodex","Start")
let labels=frame()
if let field=labels.first(where:{$0.0.contains("wouldyou") || $0.0.contains("whatwould")}) {
    tap(field.1)
} else {
    let hint=find("newlocal","New")
    tap(CGPoint(x:hint.x+30,y:hint.y-30))
}
paste("Summer report")
find("summerreport")
find("startwithcodex","Start",click:true)
find("refresh","Refresh")
let reply=Process()
reply.executableURL=URL(fileURLWithPath:CommandLine.arguments[3])
reply.arguments=["-s","default","-e",try! String(contentsOfFile:CommandLine.arguments[4],encoding:.utf8)]
try! reply.run()
reply.waitUntilExit()
guard reply.terminationStatus==0 else { fail("synthetic reply") }
print("Sent one assigned Inbox reply")
find("tasks","Tasks",click:true,lower:true)
find("summerreport","Summer",click:true)
find("bluemeadow")
find("choosethisinbox","Choose",click:true)
let confirm=find("confirm","Confirm")
find("bluemeadow")
paste("Calendar confirmed")
find("calendarconfirmed")
tap(confirm)
var seen=Set<String>()
for i in 0..<15 {
    let rows=frame()
    let all=rows.map{$0.0}.joined()
    for key in ["chosenresult","bluemeadow","calendarconfirmed"] where all.contains(key) { seen.insert(key) }
    if seen.count == 3 { print("Visible chosen result, exact synthetic answer and reason"); exit(0) }
    if i==0 || i==14 { diagnostics(rows) }
    if i>1 && NSWorkspace.shared.frontmostApplication?.processIdentifier == pid {
        let pt=CGPoint(x:bounds.minX+155,y:bounds.midY)
        let event=CGEvent(scrollWheelEvent2Source:nil,units:.pixel,wheelCount:1,wheel1:-100,wheel2:0,wheel3:0)!
        event.location=pt
        event.post(tap:.cghidEventTap)
    }
    pause(0.45)
}
fail("chosen result")

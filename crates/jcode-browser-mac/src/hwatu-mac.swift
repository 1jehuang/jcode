// Native macOS hwatu daemon (M1): offscreen WKWebView speaking the same
// newline-delimited JSON socket protocol as Linux hwatud.
//
// Headless invariant: activation policy is `.prohibited` and every window
// is a borderless NSWindow at (-10000,-10000) that is never ordered front.
// There is intentionally no focus/hand-off path here; a human hand-off is
// the Linux daemon's `focus` verb, never this binary.
//
// M1 verbs: ping, open, list, close, eval, navigate, wait_load, snapshot,
// get_content, screenshot, check. Everything else replies err with the
// closest M1 verb named, so agents degrade cleanly to the relay daemon.
import Cocoa
import WebKit
import Foundation

let version = "0.1.0"
let build = "mac-m1"

final class NavDelegate: NSObject, WKNavigationDelegate {
    var onFinish: (() -> Void)?
    var onFail: ((String) -> Void)?
    func webView(_ w: WKWebView, didFinish n: WKNavigation!) { onFinish?() }
    func webView(_ w: WKWebView, didFail n: WKNavigation!, withError e: Error) {
        onFail?(e.localizedDescription)
    }
    func webView(_ w: WKWebView, didFailProvisionalNavigation n: WKNavigation!, withError e: Error) {
        onFail?(e.localizedDescription)
    }
}

/// Run `work` on the main thread and block for its result. The main
/// runloop stays free (app.run drives it), so WebKit IPC, navigation
/// callbacks, and evaluateJavaScript completions fire normally. Never
/// call this from the main thread itself.
func mainSync<T>(_ work: @escaping () -> T) -> T {
    var result: T!
    let sem = DispatchSemaphore(value: 0)
    DispatchQueue.main.async { result = work(); sem.signal() }
    sem.wait()
    return result
}

struct Window {
    let id: UInt64
    let view: WKWebView
    let delegate: NavDelegate
    var lastLoaded: Bool = false
}

var windows: [UInt64: Window] = [:]
var nextId: UInt64 = 1
// NOTE: WKProcessPool sharing is a no-op since macOS 12 (all views share
// the default pool automatically), so plain configurations are used.

func jsonError(_ message: String) -> String {
    let obj: [String: Any] = ["status": "err", "message": message]
    let data = try! JSONSerialization.data(withJSONObject: obj)
    return String(data: data, encoding: .utf8)!
}

func jsonOk(window: [String: Any]? = nil, windows ws: [[String: Any]]? = nil,
            value: Any? = nil, path: String? = nil, data: String? = nil) -> String {
    var obj: [String: Any] = ["status": "ok"]
    if let w = window { obj["window"] = w }
    if let ws = ws { obj["windows"] = ws }
    if let v = value { obj["value"] = v }
    if let p = path { obj["path"] = p }
    if let d = data { obj["data"] = d }
    let out = try! JSONSerialization.data(withJSONObject: obj)
    return String(data: out, encoding: .utf8)!
}

func info(_ id: UInt64) -> [String: Any] {
    let w = windows[id]!
    let (url, title): (String, String) = mainSync {
        (w.view.url?.absoluteString ?? "", w.view.title ?? "")
    }
    return ["id": id, "url": url, "title": title, "focused": false,
            "suspended": false, "mode": "headless"]
}

func makeView() -> (WKWebView, NavDelegate) {
    let view = WKWebView(frame: NSMakeRect(0, 0, 1024, 768))
    let d = NavDelegate()
    view.navigationDelegate = d
    let win = NSWindow(contentRect: NSMakeRect(-10000, -10000, 1024, 768),
                       styleMask: [.borderless], backing: .buffered, defer: false)
    win.contentView = view
    // orderBack keeps it in the hierarchy (JS runs) without ever mapping.
    win.orderBack(nil)
    // Retain the window via the view's window association for process life.
    objc_setAssociatedObject(view, "hwatu-win", win, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
    return (view, d)
}

/// Block (off the main thread) until the window's load settles.
/// Delegate callbacks fire on the free main runloop and wake us. The
/// hook install and the settled recheck run atomically on main, so a
/// load that finishes between the early check and the hook cannot be
/// missed: the recheck sees isLoading == false and wakes immediately.
func waitForLoad(_ w: Window, timeoutMs: Int) -> Bool {
    if mainSync({ !w.view.isLoading }) && w.lastLoaded { return true }
    let sem = DispatchSemaphore(value: 0)
    var failed: String?
    let d = w.delegate
    mainSync({
        let prevFinish = d.onFinish
        let prevFail = d.onFail
        d.onFinish = { d.onFinish = prevFinish; d.onFail = prevFail; sem.signal() }
        d.onFail = { msg in failed = msg; d.onFinish = prevFinish; d.onFail = prevFail; sem.signal() }
        // Atomic with the hook install: a load that settled in the gap
        // wakes now instead of sleeping the full timeout. lastLoaded is
        // not required here; isLoading == false means settled.
        if !w.view.isLoading { sem.signal() }
    })
    let ok = sem.wait(timeout: .now() + .milliseconds(timeoutMs)) == .success
    let settled = mainSync({ !w.view.isLoading })
    return ok && failed == nil && (settled || w.lastLoaded)
}

/// Run JS and block (off main) for the completion. Fires on the free
/// main runloop; no runloop spinning anywhere.
func runJS(_ view: WKWebView, _ js: String, timeoutMs: Int) -> (Any?, String?) {
    let sem = DispatchSemaphore(value: 0)
    var result: Any?
    var evalErr: String?
    mainSync({
        view.evaluateJavaScript(js) { v, e in
            if let e = e { evalErr = e.localizedDescription }
            else { result = v }
            sem.signal()
        }
    })
    if sem.wait(timeout: .now() + .milliseconds(timeoutMs)) == .timedOut {
        return (nil, "eval timed out after \(timeoutMs)ms")
    }
    if let err = evalErr { return (nil, err) }
    return (result, nil)
}

/// Snapshot PNG via completion + semaphore; no spinning.
func snapshotPNG(_ view: WKWebView) -> Data? {
    let sem = DispatchSemaphore(value: 0)
    var png: Data?
    mainSync({
        view.takeSnapshot(with: WKSnapshotConfiguration()) { img, _ in
            if let img = img, let rep = NSBitmapImageRep(data: img.tiffRepresentation!),
               let p = rep.representation(using: .png, properties: [:]) {
                png = p
            }
            sem.signal()
        }
    })
    _ = sem.wait(timeout: .now() + .seconds(10))
    return png
}

func snapshotText(_ view: WKWebView) -> String {
    let (v, _) = runJS(view, "document.body ? document.body.innerText.slice(0, 4000) : ''", timeoutMs: 5000)
    return (v as? String) ?? ""
}

func interactables(_ view: WKWebView) -> [[String: Any]] {
    let js = """
    (() => {
      const els = [...document.querySelectorAll('a,button,input,select,textarea,[role=button],[contenteditable]')];
      return els.slice(0, 120).map((e, i) => ({
        ref: i, tag: e.tagName.toLowerCase(),
        text: (e.innerText || e.value || e.getAttribute('aria-label') || '').slice(0, 120),
        href: e.href || null, type: e.type || null, name: e.name || null
      }));
    })()
    """
    let (v, _) = runJS(view, js, timeoutMs: 5000)
    return (v as? [[String: Any]]) ?? []
}

func handle(_ req: [String: Any]) -> String {
    guard let cmd = req["cmd"] as? String else {
        return jsonError("missing cmd")
    }
    let id = (req["id"] as? NSNumber)?.uint64Value
    let timeout = (req["timeout_ms"] as? NSNumber)?.intValue ?? 15000
    switch cmd {
    case "ping":
        return jsonOk(value: ["build": build, "version": version,
                              "engine": "wkwebview", "transport": "native",
                              "headless": true,
                              "caps": ["ping", "open", "list", "close", "eval",
                                       "navigate", "wait_load", "snapshot",
                                       "get_content", "screenshot", "check"]])
    case "open":
        let pair: (WKWebView, NavDelegate) = mainSync { makeView() }
        let (view, d) = pair
        let wid = nextId; nextId += 1
        windows[wid] = Window(id: wid, view: view, delegate: d)
        if let url = req["url"] as? String, !url.isEmpty {
            let u = url
            mainSync { _ = view.load(URLRequest(url: URL(string: u)!)) }
        }
        // mode is forced headless client-side; ignore anything else.
        return jsonOk(window: info(wid))
    case "list":
        return jsonOk(windows: windows.keys.sorted().map { info($0) })
    case "close":
        guard let id = id, windows[id] != nil else { return jsonError("unknown window") }
        windows.removeValue(forKey: id)
        return jsonOk()
    case "eval":
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        guard let js = req["js"] as? String else { return jsonError("eval needs js") }
        let (v, err) = runJS(w.view, js, timeoutMs: timeout)
        if let err = err { return jsonError(err) }
        return jsonOk(value: v ?? NSNull())
    case "navigate":
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        guard let url = req["url"] as? String else { return jsonError("navigate needs url") }
        mainSync { _ = w.view.load(URLRequest(url: URL(string: url)!)) }
        var mw = w; mw.lastLoaded = false; windows[id] = mw
        let ok = waitForLoad(mw, timeoutMs: timeout)
        if ok { var done = mw; done.lastLoaded = true; windows[id] = done }
        if !ok { return jsonError("navigate timed out") }
        return jsonOk(value: ["navigated": true, "url": w.view.url?.absoluteString ?? url])
    case "wait_load":
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        if !waitForLoad(w, timeoutMs: timeout) { return jsonError("wait_load timed out") }
        return jsonOk()
    case "snapshot":
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        let (sv, _) = runJS(w.view, "({y: window.scrollY, max_y: Math.max(0, document.body ? document.body.scrollHeight - window.innerHeight : 0)})", timeoutMs: 5000)
        let sd = sv as? [String: Any]
        let sy = (sd?["y"] as? NSNumber)?.doubleValue ?? 0
        let smax = (sd?["max_y"] as? NSNumber)?.doubleValue ?? 0
        return jsonOk(value: ["url": w.view.url?.absoluteString ?? "",
                              "title": w.view.title ?? "",
                              "text": snapshotText(w.view),
                              "interactables": interactables(w.view),
                              "scroll": ["y": sy, "max_y": smax]])
    case "get_content":
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        let format = (req["format"] as? String) ?? "text"
        let js: String
        switch format {
        case "html": js = "document.documentElement.outerHTML.slice(0, 200000)"
        case "title": js = "document.title"
        case "links": js = "JSON.stringify([...document.querySelectorAll('a[href]')].slice(0,200).map(a=>({text:(a.innerText||'').slice(0,120),href:a.href})))"
        default: js = "document.body ? document.body.innerText.slice(0, 200000) : ''"
        }
        let (v, err) = runJS(w.view, js, timeoutMs: timeout)
        if let err = err { return jsonError(err) }
        if format == "links" {
            let arr = ((v as? String)?.data(using: .utf8)).flatMap {
                try? JSONSerialization.jsonObject(with: $0) as? [[String: Any]]
            } ?? []
            return jsonOk(value: ["content": arr])
        }
        return jsonOk(value: ["content": (v as? String) ?? ""])
    case "screenshot":
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        guard let png = snapshotPNG(w.view) else { return jsonError("screenshot failed") }
        if (req["data"] as? Bool) == true || (req["data"] as? NSNumber)?.boolValue == true {
            return jsonOk(data: png.base64EncodedString())
        }
        let fallback = NSTemporaryDirectory() + "hwatu-mac-\(id).png"
        let path = (req["path"] as? String) ?? fallback
        try? png.write(to: URL(fileURLWithPath: path))
        return jsonOk(path: path)
    case "check":
        // One-roundtrip verify: open headless, load, eval, shot, close.
        guard let url = req["url"] as? String else { return jsonError("check needs url") }
        let pair: (WKWebView, NavDelegate) = mainSync { makeView() }
        let (view, d) = pair
        let wid = nextId; nextId += 1
        windows[wid] = Window(id: wid, view: view, delegate: d)
        mainSync { _ = view.load(URLRequest(url: URL(string: url)!)) }
        var w = windows[wid]!
        let ok = waitForLoad(w, timeoutMs: timeout)
        w.lastLoaded = ok; windows[wid] = w
        var evalResult: Any? = NSNull()
        if let js = req["eval"] as? String, !js.isEmpty {
            let (v, err) = runJS(view, js, timeoutMs: timeout)
            if let err = err { windows.removeValue(forKey: wid); return jsonError(err) }
            evalResult = v ?? NSNull()
        }
        var shotPath: String? = nil
        if req["shot"] != nil || req["shot_path"] != nil || (req["shot_data"] as? Bool) == true {
            if let png = snapshotPNG(view) {
                let p = (req["shot_path"] as? String) ?? (NSTemporaryDirectory() + "hwatu-mac-check-\(wid).png")
                try? png.write(to: URL(fileURLWithPath: p))
                shotPath = p
            }
        }
        let (title, finalUrl): (String, String) = mainSync {
            (view.title ?? "", view.url?.absoluteString ?? url)
        }
        windows.removeValue(forKey: wid)
        var val: [String: Any] = ["url": finalUrl, "title": title, "eval": evalResult as Any]
        if let s = shotPath { val["shot"] = s }
        return jsonOk(value: val)
    default:
        return jsonError("unsupported on mac native M1: \(cmd) (use open/eval/snapshot/screenshot/check)")
    }
}

// ---- socket server: one JSON line per connection, like hwatud ----
func socketPath() -> String {
    if let e = ProcessInfo.processInfo.environment["HWATU_NATIVE_SOCKET"], !e.isEmpty { return e }
    return NSHomeDirectory() + "/.hwatu/hwatu.sock"
}

func serve() {
    let path = socketPath()
    try? FileManager.default.createDirectory(atPath: (path as NSString).deletingLastPathComponent,
                                             withIntermediateDirectories: true)
    try? FileManager.default.removeItem(atPath: path)
    let fd = socket(AF_UNIX, SOCK_STREAM, 0)
    var addr = sockaddr_un()
    addr.sun_family = sa_family_t(AF_UNIX)
    withUnsafeMutableBytes(of: &addr.sun_path) { ptr in
        path.withCString { c in _ = strncpy(ptr.baseAddress!.assumingMemoryBound(to: CChar.self), c, 103) }
    }
    let len = socklen_t(MemoryLayout<sockaddr_un>.size(ofValue: addr))
    withUnsafePointer(to: addr) { p in
        p.withMemoryRebound(to: sockaddr.self, capacity: 1) { s in
            _ = bind(fd, s, len)
            _ = listen(fd, 64)
        }
    }
    print("hwatu-mac listening on \(path)")
    fflush(stdout)
    while true {
        let cfd = accept(fd, nil, nil)
        if cfd < 0 { continue }
        // Read one JSON line (chunked; requests are small).
        var bytes: [UInt8] = []
        var chunk = [UInt8](repeating: 0, count: 8192)
        var complete = false
        while !complete {
            let n = chunk.withUnsafeMutableBytes { recv(cfd, $0.baseAddress!, $0.count, 0) }
            if n <= 0 { break }
            bytes.append(contentsOf: chunk[0..<n])
            if bytes.contains(10) || bytes.count > 32 * 1024 * 1024 { complete = true }
        }
        if !bytes.isEmpty {
            let line = String(bytes: bytes, encoding: .utf8)?
                .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            // handle() runs on this worker thread: WebKit calls hop to
            // main via mainSync while the main runloop stays free, so
            // loads/eval/snapshot completions always fire.
            var reply = jsonError("empty request")
            if !line.isEmpty {
                if let data = line.data(using: .utf8),
                   let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
                    reply = handle(obj)
                } else {
                    reply = jsonError("invalid JSON")
                }
            }
            reply.withCString { p in _ = send(cfd, p, strlen(p), 0) }
            "\n".withCString { p in _ = send(cfd, p, 1, 0) }
        }
        close(cfd)
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
// Pre-warm WebKit on the main thread: the first WKWebView init must run
// on main (EXC_BREAKPOINT in runInitializationCode otherwise), and ping
// never creates a view, so a first open would otherwise init off-main.
let (_warmView, _) = makeView()
DispatchQueue.global().async { serve() }
app.run()

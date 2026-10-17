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
    var wid: UInt64 = 0
    func webView(_ w: WKWebView, didFinish n: WKNavigation!) { onFinish?() }
    func webView(_ w: WKWebView, didFail n: WKNavigation!, withError e: Error) {
        appendNetworkErr(wid: wid, text: "navigation failed: \(e.localizedDescription)",
                         page: w.url?.absoluteString ?? "")
        netRecordFail(wid: wid, url: w.url?.absoluteString ?? "",
                      text: e.localizedDescription)
        onFail?(e.localizedDescription)
    }
    func webView(_ w: WKWebView, didFailProvisionalNavigation n: WKNavigation!, withError e: Error) {
        let pending = netPending[wid] ?? w.url?.absoluteString ?? ""
        appendNetworkErr(wid: wid, text: "navigation failed: \(e.localizedDescription)",
                         page: pending)
        netRecordFail(wid: wid, url: pending, text: e.localizedDescription)
        onFail?(e.localizedDescription)
    }
    func webView(_ w: WKWebView, decidePolicyFor a: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        if let url = a.request.url?.absoluteString {
            netRecordStart(wid: wid, method: a.request.httpMethod ?? "GET", url: url)
            netPending[wid] = url
        }
        decisionHandler(.allow)
    }
    func webView(_ w: WKWebView, decidePolicyFor r: WKNavigationResponse,
                 decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
        if let resp = r.response as? HTTPURLResponse, resp.statusCode >= 400 {
            appendNetworkErr(wid: wid, text: "HTTP \(resp.statusCode) \(resp.url?.absoluteString ?? "")",
                             page: w.url?.absoluteString ?? "")
        }
        if let resp = r.response as? HTTPURLResponse,
           let url = resp.url?.absoluteString {
            netRecordResponse(wid: wid, url: url, status: resp.statusCode,
                              mime: resp.mimeType)
        }
        decisionHandler(.allow)
    }
}

/// Append a network-level failure from outside the message handler.
/// Always called on main (delegate callbacks are main-thread).
func appendNetworkErr(wid: UInt64, text: String, page: String) {
    var buf = consoleLog[wid] ?? []
    buf.append(ConsoleEntry(kind: "network", level: "error", text: text, page: page))
    if buf.count > 500 { buf.removeFirst(buf.count - 500) }
    consoleLog[wid] = buf
}

/// One structured network log entry per window. navigationStartMs is
/// wall-clock ms; entries complete when the response arrives or the
/// navigation fails. Bounded at 500 entries like Linux.
struct NetEntry {
    var method: String
    var url: String
    var status: Int?
    var mime: String?
    var startMs: Double
    var durationMs: Double?
    var failed: String?
    func dict(isMain: Bool) -> [String: Any] {
        var d: [String: Any] = ["method": method, "url": url,
                                "type": isMain ? "document" : mimeType(),
                                "start_ms": startMs]
        if let s = status { d["status"] = s }
        if let m = mime { d["mime"] = m }
        if let t = durationMs { d["duration_ms"] = t }
        if let f = failed { d["failed"] = f }
        return d
    }
    func mimeType() -> String {
        let m = (mime ?? "").lowercased()
        if m.contains("css") { return "stylesheet" }
        if m.contains("javascript") || m.contains("ecmascript") { return "script" }
        if m.hasPrefix("image/") { return "image" }
        if m.hasPrefix("font/") || m.contains("font-") { return "font" }
        if m.contains("json") || m.contains("xml") { return "xhr" }
        if m.hasPrefix("video/") || m.hasPrefix("audio/") { return "media" }
        return "other"
    }
}

var netLog: [UInt64: [NetEntry]] = [:]
/// Start timestamps for in-flight navigations, keyed by window then URL.
var netInflight: [UInt64: [String: Double]] = [:]
/// Last requested URL per window (provisional failures have no committed URL).
var netPending: [UInt64: String] = [:]

/// M6 profiles: per-name persistent data stores. Same name shares
/// cookies/storage; different names isolate; absent is the persistent
/// default. Matches the Linux profile contract. Must be touched on
/// main (WebKit objects).
var profileStores: [String: WKWebsiteDataStore] = [:]

/// Window id to profile name, for clear-site-data scoping.
var windowProfile: [UInt64: String] = [:]

func storeForProfile(_ name: String?) -> WKWebsiteDataStore {
    let key = (name?.isEmpty == false) ? name! : "default"
    if let s = profileStores[key] { return s }
    // Stable identifier per profile name so cookies/storage survive
    // daemon restarts. Manifest maps name to UUID string.
    let fm = FileManager.default
    let dir = NSHomeDirectory() + "/.hwatu/profiles"
    try? fm.createDirectory(atPath: dir, withIntermediateDirectories: true)
    let manifest = dir + "/manifest.json"
    var map: [String: String] = [:]
    if let data = try? Data(contentsOf: URL(fileURLWithPath: manifest)),
       let obj = try? JSONSerialization.jsonObject(with: data) as? [String: String] {
        map = obj
    }
    let idStr: String
    if let existing = map[key] {
        idStr = existing
    } else {
        idStr = UUID().uuidString
        map[key] = idStr
        if let data = try? JSONSerialization.data(withJSONObject: map) {
            try? data.write(to: URL(fileURLWithPath: manifest))
        }
    }
    let store: WKWebsiteDataStore
    if let uuid = UUID(uuidString: idStr) {
        store = WKWebsiteDataStore(forIdentifier: uuid)
    } else {
        store = WKWebsiteDataStore.default()
    }
    profileStores[key] = store
    return store
}

func netNowMs() -> Double { Date().timeIntervalSince1970 * 1000.0 }

func netRecordStart(wid: UInt64, method: String, url: String) {
    var buf = netLog[wid] ?? []
    buf.append(NetEntry(method: method, url: url, status: nil, mime: nil,
                        startMs: netNowMs(), durationMs: nil, failed: nil))
    if buf.count > 500 { buf.removeFirst(buf.count - 500) }
    netLog[wid] = buf
    var fl = netInflight[wid] ?? [:]
    fl[url] = netNowMs()
    netInflight[wid] = fl
}

func netRecordResponse(wid: UInt64, url: String, status: Int, mime: String?) {
    guard var buf = netLog[wid] else { return }
    if let i = buf.lastIndex(where: { $0.url == url && $0.status == nil && $0.failed == nil }) {
        buf[i].status = status
        buf[i].mime = mime
        buf[i].durationMs = netNowMs() - buf[i].startMs
        netLog[wid] = buf
    }
    netInflight[wid]?.removeValue(forKey: url)
}

func netRecordFail(wid: UInt64, url: String, text: String) {
    guard var buf = netLog[wid] else { return }
    if let i = buf.lastIndex(where: { $0.url == url && $0.status == nil && $0.failed == nil }) {
        buf[i].failed = text
        buf[i].durationMs = netNowMs() - buf[i].startMs
        netLog[wid] = buf
    } else {
        buf.append(NetEntry(method: "GET", url: url, status: nil, mime: nil,
                            startMs: netNowMs(), durationMs: 0, failed: text))
        if buf.count > 500 { buf.removeFirst(buf.count - 500) }
        netLog[wid] = buf
    }
    netInflight[wid]?.removeValue(forKey: url)
}

/// One console/error entry per window. Appended on the main thread by the
/// script message handler; read via mainSync. Bounded at 500 entries.
struct ConsoleEntry {
    let kind: String
    let level: String
    let text: String
    let page: String
    func dict() -> [String: Any] {
        ["kind": kind, "level": level, "text": text, "page": page]
    }
}

var consoleLog: [UInt64: [ConsoleEntry]] = [:]

/// Routes page console/error messages to the owning window's buffer.
/// The window id is captured per view at creation.
final class ConsoleHandler: NSObject, WKScriptMessageHandler {
    let wid: UInt64
    init(_ wid: UInt64) { self.wid = wid }
    func userContentController(_ c: WKUserContentController, didReceive m: WKScriptMessage) {
        guard let body = m.body as? [String: Any] else { return }
        let page = (m.webView?.url?.absoluteString) ?? ""
        var buf = consoleLog[wid] ?? []
        buf.append(ConsoleEntry(
            kind: (body["kind"] as? String) ?? "console",
            level: (body["level"] as? String) ?? "log",
            text: (body["text"] as? String) ?? "",
            page: page))
        if buf.count > 500 { buf.removeFirst(buf.count - 500) }
        consoleLog[wid] = buf
    }
}

/// Injected at document start, before any page code runs. Wraps
/// console.* and captures errors/rejections; posts to the native handler.
/// Deliberately stringifies args (structured-clone would cross the bridge
/// as opaque); 4KB cap per entry keeps the buffer bounded.
let consoleScript = """
(function() {
  if (window.__hwatu_console) return;
  window.__hwatu_console = true;
  function send(kind, level, text) {
    try { window.webkit.messageHandlers.hwatuConsole.postMessage(
      {kind: kind, level: level, text: String(text).slice(0, 4096)}); } catch (e) {}
  }
  function fmt(args) {
    return args.map(function(a) {
      if (typeof a === 'string') return a;
      try { return JSON.stringify(a); } catch (e) { return String(a); }
    }).join(' ');
  }
  ['log','info','warn','error','debug'].forEach(function(m) {
    var orig = console[m];
    console[m] = function() {
      send('console', m === 'warn' ? 'warn' : (m === 'error' ? 'error' : 'log'), fmt([].slice.call(arguments)));
      return orig.apply(console, arguments);
    };
  });
  window.addEventListener('error', function(e) {
    send('exception', 'error', (e.message || 'script error') + (e.filename ? ' @ ' + e.filename + ':' + e.lineno : ''));
  });
  window.addEventListener('unhandledrejection', function(e) {
    var r = e.reason;
    send('exception', 'error', 'unhandled rejection: ' + (r && r.stack ? r.stack : (r ? String(r).slice(0, 1000) : 'unknown')));
  });
})();
"""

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
    if let data = try? JSONSerialization.data(withJSONObject: obj),
       let s = String(data: data, encoding: .utf8) { return s }
    return "{\"status\":\"err\",\"message\":\"serialization failed\"}"
}

func jsonOk(window: [String: Any]? = nil, windows ws: [[String: Any]]? = nil,
            value: Any? = nil, path: String? = nil, data: String? = nil) -> String {
    var obj: [String: Any] = ["status": "ok"]
    if let w = window { obj["window"] = w }
    if let ws = ws { obj["windows"] = ws }
    if let v = value { obj["value"] = v }
    if let p = path { obj["path"] = p }
    if let d = data { obj["data"] = d }
    // Never crash the daemon on an unserializable page value (NaN /
    // Infinity from animation timings): answer err instead.
    if JSONSerialization.isValidJSONObject(obj),
       let out = try? JSONSerialization.data(withJSONObject: obj),
       let s = String(data: out, encoding: .utf8) { return s }
    return jsonError("unserializable page value (non-finite number in result)")
}

func info(_ id: UInt64) -> [String: Any] {
    let w = windows[id]!
    let (url, title): (String, String) = mainSync {
        (w.view.url?.absoluteString ?? "", w.view.title ?? "")
    }
    return ["id": id, "url": url, "title": title, "focused": false,
            "suspended": false, "mode": "headless"]
}

func makeView(wid: UInt64, profile: String?) -> (WKWebView, NavDelegate) {
    let cfg = WKWebViewConfiguration()
    cfg.websiteDataStore = storeForProfile(profile)
    let script = WKUserScript(source: consoleScript,
                              injectionTime: .atDocumentStart,
                              forMainFrameOnly: false)
    cfg.userContentController.addUserScript(script)
    // M7 virtual clock: same wrapper as Linux hwatud clock.rs, embedded
    // at build time from src/clock.js. Dormant passthrough until first
    // pause/step/set, so ordinary pages behave natively.
    let clock = WKUserScript(source: clockJS,
                             injectionTime: .atDocumentStart,
                             forMainFrameOnly: false)
    cfg.userContentController.addUserScript(clock)
    let console = ConsoleHandler(wid)
    cfg.userContentController.add(console, name: "hwatuConsole")
    let view = WKWebView(frame: NSMakeRect(0, 0, 1024, 768), configuration: cfg)
    let d = NavDelegate()
    d.wid = wid
    view.navigationDelegate = d
    let win = NSWindow(contentRect: NSMakeRect(-10000, -10000, 1024, 768),
                       styleMask: [.borderless], backing: .buffered, defer: false)
    win.contentView = view
    // orderBack keeps it in the hierarchy (JS runs) without ever mapping.
    win.orderBack(nil)
    // Retain the window and handler via the view for process life.
    objc_setAssociatedObject(view, "hwatu-win", win, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
    objc_setAssociatedObject(view, "hwatu-console", console, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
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

/// Decode a PNG file to RGBA bytes + size via CoreGraphics.
func decodePNG(_ path: String) -> (w: Int, h: Int, px: [UInt8])? {
    guard let src = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil),
          let img = CGImageSourceCreateImageAtIndex(src, 0, nil) else { return nil }
    let w = img.width, h = img.height
    var px = [UInt8](repeating: 0, count: w * h * 4)
    guard let ctx = CGContext(data: &px, width: w, height: h, bitsPerComponent: 8,
                              bytesPerRow: w * 4, space: CGColorSpaceCreateDeviceRGB(),
                              bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return nil }
    ctx.draw(img, in: CGRect(x: 0, y: 0, width: w, height: h))
    return (w, h, px)
}

func decodePNGData(_ data: Data) -> (w: Int, h: Int, px: [UInt8])? {
    guard let src = CGImageSourceCreateWithData(data as CFData, nil),
          let img = CGImageSourceCreateImageAtIndex(src, 0, nil) else { return nil }
    let w = img.width, h = img.height
    var px = [UInt8](repeating: 0, count: w * h * 4)
    guard let ctx = CGContext(data: &px, width: w, height: h, bitsPerComponent: 8,
                              bytesPerRow: w * 4, space: CGColorSpaceCreateDeviceRGB(),
                              bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return nil }
    ctx.draw(img, in: CGRect(x: 0, y: 0, width: w, height: h))
    return (w, h, px)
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
                                       "get_content", "screenshot", "check",
                                       "click", "type", "scroll", "press", "console",
                                       "motion", "seek", "expect", "resize", "diff", "net",
                                       "clear_site_data", "clock"]])
    case "open":
        let wid = nextId; nextId += 1
        let prof = req["profile"] as? String
        let pair: (WKWebView, NavDelegate) = mainSync { makeView(wid: wid, profile: prof) }
        let (view, d) = pair
        windows[wid] = Window(id: wid, view: view, delegate: d)
        if let p = prof, !p.isEmpty { mainSync { windowProfile[wid] = p; return () } }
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
        mainSync { consoleLog.removeValue(forKey: id); netLog.removeValue(forKey: id); netPending.removeValue(forKey: id); windowProfile.removeValue(forKey: id); return () }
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
        let wid = nextId; nextId += 1
        let cprof = req["profile"] as? String
        let pair: (WKWebView, NavDelegate) = mainSync { makeView(wid: wid, profile: cprof) }
        let (view, d) = pair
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
    case "click":
        // M2 JS synthesis (untrusted: isTrusted === false). trusted:true
        // needs compositor input injection, honestly rejected.
        if (req["trusted"] as? Bool) == true || (req["trusted"] as? NSNumber)?.boolValue == true {
            return jsonError("trusted click unsupported on mac native (JS synthesis is untrusted); use the relay")
        }
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        let sel = req["selector"] as? String
        let nth = (req["nth"] as? NSNumber)?.intValue
        let cont = req["contains"] as? String
        let rf = (req["ref"] as? NSNumber)?.intValue
        guard sel != nil || rf != nil else { return jsonError("click needs selector or ref") }
        // Resolve target, scroll into view, dispatch pointer sequence.
        let clickJS = """
        (() => {
          const scope = \(sel != nil ? "\"\(sel!.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\""))\"" : "null");
          const sub = \(cont != nil ? "\"\(cont!.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\""))\"" : "null");
          const nth = \(nth ?? 0);
          const ref = \(rf ?? -1);
          let els;
          if (ref >= 0) {
            els = [...document.querySelectorAll('a,button,input,select,textarea,[role=button],[contenteditable]')];
          } else {
            els = scope ? [...document.querySelectorAll(scope)] : [];
          }
          if (sub) els = els.filter(e => (e.innerText || e.value || '').includes(sub));
          const e = ref >= 0 ? els[ref] : els[nth];
          if (!e) return {error: "stale target", matches: els.length};
          e.scrollIntoView({block: "center"});
          const r = e.getBoundingClientRect();
          const cx = r.x + r.width/2, cy = r.y + r.height/2;
          const opts = {bubbles: true, cancelable: true, clientX: cx, clientY: cy};
          e.dispatchEvent(new PointerEvent('pointerdown', opts));
          e.dispatchEvent(new MouseEvent('mousedown', opts));
          e.focus && e.focus();
          e.dispatchEvent(new PointerEvent('pointerup', opts));
          e.dispatchEvent(new MouseEvent('mouseup', opts));
          e.dispatchEvent(new MouseEvent('click', opts));
          return {clicked: {matches: els.length, tag: e.tagName.toLowerCase(),
                            text: (e.innerText || e.value || '').slice(0, 120)}};
        })()
        """
        let (v, err) = runJS(w.view, clickJS, timeoutMs: timeout)
        if let err = err { return jsonError(err) }
        let d = (v as? [String: Any]) ?? [:]
        if let em = d["error"] as? String {
            return jsonError("click \(em) (matches: \((d["matches"] as? NSNumber)?.intValue ?? 0))")
        }
        return jsonOk(value: ["clicked": d["clicked"] ?? [:],
                              "url": mainSync({ w.view.url?.absoluteString ?? "" })])
    case "type":
        if (req["trusted"] as? Bool) == true || (req["trusted"] as? NSNumber)?.boolValue == true {
            return jsonError("trusted type unsupported on mac native (JS synthesis is untrusted); use the relay")
        }
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        guard let text = req["text"] as? String else { return jsonError("type needs text") }
        let tsel = req["selector"] as? String
        let tnth = (req["nth"] as? NSNumber)?.intValue
        let tcont = req["contains"] as? String
        let trf = (req["ref"] as? NSNumber)?.intValue
        guard tsel != nil || trf != nil else { return jsonError("type needs selector or ref") }
        let escaped = text.replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "\"", with: "\\\"")
            .replacingOccurrences(of: "\n", with: "\\n")
        let clearV = ((req["clear"] as? NSNumber)?.boolValue) ?? true
        let enterV = ((req["enter"] as? Bool) == true) || ((req["enter"] as? NSNumber)?.boolValue == true)
        let tscope = tsel != nil ? "\"\(tsel!.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\""))\"" : "null"
        let tsub = tcont != nil ? "\"\(tcont!.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\""))\"" : "null"
        let typeJS = """
        (() => {
          const scope = \(tscope);
          const sub = \(tsub);
          const nth = \(tnth ?? 0);
          const ref = \(trf ?? -1);
          let els;
          if (ref >= 0) {
            els = [...document.querySelectorAll('a,button,input,select,textarea,[role=button],[contenteditable]')];
          } else {
            els = scope ? [...document.querySelectorAll(scope)] : [];
          }
          if (sub) els = els.filter(e => (e.innerText || e.value || '').includes(sub));
          const e = ref >= 0 ? els[ref] : els[nth];
          if (!e) return {error: "no match", matches: els.length};
          const tag = e.tagName.toLowerCase();
          if (tag === 'select') {
            const opt = [...e.options].find(o => o.text.includes("\(escaped)") || o.value === "\(escaped)");
            if (!opt) return {error: "no matching option", matches: els.length};
            e.value = opt.value;
          } else if (tag === 'input' && (e.type === 'checkbox' || e.type === 'radio')) {
            e.checked = true;
          } else if (e.isContentEditable) {
            e.focus();
            document.execCommand('selectAll', false, null);
            document.execCommand('insertText', false, "\(escaped)");
          } else {
            e.focus();
            \(clearV ? "e.value = \"\";" : "")
            const setter = Object.getOwnPropertyDescriptor(
              e instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype, 'value')?.set
              || Object.getOwnPropertyDescriptor(Object.getPrototypeOf(e), 'value')?.set;
            if (setter) setter.call(e, e.value + "\(escaped)");
            else e.value = (e.value || "") + "\(escaped)";
          }
          e.dispatchEvent(new Event('input', {bubbles: true}));
          e.dispatchEvent(new Event('change', {bubbles: true}));
          \(enterV ? "e.dispatchEvent(new KeyboardEvent('keydown', {bubbles: true, cancelable: true, key: 'Enter'}));" : "")
          return {typed: {matches: els.length, tag: tag}};
        })()
        """
        let (tv, terr) = runJS(w.view, typeJS, timeoutMs: timeout)
        if let terr = terr { return jsonError(terr) }
        let td = (tv as? [String: Any]) ?? [:]
        if let em = td["error"] as? String { return jsonError("type \(em)") }
        return jsonOk(value: ["typed": td["typed"] ?? [:]])
    case "scroll":
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        let ssel = req["selector"] as? String
        let snth = (req["nth"] as? NSNumber)?.intValue
        let scont = req["contains"] as? String
        let scrollJS: String
        if let toY = (req["to_y"] as? NSNumber)?.doubleValue {
            scrollJS = "window.scrollTo(0, \(toY)); ({x: window.scrollX, y: window.scrollY, max_y: Math.max(0, document.body.scrollHeight - window.innerHeight), at_bottom: false})"
        } else if let by = (req["by_pages"] as? NSNumber)?.doubleValue {
            scrollJS = "window.scrollBy(0, window.innerHeight * \(by)); ({x: window.scrollX, y: window.scrollY, max_y: Math.max(0, document.body.scrollHeight - window.innerHeight), at_bottom: (window.scrollY + window.innerHeight) >= document.body.scrollHeight - 1})"
        } else if ssel != nil {
            let sscope = "\"\(ssel!.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\""))\""
            let ssub = scont != nil ? "\"\(scont!.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\""))\"" : "null"
            scrollJS = """
            (() => {
              let els = [...document.querySelectorAll(\(sscope))];
              const sub = \(ssub);
              if (sub) els = els.filter(e => (e.innerText || '').includes(sub));
              const e = els[\(snth ?? 0)];
              if (!e) return {error: "no match", matches: els.length};
              e.scrollIntoView({block: "center"});
              return {matched: {matches: els.length, tag: e.tagName.toLowerCase(),
                                text: (e.innerText || '').slice(0, 120)},
                      x: window.scrollX, y: window.scrollY,
                      max_y: Math.max(0, document.body.scrollHeight - window.innerHeight)};
            })()
            """
        } else {
            scrollJS = "window.scrollBy(0, window.innerHeight); ({x: window.scrollX, y: window.scrollY, max_y: Math.max(0, document.body.scrollHeight - window.innerHeight), at_bottom: (window.scrollY + window.innerHeight) >= document.body.scrollHeight - 1})"
        }
        let (sv2, serr) = runJS(w.view, scrollJS, timeoutMs: timeout)
        if let serr = serr { return jsonError(serr) }
        let sd2 = (sv2 as? [String: Any]) ?? [:]
        if let em = sd2["error"] as? String { return jsonError("scroll \(em)") }
        return jsonOk(value: sd2)
    case "press":
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        guard let key = req["key"] as? String else { return jsonError("press needs key") }
        let kl = key.lowercased()
        let pressJS: String
        switch kl {
        case "tab":
            pressJS = """
            (() => {
              const els = [...document.querySelectorAll('a[href],button,input,select,textarea,[tabindex]')].filter(e => !e.disabled && e.tabIndex >= 0);
              const i = els.indexOf(document.activeElement);
              const n = els[(i + 1) % Math.max(els.length, 1)];
              if (n) n.focus();
              return {pressed: "tab"};
            })()
            """
        case "enter", "return":
            pressJS = "(() => { const e = document.activeElement; if (e) { e.dispatchEvent(new KeyboardEvent('keydown', {bubbles: true, cancelable: true, key: 'Enter'})); if (e.tagName.toLowerCase() === 'a' && e.href) { e.click(); } } return {pressed: 'enter'}; })()"
        case "escape", "esc":
            pressJS = "(() => { const e = document.activeElement; if (e) e.dispatchEvent(new KeyboardEvent('keydown', {bubbles: true, cancelable: true, key: 'Escape'})); const d = document.querySelector('dialog[open]'); if (d && d.close) d.close(); return {pressed: 'escape'}; })()"
        case "arrowleft", "left", "arrowright", "right":
            pressJS = "(() => { const e = document.activeElement || document.body; e.dispatchEvent(new KeyboardEvent('keydown', {bubbles: true, cancelable: true, key: '\(kl == "arrowleft" || kl == "left" ? "ArrowLeft" : "ArrowRight")'})); return {pressed: '\(kl)'}; })()"
        default:
            return jsonError("press supports Tab/Enter/Escape/ArrowLeft/ArrowRight, not \(key)")
        }
        let (pv, perr) = runJS(w.view, pressJS, timeoutMs: timeout)
        if let perr = perr { return jsonError(perr) }
        return jsonOk(value: (pv as? [String: Any]) ?? ["pressed": kl])
    case "net":
        // M5: delegate navigation log (method/url/status/MIME/timing)
        // plus Performance API subresources WKWebView never reports to
        // the delegate. `clear` drains; `limit` tails. Document entries
        // come from the delegate; subresources are marked type by MIME.
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        let nclear = ((req["clear"] as? Bool) == true) || ((req["clear"] as? NSNumber)?.boolValue == true)
        let nlimit = (req["limit"] as? NSNumber)?.intValue
        let mainUrl: String = mainSync { w.view.url?.absoluteString ?? "" }
        var nentries: [[String: Any]] = mainSync {
            (netLog[id] ?? []).map { $0.dict(isMain: $0.url == mainUrl) }
        }
        let perfJS = """
        (() => {
          try {
            return performance.getEntriesByType('resource').slice(-200).map(e => ({
              url: e.name, ms: Math.round(e.startTime), dur: Math.round(e.duration),
              size: e.transferSize || 0, kind: e.initiatorType || 'other'
            }));
          } catch (err) { return []; }
        })()
        """
        let (perfV, _) = runJS(w.view, perfJS, timeoutMs: 5000)
        if let arr = perfV as? [[String: Any]] {
            let seen = Set(nentries.compactMap { $0["url"] as? String })
            for r in arr {
                guard let u = r["url"] as? String, !seen.contains(u) else { continue }
                let kind = (r["kind"] as? String) ?? "other"
                let t: String
                switch kind {
                case "css": t = "stylesheet"
                case "script": t = "script"
                case "img": t = "image"
                case "font": t = "font"
                case "xmlhttprequest", "fetch": t = "xhr"
                case "media": t = "media"
                default: t = "other"
                }
                nentries.append(["method": "GET", "url": u, "type": t,
                                 "start_ms": r["ms"] ?? 0, "duration_ms": r["dur"] ?? 0,
                                 "transfer_size": r["size"] ?? 0, "source": "performance"])
            }
        }
        if let nlimit = nlimit, nlimit >= 0, nentries.count > nlimit {
            nentries = Array(nentries.suffix(nlimit))
        }
        if nclear { mainSync { netLog[id] = []; return () } }
        return jsonOk(value: nentries)
    case "console":        // M3: entries captured from document start by the injected
        // wrapper (console.*, exceptions, unhandled rejections).
        // `clear` drains; `limit` tails. Matches Linux shape.
        guard let id = id, windows[id] != nil else { return jsonError("unknown window") }
        let clear = ((req["clear"] as? Bool) == true) || ((req["clear"] as? NSNumber)?.boolValue == true)
        let limit = (req["limit"] as? NSNumber)?.intValue
        var entries: [[String: Any]] = mainSync {
            (consoleLog[id] ?? []).map { $0.dict() }
        }
        if let limit = limit, limit >= 0, entries.count > limit {
            entries = Array(entries.suffix(limit))
        }
        if clear { mainSync { consoleLog[id] = []; return () } }
        return jsonOk(value: entries)
    case "clock":
        // M7: dispatch to the installed wrapper control surface.
        // Same call shapes as Linux hwatud clock.rs. The wrapper must
        // exist (document-start install); navigations keep it because
        // user scripts persist per view.
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        guard let action = req["action"] as? String else {
            return jsonError("usage: clock needs action pause|resume|step|set|seed|status")
        }
        let ms = (req["ms"] as? NSNumber)?.doubleValue
        let call: String
        switch action {
        case "pause": call = "c.pause()"
        case "resume": call = "c.resume()"
        case "status": call = "c.status()"
        case "step":
            guard let ms = ms, ms.isFinite, ms >= 0 else {
                return jsonError("usage: hwatu clock step <ms>")
            }
            call = "c.step(\(ms))"
        case "set":
            guard let ms = ms, ms.isFinite, ms >= 0 else {
                return jsonError("usage: hwatu clock set <ms>")
            }
            call = "c.set(\(ms))"
        case "seed":
            guard let seed = (req["seed"] as? NSNumber)?.uint64Value,
                  seed <= (1 << 53) else {
                return jsonError("usage: hwatu clock seed <u64> (<= 2^53)")
            }
            call = "c.seedRandom(\(seed))"
        default:
            return jsonError("unknown clock action \(action): pause|resume|step|set|seed|status")
        }
        let clockCall = "(function(){ var c = window.__hwatu_clock; if (!c) return {error: 'clock not installed (page loaded before M7 build?)'}; return (\(call)); })()"
        let (cv, cerr) = runJS(w.view, clockCall, timeoutMs: timeout)
        if let cerr = cerr { return jsonError(cerr) }
        let cd = (cv as? [String: Any]) ?? [:]
        if let em = cd["error"] as? String { return jsonError(em) }
        return jsonOk(value: cv ?? [:])
    case "motion":
        // M4: declared animation inventory, same JS as Linux hwatud
        // verify.rs so shapes match. observe mode is unsupported
        // (needs virtual-time sampling; rAF throttles offscreen).
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        if ((req["observe"] as? Bool) == true) || ((req["observe"] as? NSNumber)?.boolValue == true) {
            return jsonError("motion --observe unsupported on mac native (rAF throttles offscreen); declared inventory only")
        }
        let motionJS = """
        (() => {
        const MAX = 200;
        const sel = (el) => {
          if (!el || !el.tagName) return null;
          let s = el.tagName.toLowerCase();
          if (el.id) return s + '#' + el.id;
          if (el.classList && el.classList.length) s += '.' + [...el.classList].slice(0, 3).join('.');
          return s;
        };
        const animations = document.getAnimations().slice(0, MAX).map(a => {
          const out = { state: a.playState };
          if (a.animationName) out.name = a.animationName;
          if (a.transitionProperty) out.property = a.transitionProperty;
          const ef = a.effect;
          if (ef) {
            const t = ef.getTiming();
            const fin = (v) => (typeof v === 'number' && !isFinite(v)) ? String(v) : v;
            out.duration_ms = fin(t.duration);
            out.delay_ms = fin(t.delay);
            out.easing = t.easing;
            out.iterations = fin(t.iterations);
            out.direction = t.direction;
            out.fill = t.fill;
            if (ef.target) out.target = sel(ef.target);
            try {
              out.keyframes = ef.getKeyframes().map(k => {
                const kf = {};
                for (const [key, v] of Object.entries(k)) {
                  if (key === 'composite' || key === 'computedOffset') continue;
                  kf[key] = v;
                }
                return kf;
              });
            } catch (e) {}
          }
          out.current_time_ms = (typeof a.currentTime === 'number' && !isFinite(a.currentTime)) ? String(a.currentTime) : a.currentTime;
          return out;
        });
        const keyframes = {};
        const kfSeen = new Set();
        for (const sheet of document.styleSheets) {
          let rules;
          try { rules = sheet.cssRules; } catch (e) { continue; }
          const walk = (list) => {
            for (const r of list) {
              if (r.type === CSSRule.KEYFRAMES_RULE && !kfSeen.has(r.name)) {
                kfSeen.add(r.name);
                keyframes[r.name] = [...r.cssRules].map(k => ({ offset: k.keyText, style: k.style.cssText }));
              } else if (r.cssRules) {
                walk(r.cssRules);
              }
            }
          };
          walk(rules);
        }
        const declared = [];
        const els = document.querySelectorAll('*');
        for (const el of els) {
          if (declared.length >= MAX) break;
          const st = getComputedStyle(el);
          const tp = st.transitionProperty;
          const td = st.transitionDuration;
          const hasTransition = tp && tp !== 'all' || (td && td.split(',').some(d => parseFloat(d) > 0));
          const hasAnimation = st.animationName && st.animationName !== 'none';
          if (!hasTransition && !hasAnimation) continue;
          const d = { target: sel(el) };
          if (hasTransition) {
            d.transition = { property: tp, duration: td, timing: st.transitionTimingFunction, delay: st.transitionDelay };
          }
          if (hasAnimation) {
            d.animation = { name: st.animationName, duration: st.animationDuration, timing: st.animationTimingFunction,
                            delay: st.animationDelay, iterations: st.animationIterationCount,
                            direction: st.animationDirection, fill: st.animationFillMode, state: st.animationPlayState };
          }
          declared.push(d);
        }
        return { animations: animations, keyframes: keyframes, declared: declared };
        })()
        """
        let (mv, merr) = runJS(w.view, motionJS, timeoutMs: timeout)
        if let merr = merr { return jsonError(merr) }
        return jsonOk(value: (mv as? [String: Any]) ?? [:])
    case "seek":
        // M4: pause + pin currentTime, same semantics as Linux seek.
        // Probe-proven to render correctly offscreen on WKWebView.
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        let timeMs = (req["time_ms"] as? NSNumber)?.doubleValue
        let progress = (req["progress"] as? NSNumber)?.doubleValue
        let resume = ((req["resume"] as? Bool) == true) || ((req["resume"] as? NSNumber)?.boolValue == true)
        if !resume && timeMs == nil && progress == nil {
            return jsonError("pass one of time_ms, progress (0..1), or resume")
        }
        let tms = timeMs.map { String($0) } ?? "null"
        let prog = progress.map { String($0) } ?? "null"
        let seekJS = """
        (() => {
        const timeMs = \(tms);
        const progress = \(prog);
        const resume = \(resume ? "true" : "false");
        const anims = document.getAnimations();
        let touched = 0;
        for (const a of anims) {
          try {
            if (resume) { a.play(); touched++; continue; }
            a.pause();
            let t = timeMs;
            if (t === null) {
              const timing = a.effect ? a.effect.getTiming() : null;
              const dur = timing && typeof timing.duration === 'number' ? timing.duration : 0;
              const delay = timing ? timing.delay : 0;
              t = delay + dur * progress;
            }
            a.currentTime = t;
            touched++;
          } catch (e) {}
        }
        return { animations: anims.length, touched: touched, resumed: resume };
        })()
        """
        let (sv3, serr3) = runJS(w.view, seekJS, timeoutMs: timeout)
        if let serr3 = serr3 { return jsonError(serr3) }
        return jsonOk(value: (sv3 as? [String: Any]) ?? [:])
    case "expect":
        // M4: poll until the assertion holds or timeout fires. visible
        // uses layout hit-testing (box, opacity chain, elementFromPoint
        // at center + corners) like Linux, minus scroll-restore.
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        guard let selector = req["selector"] as? String else { return jsonError("expect needs selector") }
        if ((req["watch"] as? Bool) == true) || ((req["watch"] as? NSNumber)?.boolValue == true) {
            return jsonError("expect --watch unsupported on mac native (no resident watchers); poll instead")
        }
        let escope = "\"\(selector.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\""))\""
        let enth = (req["nth"] as? NSNumber)?.intValue ?? 0
        let econt = req["contains"] as? String
        let etext = req["text"] as? String
        let absent = ((req["absent"] as? Bool) == true) || ((req["absent"] as? NSNumber)?.boolValue == true)
        let visible = ((req["visible"] as? Bool) == true) || ((req["visible"] as? NSNumber)?.boolValue == true)
        let esub = econt != nil ? "\"\(econt!.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\""))\"" : "null"
        let etxt = etext != nil ? "\"\(etext!.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\""))\"" : "null"
        let expectJS = """
        (() => {
          let els = [...document.querySelectorAll(\(escope))];
          const sub = \(esub);
          if (sub) els = els.filter(e => (e.innerText || e.value || '').includes(sub));
          const wantAbsent = \(absent ? "true" : "false");
          const wantVisible = \(visible ? "true" : "false");
          const txt = \(etxt);
          if (wantAbsent) {
            if (els.length === 0) return {pass: true};
            return {pass: false, reason: "present", matches: els.length};
          }
          const e = els[\(enth)];
          if (!e) return {pass: false, reason: "no match", matches: els.length};
          if (txt !== null) {
            const actual = (e.innerText || e.value || '');
            if (!actual.includes(txt)) return {pass: false, reason: "text mismatch", actual: actual.slice(0, 200)};
          }
          if (wantVisible) {
            const r = e.getBoundingClientRect();
            if (r.width === 0 || r.height === 0) return {pass: false, reason: "zero box"};
            let o = e;
            while (o) {
              const st = getComputedStyle(o);
              if (st.display === 'none') return {pass: false, reason: "display:none"};
              if (st.visibility === 'hidden' || st.visibility === 'collapse') return {pass: false, reason: "visibility"};
              if (parseFloat(st.opacity) === 0) return {pass: false, reason: "opacity:0"};
              o = o.parentElement;
            }
            const pts = [[r.x + r.width/2, r.y + r.height/2],
                         [r.x + 2, r.y + 2], [r.x + r.width - 2, r.y + 2],
                         [r.x + 2, r.y + r.height - 2], [r.x + r.width - 2, r.y + r.height - 2]];
            for (const [x, y] of pts) {
              if (x < 0 || y < 0 || x > window.innerWidth || y > window.innerHeight)
                return {pass: false, reason: "off viewport"};
              const hit = document.elementFromPoint(x, y);
              if (!hit || !(e === hit || e.contains(hit) || hit.contains(e)))
                return {pass: false, reason: "covered", cover: hit ? hit.tagName.toLowerCase() : "none"};
            }
          }
          return {pass: true, matches: els.length, tag: e.tagName.toLowerCase()};
        })()
        """
        let waitMs = (req["timeout_ms"] as? NSNumber)?.intValue ?? 5000
        let deadline = Date().addingTimeInterval(Double(max(waitMs, 0)) / 1000.0)
        var last: [String: Any] = ["pass": false, "reason": "timeout"]
        while true {
            let (ev, eerr) = runJS(w.view, expectJS, timeoutMs: 5000)
            if eerr == nil, let d = ev as? [String: Any] {
                last = d
                if (d["pass"] as? Bool) == true { break }
            }
            if Date() >= deadline { break }
            Thread.sleep(forTimeInterval: 0.1)
        }
        if (last["pass"] as? Bool) == true {
            return jsonOk(value: last)
        }
        return jsonError("expect failed: \(last["reason"] as? String ?? "timeout")")
    case "resize":
        // M4: set the offscreen view frame on main, measure what the
        // page sees, report dpr like Linux resize.
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        guard let size = req["size"] as? String ?? (req["viewport"] as? String) else {
            // Also accept width/height fields.
            if let ww = (req["width"] as? NSNumber)?.doubleValue,
               let hh = (req["height"] as? NSNumber)?.doubleValue {
                mainSync {
                    w.view.setFrameSize(NSMakeSize(CGFloat(ww), CGFloat(hh)))
                    if let win = w.view.window {
                        win.setContentSize(NSMakeSize(CGFloat(ww), CGFloat(hh)))
                    }
                }
                let (rv, _) = runJS(w.view, "({w: window.innerWidth, h: window.innerHeight, dpr: window.devicePixelRatio})", timeoutMs: 5000)
                let rd = (rv as? [String: Any]) ?? [:]
                return jsonOk(value: ["width": (rd["w"] as? NSNumber)?.intValue ?? Int(ww),
                                      "height": (rd["h"] as? NSNumber)?.intValue ?? Int(hh),
                                      "dpr": (rd["dpr"] as? NSNumber)?.doubleValue ?? 1])
            }
            return jsonError("resize needs size WxH (or width+height)")
        }
        let parts = size.lowercased().replacingOccurrences(of: " ", with: "").split(separator: "x")
        guard parts.count == 2, let ww = Double(parts[0]), let hh = Double(parts[1]) else {
            return jsonError("resize needs size WxH, got \(size)")
        }
        mainSync {
            w.view.setFrameSize(NSMakeSize(CGFloat(ww), CGFloat(hh)))
            if let win = w.view.window {
                win.setContentSize(NSMakeSize(CGFloat(ww), CGFloat(hh)))
            }
        }
        let (rv2, _) = runJS(w.view, "({w: window.innerWidth, h: window.innerHeight, dpr: window.devicePixelRatio})", timeoutMs: 5000)
        let rd2 = (rv2 as? [String: Any]) ?? [:]
        return jsonOk(value: ["width": (rd2["w"] as? NSNumber)?.intValue ?? Int(ww),
                              "height": (rd2["h"] as? NSNumber)?.intValue ?? Int(hh),
                              "dpr": (rd2["dpr"] as? NSNumber)?.doubleValue ?? 1])
    case "clear_site_data":
        // M6: wipe a profile's site data (or one host). No id needed;
        // host scopes to one origin when given.
        let target: String? = (req["host"] as? String) ?? (req["profile"] as? String).flatMap { $0.isEmpty ? nil : $0 }
        let types = WKWebsiteDataStore.allWebsiteDataTypes()
        let sem = DispatchSemaphore(value: 0)
        if let host = req["host"] as? String, !host.isEmpty {
            let store: WKWebsiteDataStore = mainSync { storeForProfile(target) }
            mainSync {
                store.fetchDataRecords(ofTypes: types) { recs in
                    let mine = recs.filter { $0.displayName.contains(host) }
                    store.removeData(ofTypes: types, for: mine) { sem.signal() }
                }
            }
            if sem.wait(timeout: .now() + .seconds(30)) == .timedOut {
                return jsonError("clear-site-data timed out")
            }
            return jsonOk(value: ["cleared": host])
        }
        // Whole profile (or default): fresh identifier = empty store.
        let cleared: String = mainSync {
            let key = (target?.isEmpty == false) ? target! : "default"
            profileStores.removeValue(forKey: key)
            if var map = (try? Data(contentsOf: URL(fileURLWithPath: NSHomeDirectory() + "/.hwatu/profiles/manifest.json")))
                .flatMap({ try? JSONSerialization.jsonObject(with: $0) as? [String: String] }) {
                map.removeValue(forKey: key)
                if let data = try? JSONSerialization.data(withJSONObject: map) {
                    try? data.write(to: URL(fileURLWithPath: NSHomeDirectory() + "/.hwatu/profiles/manifest.json"))
                }
            }
            return key
        }
        return jsonOk(value: ["cleared": cleared])
    case "diff":        // M4: pixel diff of two windows or a window vs a baseline PNG.
        // match_percent + connected mismatch regions (flood fill on a
        // 32px cell grid) + optional heatmap. Gate on
        // significant_regions == 0 like Linux.
        guard let id = id, let w = windows[id] else { return jsonError("unknown window") }
        guard let other = snapshotPNG(w.view), let aImg = decodePNGData(other) else {
            return jsonError("diff: screenshot failed")
        }
        var bImg: (w: Int, h: Int, px: [UInt8])?
        if let oid = (req["other"] as? NSNumber)?.uint64Value, let ow = windows[oid],
           let opng = snapshotPNG(ow.view) {
            bImg = decodePNGData(opng)
        } else if let b64 = req["baseline_data"] as? String,
                  let data = Data(base64Encoded: b64) {
            bImg = decodePNGData(data)
        } else if let bpath = req["baseline"] as? String {
            bImg = decodePNG(bpath)
        }
        guard let b = bImg else {
            return jsonError("diff needs other (window id) or baseline (PNG path)")
        }
        let tol = Int((req["tolerance"] as? NSNumber)?.uint8Value ?? 8)
        let minRegion = Int((req["min_region_px"] as? NSNumber)?.uint32Value ?? 1024)
        let W = min(aImg.w, b.w), H = min(aImg.h, b.h)
        if W <= 0 || H <= 0 { return jsonError("diff: empty overlap") }
        var mismatch = [Bool](repeating: false, count: W * H)
        var diffCount = 0
        for y in 0..<H {
            for x in 0..<W {
                let ai = (y * aImg.w + x) * 4, bi = (y * b.w + x) * 4
                let dr = abs(Int(aImg.px[ai]) - Int(b.px[bi]))
                let dg = abs(Int(aImg.px[ai+1]) - Int(b.px[bi+1]))
                let db = abs(Int(aImg.px[ai+2]) - Int(b.px[bi+2]))
                if max(dr, max(dg, db)) > tol {
                    mismatch[y * W + x] = true
                    diffCount += 1
                }
            }
        }
        let total = W * H
        let matchPercent = Double(total - diffCount) / Double(total) * 100.0
        // Connected regions via flood fill on the pixel mask.
        var seen = [Bool](repeating: false, count: W * H)
        var regions: [[String: Any]] = []
        for i in 0..<(W * H) where mismatch[i] && !seen[i] {
            var stack = [i]; seen[i] = true
            var minX = W, minY = H, maxX = 0, maxY = 0, count = 0
            while let p = stack.popLast() {
                let px = p % W, py = p / W
                count += 1
                if px < minX { minX = px }; if px > maxX { maxX = px }
                if py < minY { minY = py }; if py > maxY { maxY = py }
                for (dx, dy) in [(1,0),(-1,0),(0,1),(0,-1)] {
                    let nx = px + dx, ny = py + dy
                    if nx >= 0 && nx < W && ny >= 0 && ny < H {
                        let ni = ny * W + nx
                        if mismatch[ni] && !seen[ni] { seen[ni] = true; stack.append(ni) }
                    }
                }
            }
            regions.append(["x": minX, "y": minY, "w": maxX - minX + 1, "h": maxY - minY + 1,
                            "pixels": count, "density": Double(count) / Double((maxX - minX + 1) * (maxY - minY + 1))])
        }
        regions.sort { (($0["pixels"] as? Int) ?? 0) > (($1["pixels"] as? Int) ?? 0) }
        let significant = regions.filter { (($0["pixels"] as? Int) ?? 0) >= minRegion }
        var val: [String: Any] = ["match_percent": matchPercent,
                                  "mismatched_pixels": diffCount,
                                  "regions": Array(regions.prefix(10)),
                                  "significant_regions": significant.count]
        if let worst = significant.first { val["worst_region"] = worst }
        if let heatPath = req["heatmap"] as? String {
            var heatPx = [UInt8](repeating: 0, count: W * H * 4)
            for y in 0..<H {
                for x in 0..<W {
                    let o = (y * W + x) * 4
                    let ai = (y * aImg.w + x) * 4
                    if mismatch[y * W + x] {
                        heatPx[o] = 255; heatPx[o+1] = 0; heatPx[o+2] = 0; heatPx[o+3] = 255
                    } else {
                        heatPx[o] = aImg.px[ai] / 3; heatPx[o+1] = aImg.px[ai+1] / 3
                        heatPx[o+2] = aImg.px[ai+2] / 3; heatPx[o+3] = 255
                    }
                }
            }
            var out = heatPx
            if let ctx = CGContext(data: &out, width: W, height: H, bitsPerComponent: 8,
                                   bytesPerRow: W * 4, space: CGColorSpaceCreateDeviceRGB(),
                                   bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue),
               let img = ctx.makeImage() {
                let dest = URL(fileURLWithPath: heatPath) as CFURL
                if let d = CGImageDestinationCreateWithURL(dest, "public.png" as CFString, 1, nil) {
                    CGImageDestinationAddImage(d, img, nil)
                    CGImageDestinationFinalize(d)
                    val["heatmap"] = heatPath
                }
            }
            if ((req["heatmap_data"] as? Bool) == true) || ((req["heatmap_data"] as? NSNumber)?.boolValue == true) {
                if let ctx = CGContext(data: &heatPx, width: W, height: H, bitsPerComponent: 8,
                                       bytesPerRow: W * 4, space: CGColorSpaceCreateDeviceRGB(),
                                       bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue),
                   let img = ctx.makeImage() {
                    let m = NSMutableData()
                    if let d = CGImageDestinationCreateWithData(m, "public.png" as CFString, 1, nil) {
                        CGImageDestinationAddImage(d, img, nil)
                        CGImageDestinationFinalize(d)
                        val["heatmap_data"] = (m as Data).base64EncodedString()
                    }
                }
            }
        }
        return jsonOk(value: val)
    default:
        return jsonError("unsupported on mac native M4: \(cmd) (net/profiles/clock/subscribe unwired)")
    }
}

// ---- socket server: one JSON line per connection, like hwatud ----
func socketPath() -> String {
    if let e = ProcessInfo.processInfo.environment["HWATU_NATIVE_SOCKET"], !e.isEmpty { return e }
    return NSHomeDirectory() + "/.hwatu/hwatu.sock"
}

/// True when a live daemon is accepting connections on `path`. A stale
/// socket file (daemon crashed) answers ECONNREFUSED and reads false.
func socketAlive(_ path: String) -> Bool {
    let fd = socket(AF_UNIX, SOCK_STREAM, 0)
    if fd < 0 { return false }
    defer { close(fd) }
    var addr = sockaddr_un()
    addr.sun_family = sa_family_t(AF_UNIX)
    withUnsafeMutableBytes(of: &addr.sun_path) { ptr in
        path.withCString { c in _ = strncpy(ptr.baseAddress!.assumingMemoryBound(to: CChar.self), c, 103) }
    }
    let len = socklen_t(MemoryLayout<sockaddr_un>.size(ofValue: addr))
    return withUnsafePointer(to: addr) { p in
        p.withMemoryRebound(to: sockaddr.self, capacity: 1) { s in connect(fd, s, len) == 0 }
    }
}

/// Keeps the socket watchdog timer alive for the process lifetime.
var socketWatchdog: DispatchSourceTimer?

func serve() {
    let path = socketPath()
    try? FileManager.default.createDirectory(atPath: (path as NSString).deletingLastPathComponent,
                                             withIntermediateDirectories: true)
    // Single-instance gate: never steal a live daemon's socket.
    // Unconditionally removing it orphans the previous daemon, which
    // keeps its WebKit processes and windows but can never be reached
    // or told to quit again (and launchd KeepAlive makes this race
    // real). A stale socket file (no listener) is still removed.
    if FileManager.default.fileExists(atPath: path), socketAlive(path) {
        FileHandle.standardError.write(Data("hwatu-mac: another daemon is live on \(path); exiting\n".utf8))
        exit(0)
    }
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
    // Socket watchdog: exit when the socket file is removed or replaced
    // (a second daemon raced past the gate, or the dir was cleaned). An
    // unreachable daemon can never be told to quit; with launchd
    // KeepAlive, exiting also triggers a clean respawn that rebinds.
    var boundStat = stat()
    if stat(path, &boundStat) == 0 {
        let timer = DispatchSource.makeTimerSource(queue: DispatchQueue.global())
        timer.schedule(deadline: .now() + 5, repeating: 5)
        timer.setEventHandler {
            var now = stat()
            if stat(path, &now) != 0 || now.st_ino != boundStat.st_ino || now.st_dev != boundStat.st_dev {
                FileHandle.standardError.write(Data("hwatu-mac: socket \(path) was removed or replaced; exiting\n".utf8))
                exit(0)
            }
        }
        timer.activate()
        socketWatchdog = timer
    }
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
let (_warmView, _) = makeView(wid: 0, profile: nil)
DispatchQueue.global().async { serve() }
app.run()

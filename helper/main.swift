// clingx 快捷筛选热键助手（菜单栏常驻 App）。
// 读取 ~/.config/clingx/filters.json，按配置注册全局热键；触发热键或菜单项时打开
// 搜索面板（输入即搜，防抖后调用 `clingx search <query> --json -n 100`）。
// 用 `swiftc -O helper/main.swift -o bin/ClingXHelper` 编译。

import Cocoa
import Carbon
import Darwin
import QuartzCore
import CoreServices
import ServiceManagement

// MARK: - 配置与快捷键解析

struct Filter {
    var name: String
    var query: String
    var hotkey: String
    var keyCode: UInt32
    var modifiers: UInt32
    var input: Bool
}

struct LoadResult {
    var filters: [Filter]
    var errors: [String]
    var exists: Bool
}

let hotKeySignature: OSType = 0x434C4758 // 'CLGX'

// Carbon 虚拟键码（kVK_ANSI_* 等）
let keyCodeTable: [String: UInt32] = [
    "a": 0x00, "s": 0x01, "d": 0x02, "f": 0x03, "h": 0x04, "g": 0x05,
    "z": 0x06, "x": 0x07, "c": 0x08, "v": 0x09, "b": 0x0B, "q": 0x0C,
    "w": 0x0D, "e": 0x0E, "r": 0x0F, "y": 0x10, "t": 0x11,
    "1": 0x12, "2": 0x13, "3": 0x14, "4": 0x15, "6": 0x16, "5": 0x17,
    "=": 0x18, "9": 0x19, "7": 0x1A, "-": 0x1B, "8": 0x1C, "0": 0x1D,
    "]": 0x1E, "o": 0x1F, "u": 0x20, "[": 0x21, "i": 0x22, "p": 0x23,
    "return": 0x24, "enter": 0x24, "l": 0x25, "j": 0x26, "'": 0x27,
    "k": 0x28, ";": 0x29, "\\": 0x2A, ",": 0x2B, "/": 0x2C, "n": 0x2D,
    "m": 0x2E, ".": 0x2F, "tab": 0x30, "space": 0x31, "`": 0x32,
    "delete": 0x33, "backspace": 0x33, "escape": 0x35, "esc": 0x35,
    "f1": 0x7A, "f2": 0x78, "f3": 0x63, "f4": 0x76, "f5": 0x60,
    "f6": 0x61, "f7": 0x62, "f8": 0x64, "f9": 0x65, "f10": 0x6D,
    "f11": 0x67, "f12": 0x6F, "f13": 0x69, "f14": 0x6B, "f15": 0x71,
    "f16": 0x6A, "f17": 0x40, "f18": 0x4F, "f19": 0x50, "f20": 0x5A,
]

func parseHotkey(_ raw: String) -> (keyCode: UInt32, modifiers: UInt32)? {
    let parts = raw.lowercased()
        .split(separator: "+")
        .map { $0.trimmingCharacters(in: .whitespaces) }
        .filter { !$0.isEmpty }
    guard !parts.isEmpty else { return nil }
    var mods: UInt32 = 0
    var key: String?
    for part in parts {
        switch part {
        case "cmd", "command", "⌘": mods |= UInt32(cmdKey)
        case "opt", "option", "alt", "⌥": mods |= UInt32(optionKey)
        case "ctrl", "control", "⌃": mods |= UInt32(controlKey)
        case "shift", "⇧": mods |= UInt32(shiftKey)
        default:
            if key != nil { return nil }
            key = part
        }
    }
    guard let name = key, let code = keyCodeTable[name] else { return nil }
    return (code, mods)
}

func configURL() -> URL {
    let args = CommandLine.arguments
    if let idx = args.firstIndex(of: "--config"), idx + 1 < args.count {
        return URL(fileURLWithPath: (args[idx + 1] as NSString).expandingTildeInPath)
    }
    if let env = ProcessInfo.processInfo.environment["CLINGX_CONFIG"], !env.isEmpty {
        return URL(fileURLWithPath: (env as NSString).expandingTildeInPath)
    }
    return URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent(".config/clingx/filters.json")
}

func diagnosticLogURL() -> URL {
    FileManager.default.homeDirectoryForCurrentUser
        .appendingPathComponent("Library/Logs/clingx/helper.log")
}

/// 本地诊断日志：只写本机日志目录（0700/0600），单文件上限 1 MiB 后轮转；
/// 不包含任何网络外发逻辑。
enum DiagnosticLog {
    private static let queue = DispatchQueue(label: "io.github.yxuan18.clingx.diag")
    private static let maxBytes: UInt64 = 1_048_576

    static func write(_ message: String) {
        queue.async {
            let fm = FileManager.default
            let url = diagnosticLogURL()
            let dir = url.deletingLastPathComponent()
            if !fm.fileExists(atPath: dir.path) {
                try? fm.createDirectory(at: dir, withIntermediateDirectories: true,
                                        attributes: [.posixPermissions: 0o700])
            }
            try? fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: dir.path)
            if let attrs = try? fm.attributesOfItem(atPath: url.path),
               let size = attrs[.size] as? NSNumber,
               size.uint64Value >= maxBytes {
                let rotated = dir.appendingPathComponent("helper.log.1")
                try? fm.removeItem(at: rotated)
                try? fm.moveItem(at: url, to: rotated)
                try? fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: rotated.path)
            }
            if !fm.fileExists(atPath: url.path) {
                fm.createFile(atPath: url.path, contents: nil,
                              attributes: [.posixPermissions: 0o600])
            }
            let formatter = ISO8601DateFormatter()
            let line = "\(formatter.string(from: Date())) \(message)\n"
            if let handle = try? FileHandle(forWritingTo: url) {
                defer { try? handle.close() }
                _ = try? handle.seekToEnd()
                try? handle.write(contentsOf: Data(line.utf8))
            }
            try? fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
        }
    }
}

func loadConfig(url: URL) -> LoadResult {
    guard FileManager.default.fileExists(atPath: url.path) else {
        return LoadResult(filters: [], errors: [], exists: false)
    }
    do {
        let data = try Data(contentsOf: url)
        let obj = try JSONSerialization.jsonObject(with: data)
        guard let array = obj as? [[String: Any]] else {
            return LoadResult(filters: [], errors: ["配置顶层必须是 JSON 数组"], exists: true)
        }
        var filters: [Filter] = []
        var errors: [String] = []
        for (i, entry) in array.enumerated() {
            let isInput = entry["input"] as? Bool ?? false
            let query: String
            if isInput {
                query = (entry["query"] as? String) ?? ""
            } else {
                guard let q = entry["query"] as? String, !q.isEmpty else {
                    errors.append("第 \(i + 1) 项缺少 query")
                    continue
                }
                query = q
            }
            let rawName = (entry["name"] as? String) ?? ""
            let name = rawName.isEmpty ? (isInput ? "快速搜索" : query) : rawName
            let hotkey = (entry["hotkey"] as? String) ?? ""
            if hotkey.isEmpty {
                filters.append(Filter(name: name, query: query, hotkey: "", keyCode: 0,
                                      modifiers: 0, input: isInput))
                continue
            }
            if let parsed = parseHotkey(hotkey) {
                filters.append(Filter(name: name, query: query, hotkey: hotkey,
                                      keyCode: parsed.keyCode, modifiers: parsed.modifiers,
                                      input: isInput))
            } else {
                errors.append("第 \(i + 1) 项快捷键无法解析：\(hotkey)")
            }
        }
        return LoadResult(filters: filters, errors: errors, exists: true)
    } catch {
        return LoadResult(filters: [], errors: ["读取配置失败：\(error.localizedDescription)"], exists: true)
    }
}

func runCheckConfig() -> Int32 {
    let url = configURL()
    let res = loadConfig(url: url)
    if !res.exists {
        FileHandle.standardError.write(Data("未找到配置文件：\(url.path)\n".utf8))
        return 2
    }
    print("配置文件：\(url.path)")
    for f in res.filters {
        let target = f.input ? "（交互输入）" : f.query
        if f.hotkey.isEmpty {
            print("  ✓ \(f.name) → \(target)（仅菜单）")
        } else {
            print("  ✓ \(f.name) → \(target)  [\(f.hotkey): keyCode=\(f.keyCode) modifiers=0x\(String(f.modifiers, radix: 16))]")
        }
    }
    for e in res.errors {
        FileHandle.standardError.write(Data("  ✗ \(e)\n".utf8))
    }
    return res.errors.isEmpty ? 0 : 1
}

func runSelfTests() -> Int32 {
    var failures = 0
    var count = 0
    func check(_ cond: Bool, _ name: String) {
        count += 1
        if cond {
            print("  ✓ \(name)")
        } else {
            failures += 1
            print("  ✗ \(name)")
        }
    }
    check(isContentSearchQuery("[alpha]"), "bracket content")
    check(isContentSearchQuery("content:foo"), "content: prefix")
    check(isContentSearchQuery("name [x | y]"), "bracket after space")
    check(!isContentSearchQuery("foo[bar]"), "bracket without separator is literal")
    check(!isContentSearchQuery("report .pdf"), "plain query")
    if failures == 0 {
        print("self-test: \(count) passed")
        return 0
    }
    print("self-test: \(failures) failed")
    return 1
}

/// 进程内 UI 回归自检：不依赖物理鼠标/键盘注入，用合成 NSEvent 验证搜索框
/// 标准编辑快捷键（尤其 ⌘V 粘贴）和辅助功能标签；会恢复系统剪贴板内容。
func runUISelfTests() -> Int32 {
    var failures = 0
    var count = 0
    func check(_ cond: Bool, _ name: String) {
        count += 1
        if cond {
            print("  ✓ \(name)")
        } else {
            failures += 1
            print("  ✗ \(name)")
        }
    }

    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    app.finishLaunching()

    let panel = SearchPanel(contentRect: NSRect(x: 0, y: 0, width: 320, height: 100),
                            styleMask: [.titled], backing: .buffered, defer: false)
    let field = NSTextField(frame: NSRect(x: 10, y: 30, width: 300, height: 24))
    field.isEditable = true
    field.isBordered = false
    field.drawsBackground = false
    panel.contentView?.addSubview(field)
    panel.makeKeyAndOrderFront(nil)
    app.activate(ignoringOtherApps: true)
    _ = panel.makeFirstResponder(field)
    RunLoop.current.run(until: Date().addingTimeInterval(0.05))

    let pasteboard = NSPasteboard.general
    let saved: [[NSPasteboard.PasteboardType: Data]] = (pasteboard.pasteboardItems ?? []).map { item in
        var dict: [NSPasteboard.PasteboardType: Data] = [:]
        for t in item.types {
            if let d = item.data(forType: t) { dict[t] = d }
        }
        return dict
    }
    func restorePasteboard() {
        pasteboard.clearContents()
        let items: [NSPasteboardItem] = saved.map { dict in
            let item = NSPasteboardItem()
            for (t, d) in dict { item.setData(d, forType: t) }
            return item
        }
        pasteboard.writeObjects(items)
    }
    defer {
        restorePasteboard()
        panel.orderOut(nil)
    }

    var copyPathCalls = 0
    panel.onCopy = { copyPathCalls += 1 }
    func event(_ ch: String, _ code: UInt16, shift: Bool = false) -> NSEvent? {
        var flags: NSEvent.ModifierFlags = [.command]
        if shift { flags.insert(.shift) }
        return NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags,
                                timestamp: 0, windowNumber: panel.windowNumber, context: nil,
                                characters: ch, charactersIgnoringModifiers: ch,
                                isARepeat: false, keyCode: code)
    }

    if let editor = field.currentEditor() as? NSTextView {
        // ⌘A
        field.stringValue = "abc"
        editor.selectAll(nil)
        if let ev = event("a", 0) { _ = panel.performKeyEquivalent(with: ev) }
        let selLen = (field.currentEditor() as? NSTextView)?.selectedRange().length ?? -1
        check(selLen == 3, "cmd+a selects all")

        // ⌘C 有选区：复制文本，不触发结果路径复制
        field.stringValue = "copy-me"
        if let e = field.currentEditor() as? NSTextView {
            e.setSelectedRange(NSRange(location: 0, length: 7))
        }
        copyPathCalls = 0
        if let ev = event("c", 8) { _ = panel.performKeyEquivalent(with: ev) }
        check(pasteboard.string(forType: .string) == "copy-me", "cmd+c copies selected text")
        check(copyPathCalls == 0, "cmd+c with selection does not copy result path")

        // ⌘C 无选区：复制所选结果路径
        if let e = field.currentEditor() as? NSTextView {
            e.setSelectedRange(NSRange(location: 0, length: 0))
        }
        copyPathCalls = 0
        if let ev = event("c", 8) { _ = panel.performKeyEquivalent(with: ev) }
        check(copyPathCalls == 1, "cmd+c without selection copies result path")

        // ⌘V 替换选区
        field.stringValue = "zzz"
        if let e = field.currentEditor() as? NSTextView {
            e.setSelectedRange(NSRange(location: 0, length: 3))
        }
        pasteboard.clearContents()
        _ = pasteboard.setString("pasted", forType: .string)
        if let ev = event("v", 9) { _ = panel.performKeyEquivalent(with: ev) }
        check(field.stringValue == "pasted", "cmd+v pastes clipboard into search field")

        // ⌘X 剪切选区
        if let e = field.currentEditor() as? NSTextView {
            e.setSelectedRange(NSRange(location: 0, length: 3))
        }
        if let ev = event("x", 7) { _ = panel.performKeyEquivalent(with: ev) }
        check(field.stringValue == "ted", "cmd+x cuts selection")
    } else {
        check(false, "field editor ready")
    }

    let wc = SearchWindowController()
    check((wc.searchField.accessibilityLabel() ?? "") == "搜索", "search field accessibility label")
    check((wc.table.accessibilityLabel() ?? "") == "搜索结果", "result table accessibility label")
    check((wc.clearButton.accessibilityLabel() ?? "") == "清空", "clear button accessibility label")

    if failures == 0 {
        print("ui-self-test: \(count) passed")
        return 0
    }
    print("ui-self-test: \(failures) failed")
    return 1
}

// MARK: - 定位 clingx 二进制与索引状态

func resolveClingxBinary() -> String? {
    let fm = FileManager.default
    if let env = ProcessInfo.processInfo.environment["CLINGX_BIN"], !env.isEmpty,
       fm.isExecutableFile(atPath: env) {
        return env
    }
    if let res = Bundle.main.resourceURL {
        let bundled = res.appendingPathComponent("clingx").path
        if fm.isExecutableFile(atPath: bundled) {
            return bundled
        }
    }
    if let exe = Bundle.main.executableURL?.resolvingSymlinksInPath() {
        let sibling = exe.deletingLastPathComponent().appendingPathComponent("clingx").path
        if fm.isExecutableFile(atPath: sibling) {
            return sibling
        }
    }
    let home = NSHomeDirectory()
    for candidate in ["\(home)/.local/bin/clingx", "\(home)/bin/clingx"] {
        if fm.isExecutableFile(atPath: candidate) {
            return candidate
        }
    }
    if let path = ProcessInfo.processInfo.environment["PATH"] {
        for dir in path.split(separator: ":") {
            let candidate = "\(dir)/clingx"
            if fm.isExecutableFile(atPath: candidate) {
                return candidate
            }
        }
    }
    return nil
}

func isContentSearchQuery(_ query: String) -> Bool {
    if query.lowercased().contains("content:") { return true }
    var prev: Character = " "
    for ch in query {
        if ch == "[", prev.isWhitespace || prev == "|" || prev == "<" || prev == ">" || prev == "!" {
            return true
        }
        prev = ch
    }
    return false
}

func appVersionString() -> String {
    if let v = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String,
       !v.isEmpty {
        return v
    }
    if let binary = resolveClingxBinary() {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: binary)
        p.arguments = ["--version"]
        let pipe = Pipe()
        p.standardOutput = pipe
        p.standardError = FileHandle.nullDevice
        do {
            try p.run()
            p.waitUntilExit()
            let data = pipe.fileHandleForReading.readDataToEndOfFile()
            if let s = String(data: data, encoding: .utf8)?
                .trimmingCharacters(in: .whitespacesAndNewlines) {
                if let last = s.split(separator: " ").last, last.first?.isNumber == true {
                    return String(last)
                }
            }
        } catch {}
    }
    return "0.0.0"
}

struct IndexStats {
    var exists: Bool
    var files: Int
    var dirs: Int
    var builtAt: TimeInterval
    var roots: [String] = []
    var db: String = ""
}

/// Rust `clingx watch` 守护进程客户端：FSEvents 监听、防抖和重建都在 Rust 内完成，
/// helper 只负责启动/停止进程并消费 stdout 逐行 JSON 事件。
final class RustIndexWatcher {
    private var process: Process?
    private var outPipe: Pipe?
    private var buffer = Data()
    private var key = ""
    private var generation = 0
    private var onBuildStart: (() -> Void)?
    private var onBuildDone: ((Bool, String) -> Void)?
    private var onExit: (() -> Void)?
    private(set) var isRunning = false

    func matches(key: String) -> Bool {
        isRunning && self.key == key && (process?.isRunning ?? false)
    }

    func start(binary: String, arguments: [String], key: String,
               onBuildStart: @escaping () -> Void,
               onBuildDone: @escaping (Bool, String) -> Void,
               onExit: @escaping () -> Void) {
        stop()
        generation += 1
        let gen = generation
        self.key = key
        self.onBuildStart = onBuildStart
        self.onBuildDone = onBuildDone
        self.onExit = onExit
        let p = Process()
        p.executableURL = URL(fileURLWithPath: binary)
        p.arguments = arguments
        let out = Pipe()
        p.standardOutput = out
        p.standardError = FileHandle.nullDevice
        out.fileHandleForReading.readabilityHandler = { [weak self] fh in
            let data = fh.availableData
            if data.isEmpty { return }
            DispatchQueue.main.async { self?.consume(data, generation: gen) }
        }
        p.terminationHandler = { [weak self, weak p] _ in
            DispatchQueue.main.async {
                guard let self = self, let p = p, self.process === p else { return }
                self.generation += 1
                self.outPipe?.fileHandleForReading.readabilityHandler = nil
                self.isRunning = false
                self.process = nil
                self.outPipe = nil
                self.key = ""
                self.buffer.removeAll()
                self.onBuildStart = nil
                self.onBuildDone = nil
                let cb = self.onExit
                self.onExit = nil
                cb?()
            }
        }
        do {
            try p.run()
            process = p
            outPipe = out
            isRunning = true
        } catch {
            DiagnosticLog.write("watcher launch failed: \(error.localizedDescription)")
            isRunning = false
            process = nil
            outPipe = nil
            self.onExit = nil
            self.onBuildStart = nil
            self.onBuildDone = nil
        }
    }

    private func consume(_ data: Data, generation gen: Int) {
        guard gen == generation else { return }
        buffer.append(data)
        while let nl = buffer.firstIndex(of: 0x0A) {
            let lineData = Data(buffer[buffer.startIndex..<nl])
            buffer.removeSubrange(buffer.startIndex...nl)
            guard let line = String(data: lineData, encoding: .utf8),
                  let obj = try? JSONSerialization.jsonObject(with: Data(line.utf8)) as? [String: Any],
                  let event = obj["event"] as? String else { continue }
            if event == "build-start" {
                DiagnosticLog.write("watch build-start")
                onBuildStart?()
            } else if event == "build-done" {
                let ok = (obj["ok"] as? Bool) ?? false
                let err = (obj["error"] as? String) ?? ""
                let mode = (obj["mode"] as? String) ?? ""
                DiagnosticLog.write("watch build-done ok=\(ok) mode=\(mode) \(err)")
                onBuildDone?(ok, err)
            } else if event == "error" {
                let msg = (obj["message"] as? String) ?? "watch error"
                DiagnosticLog.write("watch error: \(msg)")
                FileHandle.standardError.write(Data("clingx: 索引监听失败：\(msg)\n".utf8))
            }
        }
    }

    func stop() {
        generation += 1
        outPipe?.fileHandleForReading.readabilityHandler = nil
        if let p = process {
            p.terminationHandler = nil
            if p.isRunning { p.terminate() }
        }
        process = nil
        outPipe = nil
        isRunning = false
        key = ""
        buffer.removeAll()
        onBuildStart = nil
        onBuildDone = nil
        onExit = nil
    }
}

final class ProcessOutputBox {
    private let lock = NSLock()
    private var outData = Data()
    private var errData = Data()

    func setOut(_ data: Data) {
        lock.lock()
        outData = data
        lock.unlock()
    }

    func setErr(_ data: Data) {
        lock.lock()
        errData = data
        lock.unlock()
    }

    func snapshot() -> (Data, Data) {
        lock.lock()
        defer { lock.unlock() }
        return (outData, errData)
    }
}

/// 启动 clingx 子进程并在后台并发读完 stdout/stderr。
/// 用 terminationHandler 而不是 waitUntilExit：后者在本机（macOS 27/arm64）对第二个及之后的
/// Process 会多出约 65 ms 的等待；并发读管道同时消除 stderr 写满导致的死锁风险。
func launchClingx(binary: String, arguments: [String],
                  onExit: @escaping (Int32, Data, Data) -> Void) throws -> Process {
    let proc = Process()
    proc.executableURL = URL(fileURLWithPath: binary)
    proc.arguments = arguments
    let outPipe = Pipe()
    let errPipe = Pipe()
    proc.standardOutput = outPipe
    proc.standardError = errPipe
    let termSem = DispatchSemaphore(value: 0)
    proc.terminationHandler = { _ in termSem.signal() }
    try proc.run()
    DispatchQueue.global(qos: .userInitiated).async {
        let box = ProcessOutputBox()
        let group = DispatchGroup()
        group.enter()
        DispatchQueue.global(qos: .userInitiated).async {
            let data = outPipe.fileHandleForReading.readDataToEndOfFile()
            box.setOut(data)
            group.leave()
        }
        group.enter()
        DispatchQueue.global(qos: .userInitiated).async {
            let data = errPipe.fileHandleForReading.readDataToEndOfFile()
            box.setErr(data)
            group.leave()
        }
        termSem.wait()
        group.wait()
        let status = proc.terminationStatus
        let (outData, errData) = box.snapshot()
        onExit(status, outData, errData)
    }
    return proc
}

func fetchIndexStats(binary: String) -> IndexStats? {
    let proc = Process()
    proc.executableURL = URL(fileURLWithPath: binary)
    proc.arguments = ["index", "stats", "--json"]
    let outPipe = Pipe()
    proc.standardOutput = outPipe
    proc.standardError = FileHandle.nullDevice
    let termSem = DispatchSemaphore(value: 0)
    proc.terminationHandler = { _ in termSem.signal() }
    do {
        try proc.run()
    } catch {
        return nil
    }
    let data = outPipe.fileHandleForReading.readDataToEndOfFile()
    termSem.wait()
    return parseIndexStats(data)
}

func parseIndexStats(_ data: Data) -> IndexStats? {
    guard let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
        return nil
    }
    let exists = obj["exists"] as? Bool ?? false
    let files = (obj["files"] as? NSNumber)?.intValue ?? 0
    let dirs = (obj["dirs"] as? NSNumber)?.intValue ?? 0
    let builtAt = (obj["builtAt"] as? NSNumber)?.doubleValue ?? 0
    let roots = obj["roots"] as? [String] ?? []
    let db = obj["db"] as? String ?? ""
    return IndexStats(exists: exists, files: files, dirs: dirs, builtAt: builtAt,
                      roots: roots, db: db)
}

enum EngineSearchReply {
    case success(String)
    case failure(Int32, String)
    case unavailable
}

/// 持久 clingx engine 客户端：串行队列 + 逐行 JSON。
/// 所有可变状态只在 queue 上访问；回调统一回主线程。
/// 引擎异常/退出时清理进程并返回 .unavailable，由调用方回退一次性 CLI。
final class ClingxEngineClient {
    private let queue = DispatchQueue(label: "com.clingx.engine", qos: .userInitiated)
    private var process: Process?
    private var stdinHandle: FileHandle?
    private var stdoutHandle: FileHandle?
    private var readBuffer = Data()

    func search(query: String, limit: Int, offset: Int = 0, all: Bool,
                completion: @escaping (EngineSearchReply) -> Void) {
        queue.async {
            let reply = self.performSearch(query: query, limit: limit, offset: offset, all: all)
            DispatchQueue.main.async { completion(reply) }
        }
    }

    /// 空查询首屏：取索引里最近修改的文件，给小白用户直接看到可操作的真实结果。
    func recent(limit: Int, completion: @escaping (EngineSearchReply) -> Void) {
        queue.async {
            let reply = self.performRecent(limit: limit)
            DispatchQueue.main.async { completion(reply) }
        }
    }

    /// 优先用已运行引擎取索引统计；失败时回退一次性 CLI（仍在队列线程，不阻塞主线程）。
    func stats(completion: @escaping (IndexStats?) -> Void) {
        queue.async {
            var st: IndexStats? = nil
            if let data = self.sendAndRead(["cmd": "stats"]) {
                st = parseIndexStats(data)
                if st == nil { self.cleanupEngine() }
            }
            if st == nil, let binary = resolveClingxBinary() {
                st = fetchIndexStats(binary: binary)
            }
            DispatchQueue.main.async { completion(st) }
        }
    }

    /// 退出时异步关闭管道并终止引擎（队列若正忙，进程退出也会因 stdin EOF 让引擎退出）。
    func shutdown() {
        queue.async { self.cleanupEngine() }
    }

    private func ensureEngine() -> Bool {
        if let p = process, p.isRunning { return true }
        cleanupEngine()
        guard let binary = resolveClingxBinary() else { return false }
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: binary)
        proc.arguments = ["engine"]
        let inPipe = Pipe()
        let outPipe = Pipe()
        proc.standardInput = inPipe
        proc.standardOutput = outPipe
        proc.standardError = FileHandle.nullDevice
        do {
            try proc.run()
        } catch {
            return false
        }
        process = proc
        stdinHandle = inPipe.fileHandleForWriting
        stdoutHandle = outPipe.fileHandleForReading
        readBuffer = Data()
        return true
    }

    private func cleanupEngine() {
        if let h = stdinHandle { try? h.close() }
        stdinHandle = nil
        stdoutHandle = nil
        if let p = process, p.isRunning { p.terminate() }
        process = nil
        readBuffer = Data()
    }

    private func sendAndRead(_ payload: [String: Any]) -> Data? {
        guard ensureEngine(), let h = stdinHandle else { return nil }
        guard var data = try? JSONSerialization.data(withJSONObject: payload, options: []) else {
            return nil
        }
        data.append(0x0A)
        do {
            try h.write(contentsOf: data)
        } catch {
            cleanupEngine()
            return nil
        }
        guard let line = readLine() else {
            cleanupEngine()
            return nil
        }
        return line
    }

    private func readLine() -> Data? {
        guard let h = stdoutHandle else { return nil }
        while true {
            if let nl = readBuffer.firstIndex(of: 0x0A) {
                let line = readBuffer.subdata(in: 0..<nl)
                readBuffer.removeSubrange(0...nl)
                return line
            }
            // 用 POSIX read 而不是 FileHandle.read(upToCount:)：后者在管道上会一直阻塞
            // 等到凑满 64KB 或 EOF，引擎的一行响应永远凑不满。
            var tmp = [UInt8](repeating: 0, count: 65536)
            let n = tmp.withUnsafeMutableBytes { buf -> Int in
                Darwin.read(h.fileDescriptor, buf.baseAddress, 65536)
            }
            if n > 0 {
                readBuffer.append(contentsOf: tmp[0..<n])
            } else if n == 0 {
                return nil
            } else if errno == EINTR {
                continue
            } else {
                return nil
            }
        }
    }

    private func performSearch(query: String, limit: Int, offset: Int, all: Bool) -> EngineSearchReply {
        var payload: [String: Any] = ["cmd": "search", "query": query, "limit": limit]
        if offset > 0 { payload["offset"] = offset }
        if all { payload["all"] = true }
        return performPayload(payload)
    }

    private func performRecent(limit: Int) -> EngineSearchReply {
        performPayload(["cmd": "recent", "limit": limit])
    }

    private func performPayload(_ payload: [String: Any]) -> EngineSearchReply {
        var data = sendAndRead(payload)
        if data == nil {
            // 引擎可能刚好因空闲退出或崩溃：重启一次再试；仍失败则回退 CLI。
            cleanupEngine()
            data = sendAndRead(payload)
        }
        guard let lineData = data else { return .unavailable }
        guard let obj = try? JSONSerialization.jsonObject(with: lineData) as? [String: Any] else {
            cleanupEngine()
            return .unavailable
        }
        if let ok = obj["ok"] as? Bool, ok == false {
            let code = (obj["code"] as? NSNumber)?.int32Value ?? 1
            let message = obj["error"] as? String ?? "引擎错误"
            return .failure(code, message)
        }
        guard obj["results"] is [[String: Any]],
              let out = String(data: lineData, encoding: .utf8) else {
            cleanupEngine()
            return .unavailable
        }
        return .success(out)
    }
}

func relativeAge(_ builtAt: TimeInterval) -> String {
    if builtAt <= 0 { return "已建立" }
    let secs = max(0, Date().timeIntervalSince1970 - builtAt)
    if secs < 60 { return "刚刚" }
    if secs < 3600 { return "\(Int(secs / 60)) 分钟前" }
    if secs < 86400 { return "\(Int(secs / 3600)) 小时前" }
    return "\(Int(secs / 86400)) 天前"
}

func formatCount(_ n: Int) -> String {
    let f = NumberFormatter()
    f.numberStyle = .decimal
    return f.string(from: NSNumber(value: n)) ?? "\(n)"
}

// MARK: - 搜索面板与结果表格

private func symbolImage(_ name: String, pointSize: CGFloat, weight: NSFont.Weight = .regular) -> NSImage? {
    let config = NSImage.SymbolConfiguration(pointSize: pointSize, weight: weight)
    return NSImage(systemSymbolName: name, accessibilityDescription: nil)?
        .withSymbolConfiguration(config)
}

private func fmtSize(_ size: Int64) -> String {
    if size < 1024 { return "\(size) B" }
    let units = ["KB", "MB", "GB", "TB"]
    var value = Double(size)
    var idx = -1
    repeat {
        value /= 1024
        idx += 1
    } while value >= 1024 && idx < units.count - 1
    if value >= 100 {
        return String(format: "%.0f %@", value, units[idx])
    }
    return String(format: "%.1f %@", value, units[idx])
}

private let cxAbsoluteDateFormatter: DateFormatter = {
    let f = DateFormatter()
    f.dateFormat = "yyyy-MM-dd"
    return f
}()

private func fmtRelativeTime(_ ts: TimeInterval) -> String {
    guard ts > 0 else { return "" }
    let delta = max(0, Date().timeIntervalSince1970 - ts)
    if delta < 60 { return "刚刚" }
    if delta < 3600 { return "\(Int(delta / 60)) 分钟前" }
    if delta < 86400 { return "\(Int(delta / 3600)) 小时前" }
    if delta < 172800 { return "昨天" }
    if delta < 86400 * 7 { return "\(Int(delta / 86400)) 天前" }
    return cxAbsoluteDateFormatter.string(from: Date(timeIntervalSince1970: ts))
}

private func updateRoundedLayer(_ view: NSView, fill: NSColor, border: NSColor?, borderWidth: CGFloat, radius: CGFloat) {
    view.effectiveAppearance.performAsCurrentDrawingAppearance {
        view.layer?.backgroundColor = fill.cgColor
        view.layer?.cornerRadius = radius
        view.layer?.cornerCurve = .continuous
        if let border = border {
            view.layer?.borderWidth = borderWidth
            view.layer?.borderColor = border.cgColor
        } else {
            view.layer?.borderWidth = 0
        }
    }
}

final class GlassBackgroundView: NSVisualEffectView {
    private let cornerRadius: CGFloat = 18
    private var lastMaskSize: NSSize = .zero

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        material = .popover
        blendingMode = .behindWindow
        state = .active
        isEmphasized = false
        updateMask()
    }

    required init?(coder: NSCoder) { fatalError() }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        updateMask()
    }

    override func layout() {
        super.layout()
        updateMask()
    }

    private func updateMask() {
        guard bounds.width > 0, bounds.height > 0 else { return }
        if abs(lastMaskSize.width - bounds.width) < 0.5,
           abs(lastMaskSize.height - bounds.height) < 0.5 {
            return
        }
        lastMaskSize = bounds.size
        let radius = cornerRadius
        let image = NSImage(size: bounds.size, flipped: false) { rect in
            let path = NSBezierPath(roundedRect: rect.insetBy(dx: 0.5, dy: 0.5), xRadius: radius, yRadius: radius)
            path.fill()
            return true
        }
        image.capInsets = NSEdgeInsets(top: radius, left: radius, bottom: radius, right: radius)
        maskImage = image
    }
}

final class GlassBorderView: NSView {
    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.cornerCurve = .continuous
        layer?.masksToBounds = false
    }

    required init?(coder: NSCoder) { fatalError() }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        updateRoundedLayer(self, fill: .clear,
                           border: NSColor.labelColor.withAlphaComponent(0.14),
                           borderWidth: 1, radius: 18)
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        needsDisplay = true
    }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

final class GlassWellView: NSView {
    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.cornerCurve = .continuous
    }

    required init?(coder: NSCoder) { fatalError() }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        updateRoundedLayer(self, fill: NSColor.labelColor.withAlphaComponent(0.07),
                           border: NSColor.labelColor.withAlphaComponent(0.14),
                           borderWidth: 1, radius: 13)
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        needsDisplay = true
    }
}

final class IconButton: NSButton {
    var onClick: (() -> Void)?
    private var hovering = false
    private var tracking: NSTrackingArea?
    private let side: CGFloat

    init(symbol: String, pointSize: CGFloat = 15, side: CGFloat = 24,
         tint: NSColor = .secondaryLabelColor, accessibilityLabel: String) {
        self.side = side
        super.init(frame: .zero)
        isBordered = false
        setButtonType(.momentaryChange)
        wantsLayer = true
        image = IconButton.tintedSymbol(symbol, pointSize: pointSize, weight: .regular, tint: tint)
        imageScaling = .scaleProportionallyDown
        imagePosition = .imageOnly
        target = self
        action = #selector(clicked)
        translatesAutoresizingMaskIntoConstraints = false
        widthAnchor.constraint(equalToConstant: side).isActive = true
        heightAnchor.constraint(equalToConstant: side).isActive = true
        setAccessibilityLabel(accessibilityLabel)
    }

    required init?(coder: NSCoder) { fatalError() }

    private static func tintedSymbol(_ name: String, pointSize: CGFloat,
                                     weight: NSFont.Weight, tint: NSColor) -> NSImage? {
        let base = NSImage.SymbolConfiguration(pointSize: pointSize, weight: weight)
        let palette = NSImage.SymbolConfiguration(paletteColors: [tint])
        return NSImage(systemSymbolName: name, accessibilityDescription: nil)?
            .withSymbolConfiguration(base.applying(palette))
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking = tracking {
            removeTrackingArea(tracking)
        }
        let area = NSTrackingArea(rect: .zero,
                                  options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
                                  owner: self, userInfo: nil)
        addTrackingArea(area)
        tracking = area
    }

    override func mouseEntered(with event: NSEvent) {
        hovering = true
        needsDisplay = true
    }

    override func mouseExited(with event: NSEvent) {
        hovering = false
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        if hovering {
            NSColor.labelColor.withAlphaComponent(0.12).setFill()
            let hoverRect = NSRect(x: (bounds.width - side) / 2,
                                   y: (bounds.height - side) / 2,
                                   width: side, height: side)
            NSBezierPath(roundedRect: hoverRect, xRadius: side / 2, yRadius: side / 2).fill()
        }
        guard let image = image else { return }
        let sz = image.size
        let imageRect = NSRect(x: (bounds.width - sz.width) / 2,
                               y: (bounds.height - sz.height) / 2,
                               width: sz.width, height: sz.height)
        image.draw(in: imageRect, from: .zero, operation: .sourceOver,
                   fraction: 1, respectFlipped: true, hints: nil)
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        needsDisplay = true
    }

    @objc private func clicked() { onClick?() }
}

final class SearchPanel: NSPanel {
    var onReveal: (() -> Void)?
    var onCopy: (() -> Void)?

    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }

    private func performTextAction(_ selector: Selector) -> Bool {
        if let responder = firstResponder, responder.tryToPerform(selector, with: nil) {
            return true
        }
        return NSApp.sendAction(selector, to: nil, from: nil)
    }

    private func performUndo(redo: Bool) -> Bool {
        guard let manager = firstResponder?.undoManager else { return false }
        if redo {
            if manager.canRedo { manager.redo() }
        } else if manager.canUndo {
            manager.undo()
        }
        return true
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if event.modifierFlags.contains(.command),
           let chars = event.charactersIgnoringModifiers?.lowercased() {
            if chars == "r" {
                onReveal?()
                return true
            }
            if chars == "c" {
                let selected = (firstResponder as? NSTextView)?.selectedRange().length ?? 0
                if selected == 0 {
                    onCopy?()
                    return true
                }
            }
            // LSUIElement 应用没有 Edit 菜单，标准编辑快捷键不会经菜单分发；
            // 直接转发给 field editor，否则 ⌘V 等按键无响应。
            let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            if mods.contains(.command), !mods.contains(.option), !mods.contains(.control) {
                switch chars {
                case "v":
                    if performTextAction(#selector(NSText.paste(_:))) { return true }
                case "x":
                    if performTextAction(#selector(NSText.cut(_:))) { return true }
                case "c":
                    if performTextAction(#selector(NSText.copy(_:))) { return true }
                case "a":
                    if performTextAction(#selector(NSText.selectAll(_:))) { return true }
                case "z":
                    if performUndo(redo: mods.contains(.shift)) { return true }
                default:
                    break
                }
            }
        }
        return super.performKeyEquivalent(with: event)
    }
}

final class ResultTable: NSTableView {
    var onOpen: (() -> Void)?
    var onReveal: (() -> Void)?
    var onClose: (() -> Void)?
    var onCopy: (() -> Void)?

    // 焦点留在搜索框里，保证任何时候输入都能继续搜索
    override var acceptsFirstResponder: Bool { false }

    // 右键：先选中光标下的行（如果不在当前多选里），再弹出上下文菜单。
    override func menu(for event: NSEvent) -> NSMenu? {
        let pt = convert(event.locationInWindow, from: nil)
        let row = row(at: pt)
        guard row >= 0 else { return nil }
        if !selectedRowIndexes.contains(row) {
            selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        }
        return menu
    }

    override func keyDown(with event: NSEvent) {
        switch event.keyCode {
        case 53: // Esc
            onClose?()
        case 36, 76: // Return / Enter
            onOpen?()
        default:
            if event.modifierFlags.contains(.command),
               let chars = event.charactersIgnoringModifiers?.lowercased() {
                if chars == "r" {
                    onReveal?()
                    return
                }
                if chars == "c" {
                    onCopy?()
                    return
                }
            }
            super.keyDown(with: event)
        }
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if event.modifierFlags.contains(.command),
           let chars = event.charactersIgnoringModifiers?.lowercased() {
            if chars == "r" {
                onReveal?()
                return true
            }
            if chars == "c" {
                onCopy?()
                return true
            }
        }
        return super.performKeyEquivalent(with: event)
    }
}

final class ResultRowView: NSTableRowView {
    private var hovering = false
    private var tracking: NSTrackingArea?

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking = tracking {
            removeTrackingArea(tracking)
        }
        let area = NSTrackingArea(rect: .zero,
                                  options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
                                  owner: self, userInfo: nil)
        addTrackingArea(area)
        tracking = area
    }

    override func mouseEntered(with event: NSEvent) {
        hovering = true
        needsDisplay = true
    }

    override func mouseExited(with event: NSEvent) {
        hovering = false
        needsDisplay = true
    }

    override var isEmphasized: Bool {
        get { true }
        set {}
    }

    override var interiorBackgroundStyle: NSView.BackgroundStyle { .normal }

    override func drawBackground(in dirtyRect: NSRect) {
        guard hovering, !isSelected else { return }
        let rect = bounds.insetBy(dx: 8, dy: 2)
        NSColor.labelColor.withAlphaComponent(0.07).setFill()
        NSBezierPath(roundedRect: rect, xRadius: 10, yRadius: 10).fill()
    }

    override func drawSelection(in dirtyRect: NSRect) {
        let rect = bounds.insetBy(dx: 8, dy: 2)
        let path = NSBezierPath(roundedRect: rect, xRadius: 10, yRadius: 10)
        NSColor.controlAccentColor.withAlphaComponent(0.24).setFill()
        path.fill()
        NSColor.controlAccentColor.withAlphaComponent(0.42).setStroke()
        path.lineWidth = 0.8
        path.stroke()
    }
}

final class ResultCellView: NSTableCellView {
    private static let iconCache: NSCache<NSString, NSImage> = {
        let cache = NSCache<NSString, NSImage>()
        cache.countLimit = 256
        return cache
    }()
    private let iconView = NSImageView()
    private let nameLabel = NSTextField(labelWithString: "")
    private let pathLabel = NSTextField(labelWithString: "")
    private let metaLabel = NSTextField(labelWithString: "")

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setup()
    }

    required init?(coder: NSCoder) { fatalError() }

    private func setup() {
        iconView.translatesAutoresizingMaskIntoConstraints = false
        iconView.imageScaling = .scaleProportionallyDown
        addSubview(iconView)

        nameLabel.translatesAutoresizingMaskIntoConstraints = false
        nameLabel.font = NSFont.systemFont(ofSize: 13.5, weight: .medium)
        nameLabel.textColor = .labelColor
        nameLabel.lineBreakMode = .byTruncatingMiddle
        nameLabel.maximumNumberOfLines = 1
        nameLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        addSubview(nameLabel)

        pathLabel.translatesAutoresizingMaskIntoConstraints = false
        pathLabel.font = NSFont.systemFont(ofSize: 11.5, weight: .regular)
        pathLabel.textColor = .secondaryLabelColor
        pathLabel.lineBreakMode = .byTruncatingMiddle
        pathLabel.maximumNumberOfLines = 1
        pathLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        addSubview(pathLabel)

        metaLabel.translatesAutoresizingMaskIntoConstraints = false
        metaLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 11.5, weight: .regular)
        metaLabel.textColor = .secondaryLabelColor
        metaLabel.alignment = .right
        metaLabel.maximumNumberOfLines = 1
        metaLabel.setContentHuggingPriority(.required, for: .horizontal)
        metaLabel.setContentCompressionResistancePriority(.required, for: .horizontal)
        addSubview(metaLabel)

        NSLayoutConstraint.activate([
            iconView.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
            iconView.centerYAnchor.constraint(equalTo: centerYAnchor),
            iconView.widthAnchor.constraint(equalToConstant: 20),
            iconView.heightAnchor.constraint(equalToConstant: 20),

            nameLabel.leadingAnchor.constraint(equalTo: iconView.trailingAnchor, constant: 10),
            nameLabel.topAnchor.constraint(equalTo: topAnchor, constant: 6),
            nameLabel.trailingAnchor.constraint(lessThanOrEqualTo: metaLabel.leadingAnchor, constant: -10),

            pathLabel.leadingAnchor.constraint(equalTo: nameLabel.leadingAnchor),
            pathLabel.topAnchor.constraint(equalTo: nameLabel.bottomAnchor, constant: -1),
            pathLabel.trailingAnchor.constraint(lessThanOrEqualTo: metaLabel.leadingAnchor, constant: -10),

            metaLabel.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -14),
            metaLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }

    func configure(item: [String: Any]) {
        let path = item["path"] as? String ?? ""
        let name = item["name"] as? String ?? ""
        let isDir = item["is_dir"] as? Bool ?? false

        nameLabel.stringValue = isDir ? name + "/" : name
        pathLabel.stringValue = (path as NSString).abbreviatingWithTildeInPath

        let cacheKey = path as NSString
        if let cached = ResultCellView.iconCache.object(forKey: cacheKey) {
            iconView.image = cached
        } else {
            let icon = NSWorkspace.shared.icon(forFile: path)
            icon.size = NSSize(width: 20, height: 20)
            ResultCellView.iconCache.setObject(icon, forKey: cacheKey)
            iconView.image = icon
        }

        if isDir {
            metaLabel.stringValue = ""
        } else {
            let size = (item["size"] as? NSNumber)?.int64Value ?? 0
            let mtime = (item["mtime"] as? NSNumber)?.doubleValue ?? 0
            let time = fmtRelativeTime(mtime)
            metaLabel.stringValue = time.isEmpty ? fmtSize(size) : "\(fmtSize(size)) · \(time)"
        }
        let kind = isDir ? "文件夹" : "文件"
        setAccessibilityLabel("\(name)，\(kind)，\(path)")
    }
}

final class EmptyStateView: NSView {
    enum Kind { case hint, build, noResults, error }

    private let symbolView = NSImageView()
    private let actionButton = IconButton(symbol: "tray.and.arrow.down", pointSize: 22,
                                          side: 40, tint: .labelColor,
                                          accessibilityLabel: "建立索引")
    var onAction: (() -> Void)?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setup()
    }

    required init?(coder: NSCoder) { fatalError() }

    private func setup() {
        symbolView.translatesAutoresizingMaskIntoConstraints = false
        symbolView.imageScaling = .scaleProportionallyDown
        symbolView.contentTintColor = .secondaryLabelColor

        actionButton.isHidden = true
        actionButton.onClick = { [weak self] in self?.onAction?() }

        let stack = NSStackView(views: [symbolView, actionButton])
        stack.orientation = .vertical
        stack.alignment = .centerX
        stack.spacing = 14
        stack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stack)

        NSLayoutConstraint.activate([
            symbolView.widthAnchor.constraint(equalToConstant: 46),
            symbolView.heightAnchor.constraint(equalToConstant: 46),
            stack.leadingAnchor.constraint(equalTo: leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: trailingAnchor),
            stack.topAnchor.constraint(equalTo: topAnchor),
            stack.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
    }

    func configure(kind: Kind, showBuildAction: Bool = false) {
        let symbol: String
        let size: CGFloat
        let weight: NSFont.Weight = .thin
        let tint: NSColor
        switch kind {
        case .hint:
            symbol = "magnifyingglass"
            size = 34
            tint = .secondaryLabelColor
            symbolView.setAccessibilityLabel("空搜索")
        case .build:
            symbol = "tray.and.arrow.down"
            size = 34
            tint = .secondaryLabelColor
            symbolView.setAccessibilityLabel("正在建立索引")
        case .noResults:
            symbol = "magnifyingglass"
            size = 34
            tint = .tertiaryLabelColor
            symbolView.setAccessibilityLabel("没有结果")
        case .error:
            symbol = "exclamationmark.triangle"
            size = 34
            tint = .systemOrange
            symbolView.setAccessibilityLabel("错误")
        }
        symbolView.image = symbolImage(symbol, pointSize: size, weight: weight)
            ?? symbolImage("magnifyingglass", pointSize: size, weight: weight)
        symbolView.contentTintColor = tint
        actionButton.isHidden = !showBuildAction
    }
}

final class ResultsContainerView: NSView {
    let scroll = NSScrollView()
    let table = ResultTable()
    let emptyView = EmptyStateView()

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setup()
    }

    required init?(coder: NSCoder) { fatalError() }

    private func setup() {
        wantsLayer = true

        scroll.hasVerticalScroller = true
        scroll.hasHorizontalScroller = false
        scroll.autohidesScrollers = true
        scroll.drawsBackground = false
        scroll.borderType = .noBorder
        scroll.scrollerStyle = .overlay
        scroll.contentView.drawsBackground = false

        table.usesAlternatingRowBackgroundColors = false
        table.backgroundColor = .clear
        table.rowHeight = 46
        table.intercellSpacing = NSSize(width: 0, height: 2)
        table.allowsMultipleSelection = true
        table.allowsEmptySelection = true
        table.selectionHighlightStyle = .regular
        table.style = .plain
        table.columnAutoresizingStyle = .lastColumnOnlyAutoresizingStyle
        table.headerView = nil
        table.setAccessibilityLabel("搜索结果")
        table.focusRingType = .none
        table.usesAutomaticRowHeights = false

        let itemCol = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("item"))
        itemCol.resizingMask = .autoresizingMask
        itemCol.width = 720
        table.addTableColumn(itemCol)
        scroll.documentView = table
        addSubview(scroll)

        emptyView.translatesAutoresizingMaskIntoConstraints = false
        addSubview(emptyView)
        NSLayoutConstraint.activate([
            emptyView.centerXAnchor.constraint(equalTo: centerXAnchor),
            emptyView.centerYAnchor.constraint(equalTo: centerYAnchor),
            emptyView.leadingAnchor.constraint(greaterThanOrEqualTo: leadingAnchor, constant: 24),
            emptyView.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -24),
            emptyView.topAnchor.constraint(greaterThanOrEqualTo: topAnchor, constant: 12),
            emptyView.bottomAnchor.constraint(lessThanOrEqualTo: bottomAnchor, constant: -12),
        ])
    }

    override func layout() {
        super.layout()
        scroll.frame = bounds
        syncTableWidth()
    }

    func syncTableWidth() {
        let width = scroll.contentSize.width
        guard width > 0 else { return }
        if abs(table.frame.width - width) > 0.5 {
            table.setFrameSize(NSSize(width: width, height: table.frame.height))
        }
    }
}

final class SearchWindowController: NSObject, NSTableViewDataSource, NSTableViewDelegate, NSTextFieldDelegate {
    let panel: SearchPanel
    let glass = GlassBackgroundView()
    let borderOverlay = GlassBorderView()
    let searchWell = GlassWellView()
    let searchIcon = NSImageView()
    let searchField = NSTextField()
    let clearButton = IconButton(symbol: "xmark.circle.fill", pointSize: 15, side: 20,
                                 tint: .tertiaryLabelColor, accessibilityLabel: "清空")
    let resultsContainer = ResultsContainerView()
    let hud = NSStackView()
    let spinner = NSProgressIndicator()
    let hudWarning = NSImageView()
    let hudFeedback = NSImageView()
    let countLabel = NSTextField(labelWithString: "")
    let expandButton = IconButton(symbol: "arrow.down.circle", pointSize: 16, side: 24,
                                  tint: .secondaryLabelColor, accessibilityLabel: "加载全部")

    var table: ResultTable { resultsContainer.table }

    var results: [[String: Any]] = []
    var generation = 0
    var visibilityToken = 0
    var debounceWork: DispatchWorkItem?
    var currentProcess: Process?
    var buildProcess: Process?
    var watcherBuildInProgress = false
    var isBuilding: Bool { buildProcess != nil || watcherBuildInProgress }
    let engineClient = ClingxEngineClient()
    var stats: IndexStats?
    var statsRefreshInFlight = false
    var statsToken = 0
    var lastFieldLength = 0
    var autoAllWork: DispatchWorkItem?
    var currentQuery = ""
    var currentSearchAll = false
    var currentTotal = 0
    var searchInFlight = false
    var pagingInFlight = false
    var canExpandAll = false
    var hudError = false
    var feedbackToken = 0
    var autoBuildIfMissing = false
    private var didAutoBuild = false
    let autoShowAllLimit = 5_000
    let manualShowAllLimit = 50_000
    let pageSize = 1_000

    override init() {
        panel = SearchPanel(contentRect: NSRect(x: 0, y: 0, width: 780, height: 520),
                            styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
                            backing: .buffered, defer: false)
        super.init()
        setup()
    }

    func setup() {
        panel.isReleasedWhenClosed = false
        panel.title = "clingx"
        panel.titleVisibility = .hidden
        panel.titlebarAppearsTransparent = true
        panel.titlebarSeparatorStyle = .none
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.isMovableByWindowBackground = true
        panel.level = .floating
        panel.hidesOnDeactivate = true
        panel.minSize = NSSize(width: 520, height: 360)
        panel.collectionBehavior = [.fullScreenAuxiliary, .moveToActiveSpace]
        panel.standardWindowButton(.closeButton)?.isHidden = true
        panel.standardWindowButton(.miniaturizeButton)?.isHidden = true
        panel.standardWindowButton(.zoomButton)?.isHidden = true
        panel.onReveal = { [weak self] in self?.revealSelected() }
        panel.onCopy = { [weak self] in self?.copySelected() }

        glass.frame = NSRect(x: 0, y: 0, width: 780, height: 520)
        glass.autoresizingMask = [.width, .height]
        panel.contentView = glass

        // 搜索框
        searchWell.translatesAutoresizingMaskIntoConstraints = false
        glass.addSubview(searchWell)

        searchIcon.translatesAutoresizingMaskIntoConstraints = false
        searchIcon.image = symbolImage("magnifyingglass", pointSize: 15, weight: .medium)
        searchIcon.imageScaling = .scaleProportionallyDown
        searchIcon.contentTintColor = .secondaryLabelColor
        searchWell.addSubview(searchIcon)

        searchField.translatesAutoresizingMaskIntoConstraints = false
        searchField.isBordered = false
        searchField.drawsBackground = false
        searchField.focusRingType = .none
        searchField.isEditable = true
        searchField.isSelectable = true
        searchField.font = NSFont.systemFont(ofSize: 17, weight: .regular)
        searchField.textColor = .labelColor
        searchField.delegate = self
        searchField.cell?.usesSingleLineMode = true
        searchField.cell?.isScrollable = true
        searchField.cell?.wraps = false
        searchField.cell?.lineBreakMode = .byTruncatingTail
        searchField.setAccessibilityLabel("搜索")
        searchWell.addSubview(searchField)

        clearButton.target = self
        clearButton.action = #selector(clearClicked(_:))
        clearButton.isHidden = true
        searchWell.addSubview(clearButton)

        // 结果区
        resultsContainer.translatesAutoresizingMaskIntoConstraints = false
        glass.addSubview(resultsContainer)
        table.dataSource = self
        table.delegate = self
        table.target = self
        table.doubleAction = #selector(tableDoubleClicked(_:))
        table.onOpen = { [weak self] in self?.openSelected() }
        table.onReveal = { [weak self] in self?.revealSelected() }
        table.onClose = { [weak self] in self?.hidePanel() }
        table.onCopy = { [weak self] in self?.copySelected() }

        // 右键菜单保留 macOS 标准菜单文字（HIG / 辅助功能），附 SF Symbols 便于扫视
        let contextMenu = NSMenu()
        contextMenu.autoenablesItems = false
        let menuSpec: [(String, String, Selector)] = [
            ("打开", "arrow.up.forward.app", #selector(contextMenuOpen(_:))),
            ("在访达中显示", "folder", #selector(contextMenuReveal(_:))),
            ("打开所在文件夹", "folder.fill", #selector(contextMenuOpenParent(_:))),
            ("", "", #selector(contextMenuNoop(_:))),
            ("复制路径", "doc.on.doc", #selector(contextMenuCopyPath(_:))),
            ("复制文件名", "textformat", #selector(contextMenuCopyName(_:))),
            ("复制所在文件夹路径", "folder.badge.gearshape", #selector(contextMenuCopyParent(_:))),
        ]
        for (title, symbol, action) in menuSpec {
            if title.isEmpty {
                contextMenu.addItem(.separator())
                continue
            }
            let item = NSMenuItem(title: title, action: action, keyEquivalent: "")
            item.target = self
            item.isEnabled = true
            if let image = symbolImage(symbol, pointSize: 13, weight: .regular) {
                image.size = NSSize(width: 14, height: 14)
                item.image = image
            }
            contextMenu.addItem(item)
        }
        table.menu = contextMenu
        resultsContainer.emptyView.onAction = { [weak self] in self?.startBuild(quickFirst: true) }

        // 零文字 HUD：进度 / 警告 / 复制反馈 / 数字计数 / 加载全部图标
        hud.translatesAutoresizingMaskIntoConstraints = false
        hud.orientation = .horizontal
        hud.alignment = .centerY
        hud.spacing = 8
        hud.detachesHiddenViews = true
        glass.addSubview(hud)

        spinner.translatesAutoresizingMaskIntoConstraints = false
        spinner.style = .spinning
        spinner.controlSize = .small
        spinner.isDisplayedWhenStopped = false
        spinner.isHidden = true
        hud.addArrangedSubview(spinner)

        hudWarning.translatesAutoresizingMaskIntoConstraints = false
        hudWarning.image = symbolImage("exclamationmark.triangle.fill", pointSize: 11, weight: .regular)
        hudWarning.imageScaling = .scaleProportionallyDown
        hudWarning.contentTintColor = .systemOrange
        hudWarning.isHidden = true
        hudWarning.setAccessibilityLabel("警告")
        hud.addArrangedSubview(hudWarning)

        hudFeedback.translatesAutoresizingMaskIntoConstraints = false
        hudFeedback.image = symbolImage("checkmark.circle.fill", pointSize: 13, weight: .semibold)
        hudFeedback.imageScaling = .scaleProportionallyDown
        hudFeedback.contentTintColor = .systemGreen
        hudFeedback.isHidden = true
        hud.addArrangedSubview(hudFeedback)

        countLabel.translatesAutoresizingMaskIntoConstraints = false
        countLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 11.5, weight: .medium)
        countLabel.textColor = .secondaryLabelColor
        countLabel.isHidden = true
        hud.addArrangedSubview(countLabel)

        expandButton.isHidden = true
        expandButton.onClick = { [weak self] in self?.expandAllClicked() }
        hud.addArrangedSubview(expandButton)

        NSLayoutConstraint.activate([
            searchWell.topAnchor.constraint(equalTo: glass.topAnchor, constant: 36),
            searchWell.leadingAnchor.constraint(equalTo: glass.leadingAnchor, constant: 12),
            searchWell.trailingAnchor.constraint(equalTo: glass.trailingAnchor, constant: -12),
            searchWell.heightAnchor.constraint(equalToConstant: 46),

            searchIcon.leadingAnchor.constraint(equalTo: searchWell.leadingAnchor, constant: 14),
            searchIcon.centerYAnchor.constraint(equalTo: searchWell.centerYAnchor),
            searchIcon.widthAnchor.constraint(equalToConstant: 18),
            searchIcon.heightAnchor.constraint(equalToConstant: 18),

            clearButton.trailingAnchor.constraint(equalTo: searchWell.trailingAnchor, constant: -12),
            clearButton.centerYAnchor.constraint(equalTo: searchWell.centerYAnchor),

            searchField.leadingAnchor.constraint(equalTo: searchIcon.trailingAnchor, constant: 10),
            searchField.trailingAnchor.constraint(equalTo: clearButton.leadingAnchor, constant: -6),
            searchField.centerYAnchor.constraint(equalTo: searchWell.centerYAnchor),
            searchField.heightAnchor.constraint(equalToConstant: 24),

            resultsContainer.topAnchor.constraint(equalTo: searchWell.bottomAnchor, constant: 10),
            resultsContainer.leadingAnchor.constraint(equalTo: glass.leadingAnchor),
            resultsContainer.trailingAnchor.constraint(equalTo: glass.trailingAnchor),
            resultsContainer.bottomAnchor.constraint(equalTo: glass.bottomAnchor, constant: -32),

            hud.trailingAnchor.constraint(equalTo: glass.trailingAnchor, constant: -14),
            hud.bottomAnchor.constraint(equalTo: glass.bottomAnchor, constant: -10),
            hud.leadingAnchor.constraint(greaterThanOrEqualTo: glass.leadingAnchor, constant: 14),
            hud.heightAnchor.constraint(equalToConstant: 24),

            spinner.widthAnchor.constraint(equalToConstant: 16),
            spinner.heightAnchor.constraint(equalToConstant: 16),
        ])

        // 边框叠在最上层，不拦截点击
        borderOverlay.translatesAutoresizingMaskIntoConstraints = false
        glass.addSubview(borderOverlay)
        NSLayoutConstraint.activate([
            borderOverlay.leadingAnchor.constraint(equalTo: glass.leadingAnchor),
            borderOverlay.trailingAnchor.constraint(equalTo: glass.trailingAnchor),
            borderOverlay.topAnchor.constraint(equalTo: glass.topAnchor),
            borderOverlay.bottomAnchor.constraint(equalTo: glass.bottomAnchor),
        ])

        showHintState()
    }

    func updateClearButton() {
        clearButton.isHidden = searchField.stringValue.isEmpty
    }

    // MARK: 显示与定位

    func show(initialQuery: String, thenBuild: Bool = false) {
        if searchField.stringValue != initialQuery {
            searchField.stringValue = initialQuery
        }
        lastFieldLength = searchField.stringValue.count
        updateClearButton()
        applyStatsToUI()
        positionPanel()

        visibilityToken += 1
        panel.alphaValue = 0
        NSApp.activate(ignoringOtherApps: true)
        panel.makeKeyAndOrderFront(nil)
        panel.makeFirstResponder(searchField)
        let reduceMotion = NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = reduceMotion ? 0 : 0.06
            ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
            panel.animator().alphaValue = 1
        }
        refreshStatsAsync()

        if !initialQuery.isEmpty {
            searchField.currentEditor()?.selectAll(nil)
            runSearch(initialQuery)
        } else {
            debounceWork?.cancel()
            debounceWork = nil
            autoAllWork?.cancel()
            autoAllWork = nil
            generation += 1
            searchInFlight = false
            pagingInFlight = false
            currentTotal = 0
            currentProcess?.terminate()
            currentProcess = nil
            results = []
            table.reloadData()
            showHintState()
            resetHUD()
            if let st = stats, st.exists {
                loadRecent()
            }
        }
        if thenBuild {
            startBuild(quickFirst: true)
        }
    }

    func prewarm() {
        guard !panel.isVisible else { return }
        positionPanel()
        let savedAlpha = panel.alphaValue
        panel.alphaValue = 0
        panel.orderFrontRegardless()
        panel.layoutIfNeeded()
        panel.displayIfNeeded()
        panel.orderOut(nil)
        panel.alphaValue = savedAlpha
        panel.invalidateShadow()
        resultsContainer.syncTableWidth()
        _ = NSWorkspace.shared.icon(forFile: NSHomeDirectory())
    }

    /// 应用退出时调用：取消搜索子进程并关闭引擎管道。
    func shutdown() {
        debounceWork?.cancel()
        debounceWork = nil
        autoAllWork?.cancel()
        autoAllWork = nil
        generation += 1
        searchInFlight = false
        pagingInFlight = false
        currentProcess?.terminate()
        currentProcess = nil
        engineClient.shutdown()
    }

    func positionPanel() {
        let size = panel.frame.size
        guard let vf = NSScreen.main?.visibleFrame else {
            panel.center()
            return
        }
        let x = vf.midX - size.width / 2
        let topInset = max(56, vf.height * 0.14)
        let y = max(vf.minY + 24, vf.maxY - topInset - size.height)
        panel.setFrameOrigin(NSPoint(x: round(x), y: round(y)))
    }

    func hidePanel() {
        debounceWork?.cancel()
        debounceWork = nil
        autoAllWork?.cancel()
        autoAllWork = nil
        // 取消正在跑的一次性 CLI 搜索（如内容搜索），并让在途结果失效。
        generation += 1
        searchInFlight = false
        pagingInFlight = false
        currentProcess?.terminate()
        currentProcess = nil
        visibilityToken += 1
        let token = visibilityToken
        let reduceMotion = NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = reduceMotion ? 0 : 0.07
            self.panel.animator().alphaValue = 0
        }, completionHandler: { [weak self] in
            guard let self = self, self.visibilityToken == token else { return }
            self.panel.orderOut(nil)
            self.panel.alphaValue = 1
        })
    }

    func showHintState() {
        let missing = (stats?.exists == false)
        let hasBinary = resolveClingxBinary() != nil
        if !hasBinary {
            resultsContainer.emptyView.configure(kind: .error)
        } else if isBuilding {
            resultsContainer.emptyView.configure(kind: .build)
        } else {
            resultsContainer.emptyView.configure(kind: .hint, showBuildAction: missing)
        }
        resultsContainer.emptyView.isHidden = false
        resultsContainer.scroll.isHidden = true
        updateHUD()
    }

    func showNoResultsState() {
        resultsContainer.emptyView.configure(kind: .noResults)
        resultsContainer.emptyView.isHidden = false
        resultsContainer.scroll.isHidden = true
        announce("没有结果")
        updateHUD()
    }

    func showErrorState() {
        resultsContainer.emptyView.configure(kind: .error)
        resultsContainer.emptyView.isHidden = false
        resultsContainer.scroll.isHidden = true
        announce("搜索失败")
        updateHUD()
    }

    func announce(_ message: String) {
        guard !message.isEmpty else { return }
        NSAccessibility.post(
            element: panel,
            notification: .announcementRequested,
            userInfo: [
                .announcement: message,
                .priority: NSAccessibilityPriorityLevel.medium.rawValue,
            ]
        )
    }

    func hideEmptyState() {
        resultsContainer.emptyView.isHidden = true
        resultsContainer.scroll.isHidden = false
    }

    func resetHUD() {
        canExpandAll = false
        hudError = false
        countLabel.stringValue = ""
        countLabel.isHidden = true
        expandButton.isHidden = true
        updateHUD()
    }

    func updateHUD() {
        let busy = isBuilding || searchInFlight || pagingInFlight
        if busy {
            if spinner.isHidden { spinner.startAnimation(nil) }
            spinner.isHidden = false
        } else {
            if !spinner.isHidden { spinner.stopAnimation(nil) }
            spinner.isHidden = true
        }
        hudWarning.isHidden = !hudError
        countLabel.isHidden = results.isEmpty || countLabel.stringValue.isEmpty
        expandButton.isHidden = !canExpandAll
        hud.isHidden = spinner.isHidden && hudWarning.isHidden && hudFeedback.isHidden
            && countLabel.isHidden && expandButton.isHidden
    }

    func flashFeedback(symbol: String, tint: NSColor) {
        feedbackToken += 1
        let token = feedbackToken
        hudFeedback.image = symbolImage(symbol, pointSize: 13, weight: .semibold)
        hudFeedback.contentTintColor = tint
        hudFeedback.isHidden = false
        updateHUD()
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.7) { [weak self] in
            guard let self = self, self.feedbackToken == token else { return }
            self.hudFeedback.isHidden = true
            self.updateHUD()
        }
    }

    func expandAllClicked() {
        guard canExpandAll else { return }
        let q = currentQuery
        let trimmed = searchField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty, q == trimmed else { return }
        canExpandAll = false
        updateHUD()
        runSearch(q, all: true)
    }

    // MARK: 索引状态

    func applyStatsToUI() {
        let trimmed = searchField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty && results.isEmpty {
            if let st = stats, st.exists, !searchInFlight {
                loadRecent()
            } else {
                showHintState()
            }
        }
        updateHUD()
    }

    func maybeAutoBuild() {
        guard autoBuildIfMissing, !didAutoBuild, buildProcess == nil,
              let st = stats, !st.exists, resolveClingxBinary() != nil else { return }
        didAutoBuild = true
        startBuild(quickFirst: true)
    }

    func refreshStatsSync(syncWatcher: Bool = true) {
        guard let binary = resolveClingxBinary() else {
            statsToken += 1
            statsRefreshInFlight = false
            stats = nil
            applyStatsToUI()
            if syncWatcher { appDelegate?.syncIndexWatcher() }
            return
        }
        statsToken += 1
        statsRefreshInFlight = false
        stats = fetchIndexStats(binary: binary)
        applyStatsToUI()
        maybeAutoBuild()
        if syncWatcher { appDelegate?.syncIndexWatcher() }
    }

    func refreshStatsAsync() {
        if statsRefreshInFlight || isBuilding { return }
        guard resolveClingxBinary() != nil else {
            stats = nil
            applyStatsToUI()
            appDelegate?.syncIndexWatcher()
            return
        }
        statsRefreshInFlight = true
        statsToken += 1
        let token = statsToken
        engineClient.stats { [weak self] st in
            guard let self = self, token == self.statsToken else { return }
            self.statsRefreshInFlight = false
            self.stats = st
            self.applyStatsToUI()
            self.maybeAutoBuild()
            appDelegate?.syncIndexWatcher()
        }
    }

    // MARK: 搜索

    func controlTextDidChange(_ obj: Notification) {
        updateClearButton()
        let text = searchField.stringValue
        if let editor = searchField.currentEditor() as? NSTextView, editor.hasMarkedText() {
            return
        }
        let delta = abs(text.count - lastFieldLength)
        lastFieldLength = text.count
        if delta > 1 && !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            runSearch(text)
            return
        }
        scheduleSearch(text)
    }

    @objc func clearClicked(_ sender: Any?) {
        searchField.stringValue = ""
        lastFieldLength = 0
        updateClearButton()
        runSearch("")
        panel.makeFirstResponder(searchField)
    }

    func scheduleSearch(_ text: String) {
        debounceWork?.cancel()
        debounceWork = nil
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty {
            runSearch("")
            return
        }
        let work = DispatchWorkItem { [weak self] in
            self?.runSearch(text)
        }
        debounceWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.03, execute: work)
    }

    /// 内容查询（`[词]` / `content:`）可能跑 mdfind/rg 数百毫秒，路由到一次性 CLI，
    /// 避免阻塞持久引擎的串行队列；其余查询走引擎（毫秒级、去重表缓存）。
    func needsOneShotCLI(_ query: String) -> Bool {
        isContentSearchQuery(query)
    }

    /// 空查询时显示最近修改的文件：第一屏就有可操作的真实结果，新手不需要先理解空界面。
    func loadRecent() {
        let trimmed = searchField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.isEmpty else { return }
        debounceWork?.cancel()
        debounceWork = nil
        autoAllWork?.cancel()
        autoAllWork = nil
        generation += 1
        let gen = generation
        currentProcess?.terminate()
        currentProcess = nil
        currentQuery = ""
        currentSearchAll = true
        currentTotal = 0
        pagingInFlight = false
        canExpandAll = false
        hudError = false
        guard let binary = resolveClingxBinary() else {
            searchInFlight = false
            results = []
            table.reloadData()
            hudError = true
            showErrorState()
            updateHUD()
            return
        }
        guard let st = stats, st.exists else {
            searchInFlight = false
            results = []
            table.reloadData()
            showHintState()
            resetHUD()
            return
        }
        _ = st
        searchInFlight = true
        updateHUD()
        engineClient.recent(limit: 200) { [weak self] reply in
            guard let self = self, gen == self.generation else { return }
            switch reply {
            case .success(let out):
                self.searchInFlight = false
                self.applySearchResult(status: 0, out: out, err: "")
            case .failure(let code, let message):
                self.searchInFlight = false
                self.applySearchResult(status: code, out: "", err: message)
            case .unavailable:
                // 引擎不可用时退回一次性 CLI 的日期查询，保证仍能看到真实文件。
                self.launchCliSearch(binary: binary, query: "dm:thisweek", gen: gen,
                                     all: false, offset: 0, paging: false)
            }
        }
    }

    func reloadAfterBuild() {
        let q = searchField.stringValue
        if q.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            if let st = stats, st.exists {
                if !searchInFlight { loadRecent() }
            } else {
                showHintState()
            }
        } else {
            runSearch(q)
        }
    }

    func runSearch(_ raw: String, all: Bool = false) {
        let query = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        debounceWork?.cancel()
        debounceWork = nil
        autoAllWork?.cancel()
        autoAllWork = nil
        if query.isEmpty {
            loadRecent()
            return
        }
        generation += 1
        let gen = generation
        currentProcess?.terminate()
        currentProcess = nil
        currentQuery = query
        currentSearchAll = all
        currentTotal = 0
        pagingInFlight = false
        canExpandAll = false
        hudError = false
        searchInFlight = true
        updateHUD()
        guard let binary = resolveClingxBinary() else {
            searchInFlight = false
            results = []
            table.reloadData()
            hudError = true
            showErrorState()
            updateHUD()
            return
        }
        if needsOneShotCLI(query) {
            launchCliSearch(binary: binary, query: query, gen: gen, all: all, offset: 0, paging: false)
            return
        }
        engineClient.search(query: query, limit: 200, offset: 0, all: all) { [weak self] reply in
            guard let self = self, gen == self.generation else { return }
            switch reply {
            case .success(let out):
                self.currentProcess = nil
                self.searchInFlight = false
                self.applySearchResult(status: 0, out: out, err: "")
            case .failure(let code, let message):
                self.currentProcess = nil
                self.searchInFlight = false
                self.applySearchResult(status: code, out: "", err: message)
            case .unavailable:
                self.launchCliSearch(binary: binary, query: query, gen: gen, all: all,
                                     offset: 0, paging: false)
            }
        }
    }

    func launchCliSearch(binary: String, query: String, gen: Int, all: Bool,
                         offset: Int = 0, paging: Bool = false) {
        var args = ["search", query, "--json"]
        if all {
            args.append("--all")
        } else {
            args += ["-n", "\(paging ? pageSize : 200)"]
            if offset > 0 {
                args += ["--offset", "\(offset)"]
            }
        }
        do {
            currentProcess = try launchClingx(
                binary: binary,
                arguments: args
            ) { [weak self] status, outData, errData in
                let outStr = String(data: outData, encoding: .utf8) ?? ""
                let errStr = String(data: errData, encoding: .utf8) ?? ""
                DispatchQueue.main.async {
                    guard let self = self, gen == self.generation else { return }
                    self.currentProcess = nil
                    if paging {
                        self.pagingInFlight = false
                        self.applyPagingResult(status: status, out: outStr, err: errStr)
                    } else {
                        self.searchInFlight = false
                        self.applySearchResult(status: status, out: outStr, err: errStr)
                    }
                }
            }
        } catch {
            currentProcess = nil
            if paging {
                pagingInFlight = false
                updateHUD()
            } else {
                searchInFlight = false
                hudError = true
                showErrorState()
                updateHUD()
            }
        }
    }

    /// 少量截断结果：静默等待 120 ms，确认用户没有继续输入后自动拉取全部。
    func scheduleAutoAll(query: String, gen: Int) {
        autoAllWork?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self = self, gen == self.generation,
                  self.currentQuery == query, !self.currentSearchAll else { return }
            self.runSearch(query, all: true)
        }
        autoAllWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.12, execute: work)
    }

    func applySearchResult(status: Int32, out: String, err: String) {
        if status == 0 {
            guard let data = out.data(using: .utf8),
                  let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let items = obj["results"] as? [[String: Any]] else {
                results = []
                table.reloadData()
                hudError = true
                showErrorState()
                updateHUD()
                return
            }
            let total = (obj["total"] as? NSNumber)?.intValue ?? items.count
            currentTotal = total
            let warnings = obj["warnings"] as? [String] ?? []
            results = items
            table.reloadData()
            resultsContainer.syncTableWidth()
            hudError = !warnings.isEmpty
            hudWarning.setAccessibilityLabel(warnings.isEmpty ? "警告" : warnings.joined(separator: "；"))
            canExpandAll = false
            if !items.isEmpty {
                hideEmptyState()
                table.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
                table.scrollRowToVisible(0)
                if items.count < total && !currentSearchAll {
                    countLabel.stringValue = "\(formatCount(items.count))/\(formatCount(total))"
                    if total <= autoShowAllLimit && !needsOneShotCLI(currentQuery) {
                        scheduleAutoAll(query: currentQuery, gen: generation)
                    } else {
                        canExpandAll = total <= manualShowAllLimit
                    }
                } else {
                    countLabel.stringValue = formatCount(items.count)
                }
                countLabel.setAccessibilityLabel("\(formatCount(total)) 项结果")
                if warnings.isEmpty {
                    announce("\(formatCount(total)) 项结果")
                } else {
                    announce("\(formatCount(total)) 项结果，\(warnings.count) 条警告")
                }
                updateHUD()
            } else if !warnings.isEmpty {
                countLabel.stringValue = ""
                showErrorState()
                updateHUD()
            } else {
                countLabel.stringValue = ""
                showNoResultsState()
                updateHUD()
            }
            return
        }
        results = []
        table.reloadData()
        countLabel.stringValue = ""
        if status == 2 && err.contains("索引不存在") {
            refreshStatsSync()
            if stats?.exists == true {
                hudError = true
                showErrorState()
            } else {
                hudError = false
                showHintState()
            }
            updateHUD()
            return
        }
        hudError = true
        showErrorState()
        updateHUD()
    }

    /// 滚动接近列表底部时按页加载后续结果；超过 50,000 项时不再需要一次性拉全。
    func maybeLoadMore(forRow row: Int) {
        guard !currentSearchAll, !searchInFlight, !pagingInFlight,
              currentTotal > autoShowAllLimit,
              results.count < currentTotal,
              row >= results.count - 80 else { return }
        let trimmed = searchField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !currentQuery.isEmpty, currentQuery == trimmed else { return }
        loadNextPage()
    }

    func loadNextPage() {
        guard !pagingInFlight, !searchInFlight, !currentSearchAll,
              results.count < currentTotal else { return }
        let trimmed = searchField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !currentQuery.isEmpty, currentQuery == trimmed,
              let binary = resolveClingxBinary() else { return }
        let gen = generation
        let offset = results.count
        let q = currentQuery
        pagingInFlight = true
        updateHUD()
        if needsOneShotCLI(q) {
            launchCliSearch(binary: binary, query: q, gen: gen, all: false,
                            offset: offset, paging: true)
            return
        }
        engineClient.search(query: q, limit: pageSize, offset: offset, all: false) { [weak self] reply in
            guard let self = self, gen == self.generation else { return }
            switch reply {
            case .success(let out):
                self.pagingInFlight = false
                self.applyPagingResult(status: 0, out: out, err: "")
            case .failure(let code, let message):
                self.pagingInFlight = false
                self.applyPagingResult(status: code, out: "", err: message)
            case .unavailable:
                self.launchCliSearch(binary: binary, query: q, gen: gen, all: false,
                                     offset: offset, paging: true)
            }
        }
    }

    func applyPagingResult(status: Int32, out: String, err: String) {
        guard status == 0,
              let data = out.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let items = obj["results"] as? [[String: Any]] else {
            hudError = true
            updateHUD()
            return
        }
        let total = (obj["total"] as? NSNumber)?.intValue ?? currentTotal
        currentTotal = total
        let warnings = obj["warnings"] as? [String] ?? []
        hudError = !warnings.isEmpty
        let oldCount = results.count
        if !items.isEmpty {
            results.append(contentsOf: items)
            table.noteNumberOfRowsChanged()
            table.reloadData(forRowIndexes: IndexSet(integersIn: oldCount..<results.count),
                             columnIndexes: IndexSet(integer: 0))
            resultsContainer.syncTableWidth()
        }
        if results.count < total {
            countLabel.stringValue = "\(formatCount(results.count))/\(formatCount(total))"
            canExpandAll = total <= manualShowAllLimit
        } else {
            countLabel.stringValue = formatCount(results.count)
            canExpandAll = false
        }
        countLabel.setAccessibilityLabel("\(formatCount(total)) 项结果")
        hideEmptyState()
        updateHUD()
    }

    // MARK: 建立索引

    func quickBuildRoots() -> [String] {
        let fm = FileManager.default
        let home = NSHomeDirectory()
        var candidates = ["Desktop", "Documents", "Downloads", "Applications"].map {
            (home as NSString).appendingPathComponent($0)
        }
        candidates.append("/Applications")
        var seen = Set<String>()
        return candidates.filter { p in
            var isDir: ObjCBool = false
            return fm.fileExists(atPath: p, isDirectory: &isDir) && isDir.boolValue
                && seen.insert(p).inserted
        }
    }

    func externalBuildStarted() {
        watcherBuildInProgress = true
        hudError = false
        statsToken += 1
        statsRefreshInFlight = false
        updateHUD()
    }

    func externalBuildAborted() {
        if watcherBuildInProgress {
            watcherBuildInProgress = false
            updateHUD()
        }
    }

    func externalBuildFinished(ok: Bool, error: String) {
        watcherBuildInProgress = false
        refreshStatsSync(syncWatcher: true)
        if ok {
            reloadAfterBuild()
            flashFeedback(symbol: "checkmark.circle.fill", tint: .systemGreen)
        } else {
            hudError = true
            updateHUD()
            flashFeedback(symbol: "exclamationmark.triangle.fill", tint: .systemOrange)
            if !error.isEmpty {
                DiagnosticLog.write("auto refresh failed: \(error)")
                FileHandle.standardError.write(Data("clingx: 自动刷新索引失败：\(error)\n".utf8))
            }
        }
    }

    func startBuild(quickFirst: Bool = false, useSavedRoots: Bool = true) {
        guard buildProcess == nil else { return }
        guard let binary = resolveClingxBinary() else {
            hudError = true
            showErrorState()
            updateHUD()
            return
        }
        didAutoBuild = true
        statsToken += 1
        statsRefreshInFlight = false
        if stats == nil {
            stats = fetchIndexStats(binary: binary)
        }
        var buildArgs = ["index", "build"]
        var quickStage = false
        if quickFirst && stats?.exists != true {
            let roots = quickBuildRoots()
            if !roots.isEmpty {
                quickStage = true
                for root in roots {
                    buildArgs += ["--root", root]
                }
            }
        }
        if !quickStage && useSavedRoots, let roots = stats?.roots, !roots.isEmpty {
            for root in roots {
                buildArgs += ["--root", root]
            }
        }
        do {
            appDelegate?.willStartIndexBuild()
            buildProcess = try launchClingx(binary: binary, arguments: buildArgs) {
                [weak self] status, _, _ in
                DispatchQueue.main.async {
                    guard let self = self else { return }
                    self.buildProcess = nil
                    if quickStage {
                        if status == 0 {
                            self.refreshStatsSync(syncWatcher: false)
                            // 快速快照已可搜索：先展示真实结果，后台继续完成全盘索引。
                            self.reloadAfterBuild()
                        }
                        // 快速构建失败同样退回直接全盘构建；只有全盘构建也失败才进入错误态。
                        self.startBuild(quickFirst: false, useSavedRoots: false)
                        return
                    }
                    self.refreshStatsSync(syncWatcher: true)
                    appDelegate?.didFinishIndexBuild()
                    if status == 0 {
                        self.reloadAfterBuild()
                        self.flashFeedback(symbol: "checkmark.circle.fill", tint: .systemGreen)
                    } else {
                        self.hudError = true
                        self.updateHUD()
                        self.flashFeedback(symbol: "exclamationmark.triangle.fill", tint: .systemOrange)
                    }
                }
            }
            let trimmed = searchField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty && results.isEmpty {
                showHintState()
            }
            updateHUD()
        } catch {
            buildProcess = nil
            refreshStatsSync()
            appDelegate?.syncIndexWatcher()
            hudError = true
            showErrorState()
            updateHUD()
        }
    }

    // MARK: 选择与操作

    func control(_ control: NSControl, textView: NSTextView, doCommandBy commandSelector: Selector) -> Bool {
        switch commandSelector {
        case #selector(NSResponder.moveUp(_:)):
            moveSelection(-1)
            return true
        case #selector(NSResponder.moveDown(_:)):
            moveSelection(1)
            return true
        case #selector(NSResponder.insertNewline(_:)):
            openSelected()
            return true
        case #selector(NSResponder.cancelOperation(_:)):
            hidePanel()
            return true
        default:
            return false
        }
    }

    func moveSelection(_ delta: Int) {
        guard !results.isEmpty else { return }
        let count = results.count
        let current = table.selectedRow
        let next: Int
        if current < 0 {
            next = delta > 0 ? 0 : count - 1
        } else {
            next = max(0, min(count - 1, current + delta))
        }
        table.selectRowIndexes(IndexSet(integer: next), byExtendingSelection: false)
        table.scrollRowToVisible(next)
    }

    func selectedPaths() -> [String] {
        var paths: [String] = []
        for row in table.selectedRowIndexes where row < results.count {
            if let p = results[row]["path"] as? String {
                paths.append(p)
            }
        }
        return paths
    }

    @objc func openSelected() {
        let paths = selectedPaths()
        guard !paths.isEmpty else { return }
        for path in paths {
            NSWorkspace.shared.open(URL(fileURLWithPath: path))
        }
        hidePanel()
    }

    @objc func revealSelected() {
        let urls = selectedPaths().map { URL(fileURLWithPath: $0) }
        if !urls.isEmpty {
            NSWorkspace.shared.activateFileViewerSelecting(urls)
            flashFeedback(symbol: "folder.fill", tint: .controlAccentColor)
            announce("已在访达中显示")
        }
    }

    @objc func copySelected() {
        let paths = selectedPaths()
        guard !paths.isEmpty else { return }
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(paths.joined(separator: "\n"), forType: .string)
        flashFeedback(symbol: "checkmark.circle.fill", tint: .systemGreen)
        announce("已复制路径")
    }

    func copySelectedNames() {
        let names = selectedPaths().map { ($0 as NSString).lastPathComponent }
        guard !names.isEmpty else { return }
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(names.joined(separator: "\n"), forType: .string)
        flashFeedback(symbol: "checkmark.circle.fill", tint: .systemGreen)
        announce("已复制文件名")
    }

    func copySelectedParentPaths() {
        var seen = Set<String>()
        var parents: [String] = []
        for p in selectedPaths() {
            let parent = (p as NSString).deletingLastPathComponent
            if !parent.isEmpty && !seen.contains(parent) {
                seen.insert(parent)
                parents.append(parent)
            }
        }
        guard !parents.isEmpty else { return }
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(parents.joined(separator: "\n"), forType: .string)
        flashFeedback(symbol: "checkmark.circle.fill", tint: .systemGreen)
        announce("已复制所在文件夹路径")
    }

    @objc func openParentFolderSelected() {
        var seen = Set<String>()
        var opened = 0
        for p in selectedPaths() {
            let parent = (p as NSString).deletingLastPathComponent
            if !parent.isEmpty && !seen.contains(parent) {
                seen.insert(parent)
                NSWorkspace.shared.open(URL(fileURLWithPath: parent))
                opened += 1
            }
        }
        if opened > 0 { hidePanel() }
    }

    @objc func contextMenuNoop(_ sender: Any?) {}
    @objc func contextMenuOpen(_ sender: Any?) { openSelected() }
    @objc func contextMenuReveal(_ sender: Any?) { revealSelected() }
    @objc func contextMenuOpenParent(_ sender: Any?) { openParentFolderSelected() }
    @objc func contextMenuCopyPath(_ sender: Any?) { copySelected() }
    @objc func contextMenuCopyName(_ sender: Any?) { copySelectedNames() }
    @objc func contextMenuCopyParent(_ sender: Any?) { copySelectedParentPaths() }

    @objc func tableDoubleClicked(_ sender: Any?) {
        openSelected()
    }

    // MARK: NSTableViewDataSource / Delegate

    func numberOfRows(in tableView: NSTableView) -> Int {
        results.count
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard row < results.count else { return nil }
        let ident = NSUserInterfaceItemIdentifier("result-cell")
        let cell: ResultCellView
        if let reused = tableView.makeView(withIdentifier: ident, owner: nil) as? ResultCellView {
            cell = reused
        } else {
            cell = ResultCellView()
            cell.identifier = ident
        }
        cell.configure(item: results[row])
        maybeLoadMore(forRow: row)
        return cell
    }

    func tableView(_ tableView: NSTableView, rowViewForRow row: Int) -> NSTableRowView? {
        let ident = NSUserInterfaceItemIdentifier("result-row")
        if let reused = tableView.makeView(withIdentifier: ident, owner: nil) as? ResultRowView {
            return reused
        }
        let rowView = ResultRowView()
        rowView.identifier = ident
        return rowView
    }
}

// MARK: - App

var appDelegate: AppDelegate?

final class AppDelegate: NSObject, NSApplicationDelegate, NSMenuDelegate {
    var statusItem: NSStatusItem?
    var menu = NSMenu()
    var filters: [Filter] = []
    var configErrors: [String] = []
    var hotKeyRefs: [EventHotKeyRef] = []
    var eventHandlerRef: EventHandlerRef?
    let searchWC = SearchWindowController()
    let watcher = RustIndexWatcher()

    private var isAppBundle: Bool {
        Bundle.main.bundleURL.pathExtension.lowercased() == "app"
    }

    var autoRefreshEnabled: Bool {
        get {
            if UserDefaults.standard.object(forKey: "clingx.autoRefresh") == nil { return true }
            return UserDefaults.standard.bool(forKey: "clingx.autoRefresh")
        }
        set { UserDefaults.standard.set(newValue, forKey: "clingx.autoRefresh") }
    }

    func syncIndexWatcher() {
        guard autoRefreshEnabled, let st = searchWC.stats, st.exists,
              let binary = resolveClingxBinary() else {
            stopIndexWatcher()
            return
        }
        let roots = st.roots
        guard !roots.isEmpty else {
            stopIndexWatcher()
            return
        }
        let db = st.db
        let key = db + "\u{1e}" + roots.joined(separator: "\u{1e}")
        if watcher.matches(key: key) { return }
        var args = ["watch", "--db", db, "--debounce", "5"]
        for root in roots { args += ["--root", root] }
        watcher.start(binary: binary, arguments: args, key: key,
                      onBuildStart: { [weak self] in
                          self?.searchWC.externalBuildStarted()
                      },
                      onBuildDone: { [weak self] ok, err in
                          self?.searchWC.externalBuildFinished(ok: ok, error: err)
                      },
                      onExit: { [weak self] in
                          DiagnosticLog.write("watcher exited")
                          FileHandle.standardError.write(Data("clingx: 索引监听进程已退出\n".utf8))
                          self?.searchWC.externalBuildAborted()
                      })
    }

    func stopIndexWatcher() {
        watcher.stop()
        searchWC.externalBuildAborted()
    }

    func willStartIndexBuild() {
        watcher.stop()
        searchWC.externalBuildAborted()
    }

    func didFinishIndexBuild() {
        syncIndexWatcher()
    }

    func ensureDefaultConfig() {
        let url = configURL()
        let fm = FileManager.default
        guard !fm.fileExists(atPath: url.path),
              let bundled = Bundle.main.url(forResource: "filters", withExtension: "json"),
              let data = try? Data(contentsOf: bundled) else { return }
        try? fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? data.write(to: url, options: .atomic)
    }

    func formatHotkey(_ raw: String) -> String {
        let parts = raw.lowercased().split(separator: "+")
            .map { $0.trimmingCharacters(in: .whitespaces) }
        var out = ""
        var key = ""
        for part in parts {
            switch part {
            case "cmd", "command", "⌘": out += "⌘"
            case "opt", "option", "alt", "⌥": out += "⌥"
            case "ctrl", "control", "⌃": out += "⌃"
            case "shift", "⇧": out += "⇧"
            case "space": key = "Space"
            case "return", "enter": key = "↩"
            case "escape", "esc": key = "Esc"
            case "tab": key = "⇥"
            default: key = part.uppercased()
            }
        }
        return out + key
    }

    func primaryInputHotkeyLabel() -> String {
        if let f = filters.first(where: { $0.input && !$0.hotkey.isEmpty }) {
            let label = formatHotkey(f.hotkey)
            if !label.isEmpty { return label }
        }
        return "⌥Space"
    }

    /// 首次启动的一次性引导；主搜索面板仍保持零文字约束。
    func showOnboardingIfNeeded() {
        let args = CommandLine.arguments
        if args.contains("--no-onboarding") { return }
        let force = args.contains("--onboarding")
            || ProcessInfo.processInfo.environment["CLINGX_ONBOARDING"] == "1"
        if !force {
            guard isAppBundle else { return }
            if UserDefaults.standard.bool(forKey: "clingx.onboardingSeen") { return }
        }
        guard searchWC.panel.isVisible else {
            // 面板尚未显示时不启用自动构建、也不标记已看过引导；等下一次启动或面板显示再引导。
            return
        }
        let hotkey = primaryInputHotkeyLabel()
        let alert = NSAlert()
        alert.alertStyle = .informational
        alert.messageText = "欢迎使用 clingx"
        alert.informativeText = """
        在搜索框输入文件名、扩展名或路径片段，结果会立即出现。

        • ↑ / ↓ 选择结果，回车打开
        • ⌘R 在访达中显示，⌘C 复制路径
        • \(hotkey) 随时呼出，Esc 收起
        • 首次启动会请求访问桌面、文稿、下载文件夹；全盘搜索需在「系统设置 → 隐私与安全性 → 完全磁盘访问权限」中允许 clingx
        • 菜单栏的放大镜图标可重建索引、开启自动刷新和登录时启动
        """
        alert.addButton(withTitle: "开始使用")
        alert.addButton(withTitle: "打开系统设置")
        let finish: () -> Void = { [weak self] in
            if !force {
                UserDefaults.standard.set(true, forKey: "clingx.onboardingSeen")
            }
            self?.searchWC.panel.makeFirstResponder(self?.searchWC.searchField)
            self?.enableAutoBuildAfterOnboarding()
        }
        alert.beginSheetModal(for: searchWC.panel) { [weak self] response in
            finish()
            if response == .alertSecondButtonReturn {
                self?.openFullDiskAccessSettings()
            }
        }
    }

    func enableAutoBuildAfterOnboarding() {
        guard isAppBundle else { return }
        if !searchWC.autoBuildIfMissing {
            searchWC.autoBuildIfMissing = true
            searchWC.refreshStatsAsync()
        }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        appDelegate = self
        DiagnosticLog.write("launch version=\(appVersionString())")
        NSApp.setActivationPolicy(.accessory)
        let argsAtLaunch = CommandLine.arguments
        let forceOnboardingAtLaunch = !argsAtLaunch.contains("--no-onboarding")
            && (argsAtLaunch.contains("--onboarding")
                || ProcessInfo.processInfo.environment["CLINGX_ONBOARDING"] == "1")
        let onboardingWillShow = isAppBundle
            && !argsAtLaunch.contains("--no-onboarding")
            && (forceOnboardingAtLaunch
                || !UserDefaults.standard.bool(forKey: "clingx.onboardingSeen"))
        if isAppBundle && !onboardingWillShow {
            searchWC.autoBuildIfMissing = true
        }
        ensureDefaultConfig()
        installHotKeyHandler()

        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        if let button = item.button {
            if let image = NSImage(systemSymbolName: "magnifyingglass.circle", accessibilityDescription: "clingx") {
                image.isTemplate = true
                button.image = image
            } else {
                button.title = "cx"
            }
            button.setAccessibilityLabel("clingx")
        }
        statusItem = item
        menu.delegate = self
        item.menu = menu
        reloadConfig()
        searchWC.refreshStatsAsync()

        let args = CommandLine.arguments
        let forceOnboarding = !args.contains("--no-onboarding")
            && (args.contains("--onboarding")
                || ProcessInfo.processInfo.environment["CLINGX_ONBOARDING"] == "1")
        if let idx = args.firstIndex(of: "--query"), idx + 1 < args.count {
            let query = args[idx + 1]
            DispatchQueue.main.async { [weak self] in
                self?.searchWC.show(initialQuery: query)
            }
        } else if args.contains("--show") || isAppBundle || forceOnboarding {
            DispatchQueue.main.async { [weak self] in
                self?.searchWC.show(initialQuery: "")
            }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [weak self] in
            self?.searchWC.prewarm()
        }
        let wantsOnboarding = isAppBundle || forceOnboarding
        if wantsOnboarding {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.45) { [weak self] in
                self?.showOnboardingIfNeeded()
            }
        }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag {
            let current = searchWC.searchField.stringValue
            let trimmed = current.trimmingCharacters(in: .whitespacesAndNewlines)
            searchWC.show(initialQuery: trimmed.isEmpty ? "" : current)
        }
        return true
    }

    func applicationWillTerminate(_ notification: Notification) {
        DiagnosticLog.write("terminate")
        watcher.stop()
        searchWC.shutdown()
    }

    func installHotKeyHandler() {
        var eventType = EventTypeSpec(eventClass: OSType(kEventClassKeyboard),
                                      eventKind: UInt32(kEventHotKeyPressed))
        let status = InstallEventHandler(GetApplicationEventTarget(), { (_, event, _) -> OSStatus in
            guard let event = event else { return OSStatus(eventNotHandledErr) }
            var hkID = EventHotKeyID()
            let err = GetEventParameter(event, EventParamName(kEventParamDirectObject),
                                        EventParamType(typeEventHotKeyID), nil,
                                        MemoryLayout<EventHotKeyID>.size, nil, &hkID)
            if err != noErr { return err }
            let index = Int(hkID.id) - 1
            DispatchQueue.main.async {
                appDelegate?.triggerFilter(at: index)
            }
            return noErr
        }, 1, &eventType, nil, &eventHandlerRef)
        if status != noErr {
            DiagnosticLog.write("hotkey handler install failed status=\(status)")
            FileHandle.standardError.write(Data("安装热键事件处理器失败：\(status)\n".utf8))
        }
    }

    // MARK: 配置

    func reloadConfig() {
        for ref in hotKeyRefs {
            UnregisterEventHotKey(ref)
        }
        hotKeyRefs.removeAll()
        let res = loadConfig(url: configURL())
        filters = res.filters
        configErrors = res.errors
        for (i, f) in filters.enumerated() where !f.hotkey.isEmpty {
            var ref: EventHotKeyRef?
            let hkID = EventHotKeyID(signature: hotKeySignature, id: UInt32(i + 1))
            let status = RegisterEventHotKey(f.keyCode, f.modifiers, hkID,
                                             GetApplicationEventTarget(), 0, &ref)
            if status == noErr, let ref = ref {
                hotKeyRefs.append(ref)
            } else {
                configErrors.append("快捷键 \(f.hotkey)（\(f.name)）注册失败，可能已被占用")
                DiagnosticLog.write("hotkey register failed hotkey=\(f.hotkey) status=\(status)")
                FileHandle.standardError.write(Data("快捷键 \(f.hotkey)（\(f.name)）注册失败：OSStatus \(status)\n".utf8))
            }
        }
        rebuildMenu(configExists: res.exists)
    }

    func rebuildMenu(configExists: Bool) {
        menu.removeAllItems()
        if !configExists {
            let item = NSMenuItem(title: "未找到筛选配置", action: nil, keyEquivalent: "")
            item.isEnabled = false
            menu.addItem(item)
        } else if filters.isEmpty {
            let item = NSMenuItem(title: "配置里还没有筛选", action: nil, keyEquivalent: "")
            item.isEnabled = false
            menu.addItem(item)
        }
        for (i, f) in filters.enumerated() {
            let suffix = f.hotkey.isEmpty ? "" : "  [\(f.hotkey)]"
            let title = f.input ? "\(f.name)…\(suffix)" : "\(f.name)\(suffix)"
            let item = NSMenuItem(title: title, action: #selector(menuFilterClicked(_:)), keyEquivalent: "")
            item.target = self
            item.tag = i
            menu.addItem(item)
        }
        for err in configErrors {
            let item = NSMenuItem(title: "⚠︎ \(err)", action: nil, keyEquivalent: "")
            item.isEnabled = false
            menu.addItem(item)
        }
        menu.addItem(.separator())
        let quickItem = NSMenuItem(title: "快速搜索…", action: #selector(quickSearchClicked(_:)), keyEquivalent: "")
        quickItem.target = self
        menu.addItem(quickItem)
        let rebuildItem = NSMenuItem(title: "重建索引…", action: #selector(rebuildIndexClicked(_:)), keyEquivalent: "")
        rebuildItem.target = self
        menu.addItem(rebuildItem)
        let editItem = NSMenuItem(title: "编辑筛选配置…", action: #selector(openConfigFile(_:)), keyEquivalent: "")
        editItem.target = self
        menu.addItem(editItem)
        let reloadItem = NSMenuItem(title: "重新加载配置", action: #selector(reloadClicked(_:)), keyEquivalent: "")
        reloadItem.target = self
        menu.addItem(reloadItem)
        if isAppBundle {
            let loginItem = NSMenuItem(title: "登录时启动", action: #selector(toggleLoginItem(_:)), keyEquivalent: "")
            loginItem.target = self
            loginItem.tag = 902
            menu.addItem(loginItem)
        }
        let autoItem = NSMenuItem(title: "索引变化时自动刷新", action: #selector(toggleAutoRefresh(_:)), keyEquivalent: "")
        autoItem.target = self
        autoItem.tag = 903
        menu.addItem(autoItem)
        let fdaItem = NSMenuItem(title: "完全磁盘访问权限…", action: #selector(openFullDiskAccessItem(_:)), keyEquivalent: "")
        fdaItem.target = self
        menu.addItem(fdaItem)
        menu.addItem(.separator())
        let infoItem = NSMenuItem(title: "索引：…", action: nil, keyEquivalent: "")
        infoItem.isEnabled = false
        infoItem.tag = 900
        menu.addItem(infoItem)
        updateIndexMenuItem()
        updateLoginItemMenuItem()
        updateAutoRefreshMenuItem()
        let logItem = NSMenuItem(title: "打开诊断日志", action: #selector(openDiagnosticLog(_:)), keyEquivalent: "")
        logItem.target = self
        menu.addItem(logItem)
        menu.addItem(.separator())
        let quitItem = NSMenuItem(title: "退出 clingx 热键", action: #selector(quitClicked(_:)), keyEquivalent: "q")
        quitItem.target = self
        menu.addItem(quitItem)
    }

    func updateIndexMenuItem() {
        guard let item = menu.item(withTag: 900) else { return }
        guard resolveClingxBinary() != nil else {
            item.title = "索引：未找到 clingx"
            return
        }
        if let st = searchWC.stats {
            if st.exists {
                item.title = "索引：\(formatCount(st.files)) 个文件 · \(relativeAge(st.builtAt))"
            } else {
                item.title = "索引：尚未建立"
            }
        } else {
            item.title = "索引：…"
        }
    }

    func updateLoginItemMenuItem() {
        guard let item = menu.item(withTag: 902) else { return }
        switch SMAppService.mainApp.status {
        case .enabled:
            item.state = .on
        case .requiresApproval:
            item.state = .mixed
        default:
            item.state = .off
        }
    }

    func updateAutoRefreshMenuItem() {
        guard let item = menu.item(withTag: 903) else { return }
        item.state = autoRefreshEnabled ? .on : .off
    }

    func menuWillOpen(_ menu: NSMenu) {
        if searchWC.stats == nil {
            searchWC.refreshStatsSync()
        }
        updateIndexMenuItem()
        updateLoginItemMenuItem()
        updateAutoRefreshMenuItem()
        searchWC.refreshStatsAsync()
    }

    @objc func menuFilterClicked(_ sender: NSMenuItem) {
        triggerFilter(at: sender.tag)
    }

    @objc func quickSearchClicked(_ sender: Any?) {
        searchWC.show(initialQuery: "")
    }

    @objc func rebuildIndexClicked(_ sender: Any?) {
        searchWC.show(initialQuery: "", thenBuild: true)
    }

    @objc func reloadClicked(_ sender: Any?) {
        reloadConfig()
    }

    @objc func toggleLoginItem(_ sender: Any?) {
        let service = SMAppService.mainApp
        do {
            switch service.status {
            case .enabled:
                try service.unregister()
            case .requiresApproval:
                SMAppService.openSystemSettingsLoginItems()
            default:
                try service.register()
            }
        } catch {
            DiagnosticLog.write("login item failed: \(error.localizedDescription)")
            FileHandle.standardError.write(Data("clingx: 登录项设置失败：\(error.localizedDescription)\n".utf8))
        }
        if service.status == .requiresApproval {
            SMAppService.openSystemSettingsLoginItems()
        }
        updateLoginItemMenuItem()
    }

    @objc func toggleAutoRefresh(_ sender: Any?) {
        autoRefreshEnabled.toggle()
        updateAutoRefreshMenuItem()
        if autoRefreshEnabled {
            syncIndexWatcher()
        } else {
            stopIndexWatcher()
        }
    }

    @objc func openFullDiskAccessItem(_ sender: Any?) {
        openFullDiskAccessSettings()
    }

    func openFullDiskAccessSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFilesAccess") {
            NSWorkspace.shared.open(url)
        }
    }

    @objc func openDiagnosticLog(_ sender: Any?) {
        let url = diagnosticLogURL()
        if !FileManager.default.fileExists(atPath: url.path) {
            DiagnosticLog.write("打开诊断日志：文件尚未创建")
        }
        NSWorkspace.shared.open(url)
    }

    @objc func quitClicked(_ sender: Any?) {
        NSApp.terminate(nil)
    }

    @objc func openConfigFile(_ sender: Any?) {
        let url = configURL()
        if !FileManager.default.fileExists(atPath: url.path) {
            try? FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? Data("[]\n".utf8).write(to: url)
        }
        NSWorkspace.shared.open(url)
    }

    func triggerFilter(at index: Int) {
        guard index >= 0, index < filters.count else { return }
        let f = filters[index]
        if f.input {
            searchWC.show(initialQuery: "")
        } else {
            searchWC.show(initialQuery: f.query)
        }
    }
}

// MARK: - 入口

let cliArgs = CommandLine.arguments
if cliArgs.contains("--help") || cliArgs.contains("-h") {
    print("""
    clingx-helper —— 菜单栏常驻的快捷筛选热键

    用法：clingx-helper [--config 路径] [--check-config]

    配置：~/.config/clingx/filters.json（或 CLINGX_CONFIG 环境变量）
      [{"name": "快速搜索", "hotkey": "option+space", "input": true},
       {"name": "最近下载", "hotkey": "option+1", "query": "in:downloads"}]

    input: true 的条目打开可编辑的搜索面板；其它条目打开面板并预填 query。
    面板：输入即搜，↑/↓ 选择，回车打开，⌘R 在访达中显示，⌘C 复制路径，Esc 关闭。

    --check-config  只校验配置并打印结果，不启动界面
    --self-test     运行内置纯函数自检（CI 使用）
    --ui-self-test  运行进程内 UI 交互自检（合成按键事件，自动恢复剪贴板）
    --show          启动后直接打开搜索面板（可用 --query "关键字" 预填）
    """)
    exit(0)
}
if cliArgs.contains("--check-config") {
    exit(runCheckConfig())
}
if cliArgs.contains("--self-test") {
    exit(runSelfTests())
}
if cliArgs.contains("--ui-self-test") {
    exit(runUISelfTests())
}

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.run()

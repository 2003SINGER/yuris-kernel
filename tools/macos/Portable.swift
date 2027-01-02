import AppKit
import Darwin

func fail(_ message: String) -> Never {
    fputs(message + "\n", stderr)
    let app = NSApplication.shared
    app.setActivationPolicy(.regular)
    app.activate(ignoringOtherApps: true)
    let alert = NSAlert()
    alert.messageText = Bundle.main.object(forInfoDictionaryKey:"CFBundleName") as? String ?? "启动失败"
    alert.informativeText = message
    alert.runModal()
    exit(1)
}

let fm = FileManager.default
let app = Bundle.main.bundleURL
let root = app.deletingLastPathComponent()
let game = root.appendingPathComponent("Game", isDirectory:true)
let save = root.appendingPathComponent("Save", isDirectory:true)
let kr = Bundle.main.object(forInfoDictionaryKey:"PortableEngine") as? String == "krkr"
let binary = app.appendingPathComponent("Contents/MacOS/" + (kr ? "krkrsdl2" : "yu-cli"))
let project = kr ? game.appendingPathComponent("data.xp3") : game
guard fm.fileExists(atPath:project.path) && fm.isExecutableFile(atPath:binary.path) else {
    fail("找不到游戏或运行时，请将应用和 Game、Save 两个文件夹一起移动。")
}
do {
    try fm.createDirectory(at:save,withIntermediateDirectories:true)
    guard fm.isWritableFile(atPath:save.path) else { fail("无法写入 " + save.path) }
    let logBase = root.deletingLastPathComponent().appendingPathComponent("Data",isDirectory:true)
    let logs = (fm.fileExists(atPath:logBase.path) && fm.isWritableFile(atPath:logBase.path)
        ? logBase.appendingPathComponent("portable/logs")
        : fm.homeDirectoryForCurrentUser.appendingPathComponent("Library/Logs/PortableGames"))
        .appendingPathComponent(Bundle.main.bundleIdentifier!)
    try fm.createDirectory(at:logs,withIntermediateDirectories:true)
    var args = kr ? [project.path, "-datapath=" + save.path + "/", "-debugwin=no", "-deffont=Hiragino Sans"] :
        ["run",game.path,"--mode","desktop","--backend","wgpu","--wgpu-backend","metal",
         "--font","Hiragino Sans","--save-root",save.path,"--log-file",logs.appendingPathComponent("player.jsonl").path]
    if !kr {
        let patches = root.appendingPathComponent("Patches")
        let base = patches.resolvingSymlinksInPath().path + "/"
        var codec: String?
        var closeLabel: String?
        for layer in ["common", "macos"] {
            let folder = patches.appendingPathComponent(layer)
            let files = folder.appendingPathComponent("files")
            let marker = folder.appendingPathComponent("encoding.txt")
            let closeMarker = folder.appendingPathComponent("window-close.txt")
            for item in [files, marker, closeMarker] where fm.fileExists(atPath: item.path) {
                guard item.resolvingSymlinksInPath().path.hasPrefix(base) else {
                    fail("补丁路径越界 " + item.path)
                }
            }
            if fm.fileExists(atPath: marker.path) {
                codec = try String(contentsOf: marker, encoding: .utf8)
                    .trimmingCharacters(in: .whitespacesAndNewlines)
            }
            if fm.fileExists(atPath: closeMarker.path) {
                closeLabel = try String(contentsOf: closeMarker, encoding: .utf8)
                    .trimmingCharacters(in: .whitespacesAndNewlines)
            }
            if fm.fileExists(atPath: files.path) {
                args += ["--patch-dir", files.path]
            } else if fm.fileExists(atPath: marker.path) {
                fail("找不到补丁目录 " + files.path)
            }
        }
        if let codec = codec {
            guard !codec.isEmpty && !codec.hasPrefix("-") else { fail("补丁编码无效") }
            args += ["--patch", codec]
            let lowered = codec.lowercased()
            if ["gbk", "cp936", "gb2312"].contains(lowered) {
                args[args.firstIndex(of: "--font")! + 1] = "PingFang SC"
                args.append("--font-lock")
            } else if ["big5", "cp950", "big-5"].contains(lowered) {
                // 繁中游戏脚本:苹方繁体优先,缺字仍走逐字形回退。
                args[args.firstIndex(of: "--font")! + 1] = "PingFang TC"
                args.append("--font-lock")
            }
        }
        if let closeLabel = closeLabel {
            guard !closeLabel.isEmpty && !closeLabel.hasPrefix("-"),
                  !closeLabel.contains("\n"), !closeLabel.contains("\r") else {
                fail("窗口关闭确认标签无效")
            }
            args += ["--close-label", closeLabel]
        }
    }
    if CommandLine.arguments.dropFirst().first == "--check-paths" {
        print(binary.path, args)
        exit(0)
    }
    if !kr && CommandLine.arguments.dropFirst().first == "--smoke" {
        args += ["--frames","420","--no-sound","--frame-stats",logs.appendingPathComponent("frames.csv").path,
                 "--shot",logs.appendingPathComponent("last.png").path]
    }
    setenv("PATH","/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin",1)
    guard fm.changeCurrentDirectoryPath(kr ? game.path : logs.path) else {fail("无法打开工作目录")}
    let argv = ([binary.path]+args).map { strdup($0) } + [nil]
    execv(binary.path,argv)
    fail(String(cString:strerror(errno)))
} catch {fail(error.localizedDescription)}

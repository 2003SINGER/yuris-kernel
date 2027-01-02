import AppKit
import Darwin

let usageText = """
用法: Launcher [选项]

选项(顺序任意):
  --diagnostic        诊断模式:使用 <root>/Save-test、隐藏窗口、不激活前台
  --smoke             诊断冒烟:隐含 --diagnostic,运行 420 帧,日志/截图写入 logs
  --check-paths       只打印最终 argv 并退出 0,不创建任何目录
  --help, -h          打印本帮助并退出 0
  (自动忽略 macOS 的 -psn_* 参数)

未知旗标或多余位置参数:错误与用法输出到 stderr,退出码 2,不弹窗、不启动引擎。
诊断/冒烟(仅 YU-RIS 运行时):基础 --save-root 与 --test-save-dir 都指向
<root>/Save-test;普通模式(无 --diagnostic/--smoke)使用 <root>/Save。
"""

func fail(_ message: String, quiet: Bool = false) -> Never {
    fputs(message + "\n", stderr)
    if quiet {
        // 诊断/check-paths 只走 stderr,绝不 NSAlert/激活前台。
        exit(1)
    }
    let app = NSApplication.shared
    app.setActivationPolicy(.regular)
    app.activate(ignoringOtherApps: true)
    let alert = NSAlert()
    alert.messageText = Bundle.main.object(forInfoDictionaryKey:"CFBundleName") as? String ?? "启动失败"
    alert.informativeText = message
    alert.runModal()
    exit(1)
}

// 纯参数解析必须最先完成:未知参数不得创建目录、弹窗或启动引擎。
let rawArgs = Array(CommandLine.arguments.dropFirst()).filter { !$0.hasPrefix("-psn_") }
var wantDiagnostic = false
var wantSmoke = false
var wantCheckPaths = false
var wantHelp = false
for arg in rawArgs {
    switch arg {
    case "--diagnostic":
        wantDiagnostic = true
    case "--smoke":
        wantSmoke = true
        wantDiagnostic = true
    case "--check-paths":
        wantCheckPaths = true
    case "--help", "-h":
        wantHelp = true
    default:
        fputs("错误: 未知参数或多余位置参数: \(arg)\n", stderr)
        fputs(usageText, stderr)
        exit(2)
    }
}
if wantHelp {
    print(usageText)
    exit(0)
}
let quiet = wantDiagnostic || wantCheckPaths

let fm = FileManager.default
let app = Bundle.main.bundleURL
let root = app.deletingLastPathComponent()
let game = root.appendingPathComponent("Game", isDirectory:true)
let saveNormal = root.appendingPathComponent("Save", isDirectory:true)
let saveTest = root.appendingPathComponent("Save-test", isDirectory:true)
let kr = Bundle.main.object(forInfoDictionaryKey:"PortableEngine") as? String == "krkr"
let binary = app.appendingPathComponent("Contents/MacOS/" + (kr ? "krkrsdl2" : "yu-cli"))
let project = kr ? game.appendingPathComponent("data.xp3") : game
guard fm.fileExists(atPath:project.path) && fm.isExecutableFile(atPath:binary.path) else {
    fail("找不到游戏或运行时，请将应用和 Game、Save 两个文件夹一起移动。", quiet: quiet)
}
if kr && wantDiagnostic {
    fail("KiriKiri 运行时不支持 --diagnostic/--smoke；请使用 YU-RIS 便携启动器。", quiet: true)
}
do {
    // 日志路径只做计算;check-paths 不创建任何目录。
    let logBase = root.deletingLastPathComponent().appendingPathComponent("Data",isDirectory:true)
    let logs = (fm.fileExists(atPath:logBase.path) && fm.isWritableFile(atPath:logBase.path)
        ? logBase.appendingPathComponent("portable/logs")
        : fm.homeDirectoryForCurrentUser.appendingPathComponent("Library/Logs/PortableGames"))
        .appendingPathComponent(Bundle.main.bundleIdentifier!)
    // 诊断/冒烟时基础 --save-root 也直接指向 Save-test:最终 argv 中绝不出现
    // 普通 <root>/Save,即使引擎的覆盖逻辑出 bug 也碰不到用户存档。
    let saveRoot = wantDiagnostic ? saveTest : saveNormal
    var args = kr ? [project.path, "-datapath=" + saveNormal.path + "/", "-debugwin=no", "-deffont=Hiragino Sans"] :
        ["run",game.path,"--mode","desktop","--backend","wgpu","--wgpu-backend","metal",
         "--font","Hiragino Sans","--save-root",saveRoot.path,"--log-file",logs.appendingPathComponent("player.jsonl").path]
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
                    fail("补丁路径越界 " + item.path, quiet: quiet)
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
                fail("找不到补丁目录 " + files.path, quiet: quiet)
            }
        }
        if let codec = codec {
            guard !codec.isEmpty && !codec.hasPrefix("-") else { fail("补丁编码无效", quiet: quiet) }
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
                fail("窗口关闭确认标签无效", quiet: quiet)
            }
            args += ["--close-label", closeLabel]
        }
        if wantDiagnostic {
            args += ["--diagnostic", "--test-save-dir", saveTest.path]
        }
        if wantSmoke {
            args += ["--frames","420","--no-sound","--frame-stats",logs.appendingPathComponent("frames.csv").path,
                     "--shot",logs.appendingPathComponent("last.png").path]
        }
    }
    if wantCheckPaths {
        print(binary.path, args)
        exit(0)
    }
    // 只有真正要启动时才创建目录。诊断/冒烟只创建/检查 Save-test,普通 Save
    // 不参与(甚至不检查)；正常模式维持原来的 Save 行为。
    if kr {
        try fm.createDirectory(at:saveNormal,withIntermediateDirectories:true)
        guard fm.isWritableFile(atPath:saveNormal.path) else { fail("无法写入 " + saveNormal.path, quiet: quiet) }
    } else {
        try fm.createDirectory(at:saveRoot,withIntermediateDirectories:true)
        guard fm.isWritableFile(atPath:saveRoot.path) else { fail("无法写入 " + saveRoot.path, quiet: quiet) }
    }
    try fm.createDirectory(at:logs,withIntermediateDirectories:true)
    setenv("PATH","/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin",1)
    guard fm.changeCurrentDirectoryPath(kr ? game.path : logs.path) else {fail("无法打开工作目录", quiet: quiet)}
    let argv = ([binary.path]+args).map { strdup($0) } + [nil]
    execv(binary.path,argv)
    fail(String(cString:strerror(errno)), quiet: quiet)
} catch {fail(error.localizedDescription, quiet: quiet)}

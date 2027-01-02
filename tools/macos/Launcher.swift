import AppKit
import CryptoKit

func chooseProject() -> URL? {
    let app = NSApplication.shared
    app.setActivationPolicy(.regular)
    app.activate(ignoringOtherApps: true)
    let panel = NSOpenPanel()
    panel.canChooseDirectories = true
    panel.canChooseFiles = false
    panel.prompt = "启动"
    panel.message = "选择 YU-RIS 游戏根目录（包含 data 文件夹或资源包）"
    return panel.runModal() == .OK ? panel.url : nil
}

// Optional local game bundle. Keep saves outside the signed app, even after a move.
let bundledGame = Bundle.main.url(forResource: "Game", withExtension: nil, subdirectory: nil)

func run(_ project: URL) throws {
    let game = project.resolvingSymlinksInPath().standardizedFileURL
    let support = try FileManager.default.url(for: .applicationSupportDirectory,
        in: .userDomainMask, appropriateFor: nil, create: true)
    let key = SHA256.hash(data: Data(game.path.utf8)).prefix(8)
        .map { String(format: "%02x", $0) }.joined()
    let saveID = game == bundledGame?.resolvingSymlinksInPath().standardizedFileURL
        ? Bundle.main.bundleIdentifier : nil
    let folder = saveID ?? "\(game.lastPathComponent)-\(key)"
    let home = support.appendingPathComponent("YU-RIS/\(folder)")
    try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true)
    let player = Process()
    player.executableURL = Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/yu-cli")
    player.currentDirectoryURL = home
    player.environment = ProcessInfo.processInfo.environment.merging([
        "PATH": "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin"
    ]) { _, new in new }
    player.arguments = ["run", game.path, "--mode", "desktop", "--backend", "wgpu",
        "--wgpu-backend", "metal", "--font", "Hiragino Sans",
        "--save-root", home.appendingPathComponent("save").path,
        "--log-file", home.appendingPathComponent("player.jsonl").path]
    NSApp?.hide(nil)
    try player.run()
    player.waitUntilExit()
    if player.terminationStatus != 0 {
        throw NSError(domain: "YU-RIS", code: Int(player.terminationStatus),
            userInfo: [NSLocalizedDescriptionKey: "游戏运行失败（\(player.terminationStatus)）。请检查游戏目录和日志。\n\(home.path)/player.jsonl"])
    }
}

let args = CommandLine.arguments
// Strict CLI: no argument (Finder double-click) or one absolute project path.
// Ignore Finder's -psn_*; reject unknown flags/extra positionals before any
// AppKit panel or child process (stderr + exit 2, no NSAlert).
let rawArgs = Array(args.dropFirst()).filter { !$0.hasPrefix("-psn_") }
var directProject: URL?
if rawArgs.isEmpty {
    directProject = nil
} else if rawArgs.count == 1 && rawArgs[0].hasPrefix("/") {
    directProject = URL(fileURLWithPath: rawArgs[0])
} else {
    fputs("错误: 未知参数或多余位置参数\n用法: YU-RIS [项目绝对路径]\n", stderr)
    exit(2)
}
let direct = directProject != nil
if let project = directProject ?? (bundledGame ?? chooseProject()) {
    do {
        try run(project)
    } catch {
        if direct { fputs("\(error.localizedDescription)\n", stderr) }
        else {
            _ = NSApplication.shared
            NSApp.unhide(nil)
            NSApp.activate(ignoringOtherApps: true)
            NSAlert(error: error).runModal()
        }
        exit(1)
    }
}

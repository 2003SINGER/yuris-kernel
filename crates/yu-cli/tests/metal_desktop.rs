//! Real macOS window and Metal surface, using only synthetic game data.
#![cfg(all(target_os = "macos", feature = "desktop"))]

#[path = "../../yu-rt/tests/support/mod.rs"]
mod support;

use std::{fs, path::Path, process::Command};
use support::{ex, GroupSpec, ProjectBuilder};
use yu_vfs::{DataSource, EntryKind, LookupKey, MemSource};

fn materialize(src: &MemSource, dir: &Path) {
    fn walk(src: &MemSource, key: &LookupKey, dir: &Path) {
        for entry in src.list(key).expect("list") {
            let mut raw = key.as_bytes().to_vec();
            if !raw.is_empty() {
                raw.push(b'/');
            }
            raw.extend_from_slice(&entry.name);
            let child_key = LookupKey::new(&raw, src.codec()).expect("child key");
            let child = dir.join(String::from_utf8_lossy(&entry.name).as_ref());
            match entry.kind {
                EntryKind::Dir => {
                    std::fs::create_dir_all(&child).expect("mkdir");
                    walk(src, &child_key, &child);
                }
                EntryKind::File => {
                    std::fs::write(&child, src.open(&child_key).expect("read")).expect("write");
                }
            }
        }
    }
    std::fs::create_dir_all(dir).expect("root");
    walk(src, &LookupKey::root(), dir);
}

#[test]
#[ignore = "requires a logged-in macOS desktop with Metal"]
fn metal_window_presents_and_captures() {
    const OP_WAIT: u8 = 102;
    const OP_END: u8 = 14;
    let mut builder = ProjectBuilder::new();
    builder.labels = vec![("SYSTEM_START", 0, 0, 0)];
    builder.entry(0, 0);
    builder.scripts = vec![vec![
        GroupSpec::new(OP_WAIT).window(0, ex::i32_(120)),
        GroupSpec::new(OP_END),
    ]];
    let root = std::env::temp_dir().join(format!("yu-metal-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    materialize(&builder.build(), &root.join("data"));
    let output = Command::new(env!("CARGO_BIN_EXE_yu-cli"))
        .current_dir(&root)
        .args([
            "run",
            ".",
            "--mode",
            "desktop",
            "--entry",
            "SYSTEM_START",
            "--backend",
            "wgpu",
            "--wgpu-backend",
            "metal",
            "--frames",
            "8",
            "--no-sound",
            "--save-root",
            "save",
            "--log-file",
            "desktop.jsonl",
            "--shot",
            "frame.png",
            "--frame-stats",
            "frames.csv",
        ])
        .output()
        .unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    eprintln!("{log}");
    assert!(output.status.success(), "{}", output.status);
    // Offscreen rendering can produce both a screenshot and CSV without presenting.
    let presents = log
        .lines()
        .find_map(|line| line.split_once(" presents=")?.1.trim().parse::<u64>().ok())
        .expect("missing desktop presentation count");
    assert!(presents > 0, "no frames reached the window");
    let png = fs::read(root.join("frame.png")).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let stats = fs::read_to_string(root.join("frames.csv")).unwrap();
    assert_eq!(stats.lines().skip(1).count(), 8);
    fs::remove_dir_all(root).unwrap();
}

mod support;

use support::*;
use yu_gfx::GfxState;
use yu_rt::event::VmEvent;

fn layer(id: &str, file: &str) -> VmEvent {
    let t = table();
    call(
        1,
        "CG",
        vec![arg(&t, "CG", "ID", s(id)), arg(&t, "CG", "FILE", s(file))],
    )
}

fn hidden_layer(id: &str, file: &str) -> VmEvent {
    let t = table();
    call(
        1,
        "CG",
        vec![
            arg(&t, "CG", "ID", s(id)),
            arg(&t, "CG", "FILE", s(file)),
            arg(&t, "CG", "E", i(0)),
        ],
    )
}

fn visible_layer(id: &str, file: &str) -> VmEvent {
    let t = table();
    call(
        1,
        "CG",
        vec![
            arg(&t, "CG", "ID", s(id)),
            arg(&t, "CG", "FILE", s(file)),
            arg(&t, "CG", "E", i(1)),
        ],
    )
}

fn copy2(source: &str, dest: &str) -> VmEvent {
    let t = table();
    call(
        1,
        "CGACT",
        vec![
            arg(&t, "CGACT", "ID", s(source)),
            arg(&t, "CGACT", "ID2", s(dest)),
            arg(&t, "CGACT", "COPY2", i(1)),
        ],
    )
}

fn lazy(gfx: &GfxState, id: &str) -> bool {
    gfx.is_lazy_layer(&support::id(id))
}

#[test]
fn hidden_cg_file_defers_surface_until_first_source_read() {
    let mut gfx = state();
    let rgba = vec![
        10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
    ];
    seed_asset(&gfx, b"img/lazy", 2, 2, rgba.clone());
    gfx.consume_events(&[
        frame_start(1),
        hidden_layer("LAZY", "img/lazy"),
        layer("TMP", ""),
    ]);
    let lazy_id = ":/W0/LAZY";
    assert!(lazy(&gfx, lazy_id), "E=0 新图像层应延后解码");
    assert!(
        surface_version(&gfx, lazy_id).is_none(),
        "延后层尚未建立 SurfaceStore 表面"
    );

    // 首次 COPY2 以它为源:必须在这里物化(解码/建表面),否则会静默复制空图。
    gfx.consume_events(&[copy2("LAZY", "TMP")]);
    assert!(!lazy(&gfx, lazy_id), "被 CGACT 读取后不再延后");
    assert_eq!(surface_size(&gfx, lazy_id), Some((2, 2)));
    let src = layer_pixels(&gfx, lazy_id).expect("source surface");
    assert_eq!(src.rgba, rgba);
    let dst = layer_pixels(&gfx, ":/W0/TMP").expect("copy target surface");
    assert_eq!(dst.rgba, rgba, "COPY2 完整复制延后层的真实像素");
}

#[test]
fn visible_cg_file_still_builds_surface_immediately() {
    let mut gfx = state();
    seed_asset(&gfx, b"img/visible", 1, 1, vec![1, 2, 3, 255]);
    gfx.consume_events(&[frame_start(1), visible_layer("VIS", "img/visible")]);
    assert!(!lazy(&gfx, ":/W0/VIS"));
    assert_eq!(surface_size(&gfx, ":/W0/VIS"), Some((1, 1)));
}

#[test]
fn unused_hidden_cg_file_is_dropped_without_surface() {
    let mut gfx = state();
    seed_asset(&gfx, b"img/unused", 1, 1, vec![9, 8, 7, 255]);
    gfx.consume_events(&[
        frame_start(1),
        hidden_layer("UNUSED", "img/unused"),
        call(1, "CGEND", vec![arg(&table(), "CGEND", "ID", s("UNUSED"))]),
    ]);
    assert!(!lazy(&gfx, ":/W0/UNUSED"));
    assert!(surface_version(&gfx, ":/W0/UNUSED").is_none());
}

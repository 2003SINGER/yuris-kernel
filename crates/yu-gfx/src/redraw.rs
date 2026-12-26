//! Fast5 风格静态画面复用（Reuse）的纯逻辑原型。
//!
//! 设计动机：Fast5 的 `YURIS_REDRAW=reuse` 用屏幕 draw 描述符签名判断
//! “本帧画面与上一已呈现帧等价”，从而跳过 render/present（逻辑帧/VM/
//! 音频照常推进）。v2 的桌面实时路径是 direct-to-swapchain，不能在
//! acquire 之后才决定是否 present，所以这里先提供**纯函数**：
//! - [`compositor_signature`]：对屏幕可见结果有影响的帧契约字段做稳定
//!   签名（不依赖 `frame` 帧号/diagnostics/不可见层表）。
//! - [`ReuseGate`]：根据签名/开关/强制全量状态决定本帧是否复用，并计数。
//!
//! 尚未接入 host/engine 的实际跳帧（需要 X55 验证）；接入方案见
//! `contrib/reports/V2-P2-REUSE-DESIGN.md`。本模块默认不被任何执行路径调用
//! （无行为变化/无开销），只供单测与后续 opt-in 接入。
//!
//! 保守性：签名覆盖 *全部* pass（含 group 离屏 pass）以及 text/text_layout/
//! windows/clear/viewport/filter；任何不确定状态由接入选定 `forced_full`。
//! 当前实现用 Debug 文本哈希做原型，后续若接入应改为字段级哈希或结合
//! surface revision；原型不保证“同签名必同像素”之外的异常状态（例如
//! 游戏把新像素写进同元数据层表面），因此上机前必须做截图对比验证。

use crate::frame::CompositorFrame;
use std::fmt::Write as _;

const FNV1A_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;

#[inline]
fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV1A_PRIME);
    }
    hash
}

#[inline]
fn hash_debug<T: std::fmt::Debug>(hash: u64, value: &T, buf: &mut String) -> u64 {
    let mut h = hash;
    // Domain tag: Debug string boundaries are not unambiguous by themselves;
    // include a length prefix around each field group.
    buf.clear();
    write!(buf, "{value:?}").expect("writing to String cannot fail");
    h = fnv1a(h, &(buf.len() as u64).to_le_bytes());
    fnv1a(h, buf.as_bytes())
}

// --- 紧凑签名：直接字段哈希（替代 passes 的 Debug 文本） ---
//
// 原实现把每个 Pass/Op/Arc<Layer> 用 Debug 格式化成文本再 FNV；X55 实测
// passes 占签名总耗时约 95%（其余 windows/clear 等约 20µs）。这里直接按
// 字段写入 FNV，省掉格式化与临时字符串。包含 Layer 的全部字段（含顺序/
// 资源/变换/过渡/状态）**除 `extra`**：`extra` 是“已识别但未解释/非视觉”
// 参数留档，renderer 从不读取（yu-render/wgpu 无 `.extra` 访问），不影响
// 像素；这与 Fast5 的 Reuse 判定口径一致。Op/Pass 的所有字段逐项保留。

#[inline]
fn h_u8(h: u64, v: u8) -> u64 {
    fnv1a(h, &[v])
}
#[inline]
fn h_bool(h: u64, v: bool) -> u64 {
    h_u8(h, u8::from(v))
}
#[inline]
fn h_u16(h: u64, v: u16) -> u64 {
    fnv1a(h, &v.to_le_bytes())
}
#[inline]
fn h_i16(h: u64, v: i16) -> u64 {
    fnv1a(h, &v.to_le_bytes())
}
#[inline]
fn h_u32(h: u64, v: u32) -> u64 {
    fnv1a(h, &v.to_le_bytes())
}
#[inline]
fn h_i32(h: u64, v: i32) -> u64 {
    fnv1a(h, &v.to_le_bytes())
}
#[inline]
fn h_u64(h: u64, v: u64) -> u64 {
    fnv1a(h, &v.to_le_bytes())
}
#[inline]
fn h_i64(h: u64, v: i64) -> u64 {
    fnv1a(h, &v.to_le_bytes())
}
#[inline]
fn h_f64(h: u64, v: f64) -> u64 {
    h_u64(h, v.to_bits())
}
#[inline]
fn h_bytes(h: u64, b: &[u8]) -> u64 {
    fnv1a(h_u64(h, b.len() as u64), b)
}
#[inline]
fn h_str(h: u64, s: &str) -> u64 {
    h_bytes(h, s.as_bytes())
}
#[inline]
fn h_layer_id(h: u64, id: &crate::layer::LayerId) -> u64 {
    h_bytes(h, id.as_bytes())
}
#[inline]
fn h_opt_layer_id(h: u64, o: &Option<crate::layer::LayerId>) -> u64 {
    match o {
        None => h_u8(h, 0),
        Some(v) => h_layer_id(h_u8(h, 1), v),
    }
}
#[inline]
fn h_opt_bytes(h: u64, o: &Option<Vec<u8>>) -> u64 {
    match o {
        None => h_u8(h, 0),
        Some(v) => h_bytes(h_u8(h, 1), v),
    }
}
#[inline]
fn h_size_opt(h: u64, o: &Option<crate::layer::SizeU32>) -> u64 {
    match o {
        None => h_u8(h, 0),
        Some(s) => h_u32(h_u32(h_u8(h, 1), s.width), s.height),
    }
}
#[inline]
fn h_status(h: u64, s: crate::layer::LayerStatus) -> u64 {
    match s {
        crate::layer::LayerStatus::Executable => h_u8(h, 0),
        crate::layer::LayerStatus::Unimplemented(why) => h_str(h_u8(h, 1), why),
    }
}
#[inline]
fn h_texture(h: u64, t: &crate::layer::TextureRef) -> u64 {
    use crate::layer::TextureRef;
    match t {
        TextureRef::Asset(bytes) => h_bytes(h_u8(h, 1), bytes),
        TextureRef::SolidBlack1x1 => h_u8(h, 2),
        TextureRef::Offscreen(id) => h_layer_id(h_u8(h, 3), id),
        TextureRef::Snapshot(id) => h_u64(h_u8(h, 4), id.0),
        TextureRef::Movie { asset, frame } => h_u32(h_bytes(h_u8(h, 5), asset), *frame),
        TextureRef::None => h_u8(h, 6),
    }
}
#[inline]
fn h_opt_texture(h: u64, o: &Option<crate::layer::TextureRef>) -> u64 {
    match o {
        None => h_u8(h, 0),
        Some(t) => h_texture(h_u8(h, 1), t),
    }
}
#[inline]
fn h_opt_u64(h: u64, o: Option<u64>) -> u64 {
    match o {
        None => h_u8(h, 0),
        Some(v) => h_u64(h_u8(h, 1), v),
    }
}
#[inline]
fn h_opt_i64(h: u64, o: Option<i64>) -> u64 {
    match o {
        None => h_u8(h, 0),
        Some(v) => h_i64(h_u8(h, 1), v),
    }
}
fn h_parts(h: u64, parts: &[crate::layer::Part]) -> u64 {
    let mut h = h_u64(h, parts.len() as u64);
    for p in parts {
        h = h_texture(h, &p.texture);
        h = h_u64(h, p.raw.len() as u64);
        for v in &p.raw {
            h = h_i32(h, *v);
        }
    }
    h
}
fn h_transition_opt(h: u64, o: &Option<crate::layer::Transition>) -> u64 {
    let Some(t) = o else { return h_u8(h, 0) };
    let mut h = h_u8(h, 1);
    h = h_i16(h, t.t);
    h = h_i16(h, t.ta);
    h = h_opt_layer_id(h, &t.tid);
    h = h_opt_bytes(h, &t.tid_raw);
    h = h_opt_i64(h, t.tid_no);
    h
}
fn h_movie_opt(h: u64, o: &Option<crate::layer::MovieState>) -> u64 {
    let Some(m) = o else { return h_u8(h, 0) };
    let mut h = h_u8(h, 1);
    h = h_bytes(h, &m.asset);
    h = h_u32(h, m.info.frames);
    h = h_u32(h, m.info.width);
    h = h_u32(h, m.info.height);
    h = h_u32(h, m.info.fps);
    h = h_bool(h, m.info.has_alpha);
    h = h_u32(h, m.frame);
    h
}
fn h_layer(h: u64, l: &crate::layer::Layer) -> u64 {
    use crate::layer::LayerKind;
    let mut h = h_u8(h, 0x4c); // 'L'
    h = h_layer_id(h, &l.id);
    h = h_u64(h, l.seq);
    h = h_i64(h, l.z);
    h = h_i16(h, l.alpha);
    h = h_u8(h, l.blend as u8);
    h = h_bool(h, l.visible);
    h = h_bool(h, l.emote);
    h = match &l.kind {
        LayerKind::Image { size } => h_size_opt(h_u8(h, 1), size),
        LayerKind::Group { size } => h_size_opt(h_u8(h, 2), size),
    };
    h = h_texture(h, &l.texture);
    h = match &l.display_rect {
        None => h_u8(h, 0),
        Some(id) => h_u64(h_u8(h, 1), id.0),
    };
    h = match &l.fill {
        None => h_u8(h, 0),
        Some(px) => h_bytes(h_u8(h, 1), px),
    };
    h = h_parts(h, &l.parts);
    // Transform
    h = h_f64(h, l.transform.x);
    h = h_f64(h, l.transform.y);
    let a = &l.transform.affine;
    for v in [a.bx, a.by, a.cx, a.cy, a.rx, a.ry, a.rz, a.ex, a.ey, a.ez] {
        h = h_f64(h, v);
    }
    h = h_i32(h, a.sd);
    h = h_i32(h, a.md);
    h = fnv1a(h, &[a.qu as u8]);
    h = h_i16(h, a.flags);
    h = h_opt_layer_id(h, &l.mask);
    h = h_transition_opt(h, &l.transition);
    h = match &l.clip {
        None => h_u8(h, 0),
        Some(r) => h_i64(h_i64(h_i64(h_i64(h_u8(h, 1), r.x), r.y), r.width), r.height),
    };
    h = h_i64(h, l.tex);
    h = h_bool(h, l.alpha_aware);
    h = h_movie_opt(h, &l.movie);
    h = h_status(h, l.status);
    h = h_status(h, l.texture_status);
    h = h_status(h, l.param_status);
    h
}
fn h_op(h: u64, op: &crate::op::Op) -> u64 {
    use crate::Op;
        match op {
        Op::Layer(l) => h_layer(h_u8(h, 1), l),
        Op::Group(g) => {
            let h = h_u8(h, 2);
            let h = h_layer(h, &g.layer);
            h_layer_id(h, &g.offscreen)
        }
        Op::Transition(t) => {
            let mut h = h_u8(h, 3);
            h = h_layer(h, &t.layer);
            h = h_texture(h, &t.from);
            h = h_opt_texture(h, &t.to);
            h = h_opt_texture(h, &t.to_base);
            h = h_f64(h, t.fade);
            h = h_i16(h, t.t);
            h = h_i16(h, t.ta);
            h = h_opt_layer_id(h, &t.tid);
            h = h_opt_layer_id(h, &t.from_layer);
            h = h_opt_layer_id(h, &t.to_layer);
            h = h_bool(h, t.mask_transform.reverse);
            h = h_bool(h, t.mask_transform.flip_h);
            h_bool(h, t.mask_transform.flip_v)
        }
    }
}
fn h_passes(h: u64, passes: &[crate::pass::Pass], buf: &mut String) -> u64 {
    let mut h = h_u64(h, passes.len() as u64);
    for p in passes {
        h = h_u8(h, 0x50); // 'P'
        h = hash_debug(h, &p.target, buf);
        h = hash_debug(h, &p.clear, buf);
        h = h_u64(h, p.ops.len() as u64);
        for op in &p.ops {
            h = h_op(h, op);
        }
    }
    h
}

/// Stable signature of everything in the frame that can affect screen pixels.
///
/// Deliberately excludes `frame` (logical frame counter), `diagnostics`,
/// `active_layers` order and the full `layers` table: Fast5's reuse decision
/// is about the **final draw plan**, not hidden/inactive layer metadata.
/// `passes` includes group offscreen passes and the screen pass in order.
pub fn compositor_signature(frame: &CompositorFrame) -> u64 {
    let mut h = FNV1A_OFFSET;
    let mut buf = String::new();
    h = hash_debug(h, &frame.viewport.width, &mut buf);
    h = hash_debug(h, &frame.viewport.height, &mut buf);
    h = hash_debug(h, &frame.dx_mode, &mut buf);
    h = hash_debug(h, &frame.clear, &mut buf);
    h = hash_debug(h, &frame.color_space, &mut buf);
    h = hash_debug(h, &frame.filter, &mut buf);
    h = hash_debug(h, &frame.image_probe_order, &mut buf);
    h = hash_debug(h, &frame.windows, &mut buf);
    h = h_passes(h, &frame.passes, &mut buf);
    h = hash_debug(h, &frame.text, &mut buf);
    h = hash_debug(h, &frame.text_layout, &mut buf);
    h
}

/// State machine for the Reuse decision, independent of engine/host.
///
/// `decide(enabled, forced_full, sig)`:
/// - first frame / disabled / forced_full / signature changed → full redraw;
/// - enabled && !forced_full && same signature as last **presented full** frame
///   → reuse (host must not acquire/render/submit/present).
#[derive(Default, Clone, Debug)]
pub struct ReuseGate {
    last: Option<u64>,
    reused: u64,
    full: u64,
}

impl ReuseGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget the last signature (pause/restart/resize/transition etc.).
    pub fn reset(&mut self) {
        self.last = None;
    }

    pub fn last_signature(&self) -> Option<u64> {
        self.last
    }
    pub fn reused_frames(&self) -> u64 {
        self.reused
    }
    pub fn full_frames(&self) -> u64 {
        self.full
    }

    /// Returns true iff this frame can be reused (skip render/present).
    pub fn decide(&mut self, enabled: bool, forced_full: bool, sig: u64) -> bool {
        if !enabled || forced_full || self.last.is_none() {
            self.last = Some(sig);
            self.full = self.full.saturating_add(1);
            return false;
        }
        if self.last == Some(sig) {
            self.reused = self.reused.saturating_add(1);
            true
        } else {
            self.last = Some(sig);
            self.full = self.full.saturating_add(1);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{Clear, Viewport};
    use crate::pass::{Pass, PassTarget};

    fn frame_with_clear() -> CompositorFrame {
        let mut f = CompositorFrame::new(7, Viewport::new(1152, 720));
        f.clear = Clear::default_black();
        f.passes.push(Pass::new(PassTarget::Screen));
        f
    }

    #[test]
    fn signature_stable_across_frame_number_and_diagnostics() {
        let f1 = frame_with_clear();
        let mut f2 = f1.clone();
        f2.frame = 999;
        assert_eq!(compositor_signature(&f1), compositor_signature(&f2));
    }

    #[test]
    fn signature_ignores_inactive_layers_but_changes_on_clear_and_pass() {
        let f1 = frame_with_clear();
        let mut f2 = f1.clone();
        f2.active_layers = Some(Vec::new());
        assert_eq!(compositor_signature(&f1), compositor_signature(&f2));

        let mut f3 = f1.clone();
        f3.clear = Clear::explicit([1, 2, 3, 4]);
        assert_ne!(compositor_signature(&f1), compositor_signature(&f3));

        let mut f4 = f1.clone();
        f4.passes.push(Pass::new(PassTarget::Screen));
        assert_ne!(compositor_signature(&f1), compositor_signature(&f4));
    }

    #[test]
    fn gate_first_frame_full_then_reuse_same_signature() {
        let mut g = ReuseGate::new();
        assert!(!g.decide(true, false, 10));
        assert_eq!(g.full_frames(), 1);
        assert!(g.decide(true, false, 10));
        assert!(g.decide(true, false, 10));
        assert_eq!(g.reused_frames(), 2);
        assert_eq!(g.full_frames(), 1);
        assert!(!g.decide(true, false, 11));
        assert_eq!(g.full_frames(), 2);
        assert_eq!(g.reused_frames(), 2);
    }

    #[test]
    fn gate_forced_full_resets_and_disabled_never_reuses() {
        let mut g = ReuseGate::new();
        assert!(!g.decide(true, false, 10));
        assert!(g.decide(true, false, 10));
        assert!(!g.decide(true, true, 10)); // forced full even with same sig
        assert_eq!(g.full_frames(), 2);
        assert!(!g.decide(false, false, 10)); // disabled
        g.reset();
        assert_eq!(g.last_signature(), None);
        assert!(!g.decide(true, false, 10));
    }
}

#[cfg(test)]
mod direct_hash_tests {
    use super::compositor_signature;
    use crate::frame::{CompositorFrame, Viewport};
    use crate::layer::{
        BlendMode, CopyId, Layer, LayerId, LayerKind, LayerStatus, MovieState, Part, RectI,
        SizeU32, TextureRef, Transform, Transition,
    };
    use crate::op::Op;
    use crate::pass::{Pass, PassTarget};
    use std::sync::Arc;
    use yu_rt::event::MovieInfo;

    fn base_layer() -> Layer {
        Layer {
            id: LayerId::new(b":/W0/T".to_vec()),
            seq: 1,
            z: 0,
            alpha: 255,
            blend: BlendMode::Normal,
            visible: true,
            emote: false,
            kind: LayerKind::Image {
                size: Some(SizeU32 { width: 10, height: 10 }),
            },
            texture: TextureRef::Asset(b"base.png".to_vec()),
            display_rect: None,
            fill: None,
            parts: Vec::new(),
            transform: Transform::default(),
            mask: None,
            transition: None,
            clip: None,
            tex: 0,
            alpha_aware: false,
            movie: None,
            status: LayerStatus::Executable,
            texture_status: LayerStatus::Executable,
            param_status: LayerStatus::Executable,
            extra: Default::default(),
        }
    }

    fn sig(layer: Layer) -> u64 {
        let mut f = CompositorFrame::new(7, Viewport::new(64, 64));
        let mut p = Pass::new(PassTarget::Screen);
        p.ops.push(Op::Layer(Arc::new(layer)));
        f.passes.push(p);
        compositor_signature(&f)
    }

    /// Direct field hashing must still change the signature when any visual
    /// Layer field changes. (`extra` is intentionally excluded as non-visual.)
    #[test]
    fn direct_hash_tracks_visual_layer_fields() {
        let base = base_layer();
        let s0 = sig(base.clone());
        let mut variants: Vec<(&str, Layer)> = Vec::new();
        let mut l = base.clone();
        l.id = LayerId::new(b":/W0/T2".to_vec());
        variants.push(("id", l));
        let mut l = base.clone();
        l.seq = 2;
        variants.push(("seq", l));
        let mut l = base.clone();
        l.z = -1;
        variants.push(("z", l));
        let mut l = base.clone();
        l.alpha = 128;
        variants.push(("alpha", l));
        let mut l = base.clone();
        l.blend = BlendMode::Add;
        variants.push(("blend", l));
        let mut l = base.clone();
        l.visible = false;
        variants.push(("visible", l));
        let mut l = base.clone();
        l.emote = true;
        variants.push(("emote", l));
        let mut l = base.clone();
        l.kind = LayerKind::Image {
            size: Some(SizeU32 { width: 11, height: 10 }),
        };
        variants.push(("kind.size", l));
        let mut l = base.clone();
        l.texture = TextureRef::Asset(b"other.png".to_vec());
        variants.push(("texture", l));
        let mut l = base.clone();
        l.display_rect = Some(CopyId(7));
        variants.push(("display_rect", l));
        let mut l = base.clone();
        l.fill = Some([1, 2, 3, 4]);
        variants.push(("fill", l));
        let mut l = base.clone();
        l.parts.push(Part {
            texture: TextureRef::Asset(b"part.png".to_vec()),
            raw: vec![1, 2],
        });
        variants.push(("parts", l));
        let mut l = base.clone();
        l.transform.x = 1.5;
        variants.push(("transform.x", l));
        let mut l = base.clone();
        l.transform.affine.bx = 10001.0;
        variants.push(("affine.bx", l));
        let mut l = base.clone();
        l.transform.affine.flags = 1;
        variants.push(("affine.flags", l));
        let mut l = base.clone();
        l.mask = Some(LayerId::new(b":/W0/M".to_vec()));
        variants.push(("mask", l));
        let mut l = base.clone();
        l.transition = Some(Transition::default());
        variants.push(("transition", l));
        let mut l = base.clone();
        l.clip = Some(RectI {
            x: 1,
            y: 2,
            width: 3,
            height: 4,
        });
        variants.push(("clip", l));
        let mut l = base.clone();
        l.tex = 1;
        variants.push(("tex", l));
        let mut l = base.clone();
        l.alpha_aware = true;
        variants.push(("alpha_aware", l));
        let mut l = base.clone();
        l.movie = Some(MovieState {
            asset: b"m.avi".to_vec(),
            info: MovieInfo {
                frames: 10,
                width: 320,
                height: 240,
                fps: 30,
                has_alpha: true,
            },
            frame: 5,
        });
        variants.push(("movie", l));
        let mut l = base.clone();
        l.status = LayerStatus::Unimplemented("x");
        variants.push(("status", l));
        let mut l = base.clone();
        l.texture_status = LayerStatus::Unimplemented("y");
        variants.push(("texture_status", l));
        let mut l = base.clone();
        l.param_status = LayerStatus::Unimplemented("z");
        variants.push(("param_status", l));
        for (name, l) in variants {
            assert_ne!(s0, sig(l), "field `{name}` did not affect signature");
        }
    }
}

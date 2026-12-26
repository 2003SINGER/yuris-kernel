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
    h = hash_debug(h, &frame.passes, &mut buf);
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

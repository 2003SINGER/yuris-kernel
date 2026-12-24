//! Whole-function native dispatch (fast4 P0).
//!
//! This module is deliberately separate from the per-loop guarded fast paths in
//! `vm/fastpath.rs`.  A native function is registered by **content identity**
//! (whole-script FNV-1a + function-body FNV-1a), never by script id, script
//! path, game name or label name alone.  Per-work bindings only carry a
//! data-driven `Role -> variable id` table; the implementation below refers to
//! roles, so a new work/version is added as data, not as a game-name branch.
//!
//! Registered functions:
//!   * `es.BT.KEYCHECK`: Summer v481 exact; erovoice v481 / byoutou v555
//!     bindings are included for shadow validation.
//!   * `es.BT.MOUSECHECK`: Summer v481 exact only (no cross-work role map has
//!     been verified).  It performs at most one read-only `CGINFO` host query
//!     on the hover path and may consume a trigger press through
//!     `InputState::set_counter("MOUSE_L", 2)`.
//!   * `es.BT.XYREF3`: Summer v481 only; the six same-shaped state blocks are
//!     driven from one table and every CG is still emitted through the regular
//!     `emit_domain_borrowed` -> `GfxHost::apply_domain` path, so GfxState,
//!     redraw, COPY2 and diagnostics are unchanged.
//!   * `es.BT.XYREF2`: same six-state table as XYREF3 with `CG(name, X, Y)`
//!     (here two arguments: the layer name and the derived Y coordinate).
//!
//! Native code starts at the function entry pc (KEYCHECK 2755 / 1, MOUSECHECK
//! 2828, XYREF3 3235, XYREF2 3199) and leaves the original `RETURN` at the exit
//! pc (2827 / 73, 2862, 3270, 3234) to the interpreter, which keeps GOSUB frame
//! pop, return-register writes and if/loop truncation completely unchanged.
//! All reads and bounds/shape checks happen before a commit; any failed check
//! returns `None` without touching the store, the input counters or the pc.
//! `YURIS_NATIVE_SHADOW=...` computes the same plan while the interpreter runs
//! and compares the locals (7 INT + 1 STR for MOUSECHECK), the traced store
//! writes, the full `InputState`, @48 and stack depths at the exit pc (XYREF
//! additionally compares every emitted `CG` command in order).
//!
//! Switches (all default off):
//!   YURIS_NATIVE=keycheck|mousecheck|xyref3|xyref2|all|0|off|shadow
//!                                              execute selected function bits
//!   YURIS_NATIVE_SHADOW=1|keycheck|mousecheck|xyref3|xyref2|0
//!                                              shadow-compare selected bits
//!   YURIS_NATIVE_DEBUG=1                       identity/first-hit diagnostics
//! Shadow takes precedence over execution for the same bit so the interpreter
//! remains the source of truth during differential runs.

use super::{Cmd, ExecState, Vm};
use crate::event::ArgValue;
use crate::task::StepOutcome;
use crate::value::{ElemType, Value, VarRef, VarSpace, VariableStore};
use std::collections::BTreeSet;
#[cfg(test)]
use std::collections::BTreeMap;

pub(crate) const FN_KEYCHECK: u64 = 1 << 0;
pub(crate) const FN_MOUSECHECK: u64 = 1 << 1;
/// `es.BT.XYREF3` (table-driven CG emission); Summer v481 only.
pub(crate) const FN_XYREF3: u64 = 1 << 2;
/// `es.BT.XYREF2` (same six-state table as XYREF3, CG(name, X, Y)).
pub(crate) const FN_XYREF2: u64 = 1 << 3;
const ALL_NATIVE_BITS: u64 = FN_KEYCHECK | FN_MOUSECHECK | FN_XYREF3 | FN_XYREF2;

/// Function family in the identity cache key.  The same script can host
/// several registered functions, so `(script_id, binding_index)` alone would
/// collide between tables (all Summer tables have binding index 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum NativeKind {
    KeyCheck = 0,
    MouseCheck = 1,
    Xyref3 = 2,
    Xyref2 = 3,
}

pub(crate) type NativeIdentityKey = (u32, u8, u32);

const FNV1A_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;

#[inline]
fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV1A_PRIME);
    }
    hash
}

/// Exact function-body FNV-1a over groups `lo..=hi` (inclusive). Includes the raw script
/// version, group count, all group records, window records and payloads.
pub(crate) fn body_fingerprint(
    script: &crate::tables::ScriptFile,
    lo: u32,
    hi: u32,
) -> u64 {
    let lo_usize = lo as usize;
    let hi_usize = hi as usize;
    if lo_usize > hi_usize || hi_usize >= script.groups.len() {
        return 0;
    }
    let mut hash = FNV1A_OFFSET;
    hash = fnv1a(hash, &script.version.to_le_bytes());
    hash = fnv1a(hash, &((hi - lo + 1) as u64).to_le_bytes());
    for pc in lo_usize..=hi_usize {
        let group = &script.groups[pc];
        hash = fnv1a(hash, &[group.opcode, group.window_count]);
        hash = fnv1a(hash, &group.param.to_le_bytes());
    }
    let nw: u64 = (lo_usize..=hi_usize)
        .map(|pc| u64::from(script.groups[pc].window_count))
        .sum();
    hash = fnv1a(hash, &nw.to_le_bytes());
    for pc in lo_usize..=hi_usize {
        for window in script.group_windows(pc) {
            hash = fnv1a(hash, &[window.kind, window.flag]);
            hash = fnv1a(hash, &window.slot.to_le_bytes());
            hash = fnv1a(hash, &window.length.to_le_bytes());
            hash = fnv1a(hash, &window.offset.to_le_bytes());
        }
    }
    for pc in lo_usize..=hi_usize {
        for window in script.group_windows(pc) {
            match script.window_payload(window) {
                Some(payload) => {
                    hash = fnv1a(hash, &(payload.len() as u64).to_le_bytes());
                    hash = fnv1a(hash, payload);
                }
                None => hash = fnv1a(hash, &[0xff; 8]),
            }
        }
    }
    hash
}

#[inline]
fn at(id: u16) -> VarRef {
    VarRef::new(VarSpace::At, id)
}

#[inline]
fn at_str(id: u16) -> VarRef {
    VarRef::new(VarSpace::Dollar, id)
}

/// Role-mapped variable ids for `es.BT.KEYCHECK`.  The implementation never
/// uses literal variable ids for store writes/reads; only this table does.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KeyCheckRoles {
    pub lc: u16,
    pub mouse_x: u16,
    pub mouse_y: u16,
    pub inp: u16,
    pub key_alt: u16,
    pub code_mouse_l: u16,
    pub code_mouse_r: u16,
    pub code_mouse_m: u16,
    pub screen_sx: u16,
    pub screen_sy: u16,
    pub config: u16,
    pub powers: u16,
    pub btflag: u16,
    pub bind1: u16,
    pub bind2: u16,
    pub combo_len: u16,
    /// @1525..@1533 in bytecode order (i, col, hit_count, code, mouse_flag,
    /// rint1, rint2, fullscreen, fullscreen2).
    pub locals: [u16; 9],
}

/// One content-addressed work binding. `work` is diagnostics only.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KeyCheckBinding {
    pub work: &'static str,
    pub label: &'static str,
    pub script_fp: u64,
    pub body_fp: u64,
    pub version: u32,
    pub groups: usize,
    pub entry_pc: u32,
    pub exit_pc: u32,
    /// Raw WINDOWINFO query slots (NO=0; FULLSCREEN; FULLSCREEN2); the LET
    /// target slot (1) is not passed to the host query.
    pub fullscreen_slot: u8,
    pub fullscreen2_slot: u8,
    pub roles: KeyCheckRoles,
}

const SUMMER_ROLES: KeyCheckRoles = KeyCheckRoles {
    lc: 48,
    mouse_x: 133,
    mouse_y: 138,
    inp: 144,
    key_alt: 248,
    code_mouse_l: 415,
    code_mouse_r: 419,
    code_mouse_m: 423,
    screen_sx: 1039,
    screen_sy: 1040,
    config: 1145,
    powers: 1155,
    btflag: 1269,
    bind1: 1294,
    bind2: 1295,
    combo_len: 1296,
    locals: [1525, 1526, 1527, 1528, 1529, 1530, 1531, 1532, 1533],
};

const EROVOICE_ROLES: KeyCheckRoles = KeyCheckRoles {
    lc: 48,
    mouse_x: 133,
    mouse_y: 138,
    inp: 144,
    key_alt: 248,
    code_mouse_l: 415,
    code_mouse_r: 419,
    code_mouse_m: 423,
    screen_sx: 1040,
    screen_sy: 1041,
    config: 1146,
    powers: 1157,
    btflag: 1271,
    bind1: 1296,
    bind2: 1297,
    combo_len: 1298,
    locals: [1629, 1630, 1631, 1632, 1633, 1634, 1635, 1636, 1637],
};

const BYOUTOU_ROLES: KeyCheckRoles = KeyCheckRoles {
    lc: 48,
    mouse_x: 133,
    mouse_y: 138,
    inp: 144,
    key_alt: 248,
    code_mouse_l: 415,
    code_mouse_r: 419,
    code_mouse_m: 423,
    screen_sx: 1079,
    screen_sy: 1080,
    config: 1177,
    powers: 1182,
    btflag: 1280,
    bind1: 1305,
    bind2: 1306,
    combo_len: 1307,
    locals: [1644, 1645, 1646, 1647, 1648, 1649, 1650, 1651, 1652],
};

/// Bindings are keyed by content fingerprints, NOT by script id/path/game.
pub(crate) const KEYCHECK_BINDINGS: &[KeyCheckBinding] = &[
    KeyCheckBinding {
        work: "summer-v481",
        label: "es.BT.KEYCHECK",
        script_fp: 0x9016_a06f_ce34_2555,
        body_fp: 0x0e80_d837_97d7_f1ad,
        version: 481,
        groups: 3634,
        entry_pc: 2755,
        exit_pc: 2827,
        fullscreen_slot: 15,
        fullscreen2_slot: 16,
        roles: SUMMER_ROLES,
    },
    KeyCheckBinding {
        work: "erovoice-v481",
        label: "es.BT.KEYCHECK",
        script_fp: 0xd5cb_88b1_0670_71d7,
        body_fp: 0xf73d_6da4_8dca_504b,
        version: 481,
        groups: 159,
        entry_pc: 1,
        exit_pc: 73,
        fullscreen_slot: 15,
        fullscreen2_slot: 16,
        roles: EROVOICE_ROLES,
    },
    KeyCheckBinding {
        work: "byoutou-v555",
        label: "es.BT.KEYCHECK",
        script_fp: 0x30f9_c91e_9d6f_caec,
        body_fp: 0x07fc_4993_13d1_770f,
        version: 555,
        groups: 146,
        entry_pc: 1,
        exit_pc: 73,
        fullscreen_slot: 15,
        fullscreen2_slot: 16,
        roles: BYOUTOU_ROLES,
    },
];

/// Role-mapped variable ids for `es.BT.MOUSECHECK`.  As with KEYCHECK the
/// implementation below only ever refers to roles, never to literal ids.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MouseCheckRoles {
    pub lc: u16,
    pub mouse_x: u16,
    pub mouse_y: u16,
    pub mouse_l: u16,
    pub screen_sx: u16,
    pub screen_sy: u16,
    /// Group origin arrays index by `group_id[i]`: @1326 / @1327 (INT[257]).
    pub group_origin_x: u16,
    pub group_origin_y: u16,
    pub group_id: u16,
    pub btn_x: u16,
    pub btn_y: u16,
    pub offset_x: u16,
    pub offset_y: u16,
    pub size_w: u16,
    pub size_h: u16,
    pub threshold: u16,
    pub consume: u16,
    pub btflag: u16,
    /// `$1224[i]`: non-empty selects the MASK / ONMOUSE(rgb) query.
    pub mask_key: u16,
    /// `$1236[i]`: layer-name key used in both CGINFO names.
    pub layer_key: u16,
    /// `@1272[i][0]` (OFF/alpha frame) and `@1272[i][5]` (MASK frame).
    pub anim_frames: u16,
    /// `@1534,@1535,@1536,@1537,@1538,@1540,@1541` in bytecode order.
    pub int_locals: [u16; 7],
    /// `$1539`.
    pub str_local: u16,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct MouseCheckBinding {
    pub work: &'static str,
    pub label: &'static str,
    pub script_fp: u64,
    pub body_fp: u64,
    pub version: u32,
    pub groups: usize,
    pub entry_pc: u32,
    pub exit_pc: u32,
    /// Raw CGINFO argument slots: ID, ONMOUSE2 (alpha), ONMOUSE (mask/rgb).
    /// The LET target slot is not passed to the host query.
    pub id_slot: u8,
    pub onmouse2_slot: u8,
    pub onmouse_slot: u8,
    pub roles: MouseCheckRoles,
}

const SUMMER_MOUSECHECK_ROLES: MouseCheckRoles = MouseCheckRoles {
    lc: 48,
    mouse_x: 133,
    mouse_y: 138,
    mouse_l: 147,
    screen_sx: 1039,
    screen_sy: 1040,
    group_origin_x: 1326,
    group_origin_y: 1327,
    group_id: 1302,
    btn_x: 1309,
    btn_y: 1310,
    offset_x: 1250,
    offset_y: 1251,
    size_w: 1257,
    size_h: 1258,
    threshold: 1293,
    consume: 1266,
    btflag: 1269,
    mask_key: 1224,
    layer_key: 1236,
    anim_frames: 1272,
    int_locals: [1534, 1535, 1536, 1537, 1538, 1540, 1541],
    str_local: 1539,
};

/// `es.BT.MOUSECHECK` bindings (Summer v481 only; cross-work role maps are
/// unverified and intentionally not guessed).
pub(crate) const MOUSECHECK_BINDINGS: &[MouseCheckBinding] = &[MouseCheckBinding {
    work: "summer-v481",
    label: "es.BT.MOUSECHECK",
    script_fp: 0x9016_a06f_ce34_2555,
    body_fp: 0xfded_6e6e_7a46_83e8,
    version: 481,
    groups: 3634,
    entry_pc: 2828,
    exit_pc: 2862,
    id_slot: 0,
    onmouse2_slot: 24,
    onmouse_slot: 23,
    roles: SUMMER_MOUSECHECK_ROLES,
}];

/// Role-mapped variable ids for `es.BT.XYREF3` (Summer v481).  The
/// implementation refers to roles only; the literal ids live in this table.
/// `es.BT.XYREF3` is a *whole-function* binding, not a generic game rule: the
/// six state blocks, the `"BT.<state>"` name prefixes and the `CG(name, y)`
/// shape are part of the content-addressed function body.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Xyref3Roles {
    /// `_LC` sysvar (`@48`): loop counter read by `TOSTR(@48)`.
    pub lc: u16,
    /// Trailing `IF @113` condition sysvar (`_DXMODE` in the 0.494/0.495 ABI
    /// table selected by Summer's `ysv` prefix).  Read-only, empty body.
    pub if_tail: u16,
    /// `@1302[i]` group id.
    pub group_id: u16,
    /// `@1327[group]` group origin Y.
    pub group_y: u16,
    /// `@1326[group]` group origin X (used only when `has_x`).
    pub group_x: u16,
    /// `@1251[i]` button Y.
    pub btn_y: u16,
    /// `@1250[i]` button X (used only when `has_x`).
    pub btn_x: u16,
    /// Extra coordinate array (XYREF2 `@1309[i]`); 0 = not used.
    pub coord_extra: u16,
    /// `$1236[i]` layer-name key.
    pub btn_key: u16,
    /// `$1219..$1224[i]` state layer-name prefixes (empty = state absent).
    pub state_prefix: [u16; 6],
    /// `@1273[i][k]` per-state animation frame / loop count.
    pub anim_frames: u16,
    /// Locals declared by the function itself (`@1610=i`, `$1611=key`,
    /// `@1612=y`).  First call: absent -> fallback.
    pub local_i: u16,
    pub local_key: u16,
    /// `@1615` X local (XYREF2 only).
    pub local_x: u16,
    pub local_y: u16,
    /// true for XYREF2: CG(name, X, Y), locals @i/$key/@x/@y.
    pub has_x: bool,
}

/// Content-addressed binding for one `es.BT.XYREF3` implementation.  `work`
/// and `label` are diagnostics only.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Xyref3Binding {
    pub work: &'static str,
    pub label: &'static str,
    pub script_fp: u64,
    pub body_fp: u64,
    pub version: u32,
    pub groups: usize,
    /// Native bit selecting this binding (FN_XYREF3 / FN_XYREF2).
    pub bit: u64,
    pub entry_pc: u32,
    pub exit_pc: u32,
    /// Raw `CG` window kinds for the two argument windows (name, Y).  The
    /// window `slot` high byte (compound-operator) is 0 for both, so the
    /// emitted `ArgValue` offset is "absolute" (0).  Verified against the raw
    /// `WindowRec`s: pc3240 `(kind=0, slot=3)` + `(kind=5, slot=1)`.
    pub cg_name_kind: u8,
    /// Some(4) for XYREF2's X window; None for XYREF3 (name,Y only).
    pub cg_x_kind: Option<u8>,
    pub cg_y_kind: u8,
    /// PC of the six `CG` commands (OFF, OVER, ON, ONOV, NA, MASK order).
    pub cg_pcs: [u32; 6],
    pub roles: Xyref3Roles,
}

const SUMMER_XYREF3_ROLES: Xyref3Roles = Xyref3Roles {
    lc: 48,
    if_tail: 113,
    group_id: 1302,
    group_y: 1327,
    group_x: 0,
    btn_y: 1251,
    btn_x: 0,
    coord_extra: 0,
    btn_key: 1236,
    state_prefix: [1219, 1220, 1221, 1222, 1223, 1224],
    anim_frames: 1273,
    local_i: 1610,
    local_key: 1611,
    local_x: 0,
    local_y: 1612,
    has_x: false,
};

/// `es.BT.XYREF2` (actual entry pc=3199; fnprof caller es.BT.X.SET) shares
/// XYREF3's six state blocks/prefixes but uses `@1607..@1609`, computes
/// `@1609 = @1326[group] + @1250[i] + @1309[i]` and emits CG(name, @1609)
/// with raw X window kind=4.  (pc3271..3307 is a different, uncalled
/// 3-argument variant; not bound here.)
const SUMMER_XYREF2_ROLES: Xyref3Roles = Xyref3Roles {
    lc: 48,
    if_tail: 113,
    group_id: 1302,
    group_y: 1326,
    group_x: 0,
    btn_y: 1250,
    btn_x: 0,
    coord_extra: 1309,
    btn_key: 1236,
    state_prefix: [1219, 1220, 1221, 1222, 1223, 1224],
    anim_frames: 1273,
    local_i: 1607,
    local_key: 1608,
    local_x: 0,
    local_y: 1609,
    has_x: false,
};

/// `whole_fp` = fnv over the whole script 0; `body_fp` = `fn_fingerprint`
/// inclusive 3235..=3270 (RETURN included).
/// Only Summer v481 is bound: erovoice/byoutou have differently shaped
/// XYREF3 bodies and no role map has been verified for them.
pub(crate) const XYREF3_BINDINGS: &[Xyref3Binding] = &[Xyref3Binding {
    work: "summer-v481",
    label: "es.BT.XYREF3",
    script_fp: 0x9016_a06f_ce34_2555,
    body_fp: 0xe562_9f57_5a3b_a4ff,
    version: 481,
    groups: 3634,
    bit: FN_XYREF3,
    entry_pc: 3235,
    exit_pc: 3270,
    cg_name_kind: 0,
    cg_x_kind: None,
    cg_y_kind: 5,
    cg_pcs: [3240, 3245, 3250, 3255, 3260, 3265],
    roles: SUMMER_XYREF3_ROLES,
}, Xyref3Binding {
    work: "summer-v481",
    label: "es.BT.XYREF2",
    script_fp: 0x9016_a06f_ce34_2555,
    body_fp: 0xc0ca_480b_4c39_d79f,
    version: 481,
    groups: 3634,
    bit: FN_XYREF2,
    entry_pc: 3199,
    exit_pc: 3234,
    cg_name_kind: 0,
    cg_x_kind: None,
    cg_y_kind: 4,
    cg_pcs: [3204, 3209, 3214, 3219, 3224, 3229],
    roles: SUMMER_XYREF2_ROLES,
}];

/// Literal layer-name prefixes from the script body (`"BT." + state`).  These
/// are script constants covered by `body_fp`, not per-work role ids.
const XYREF3_PREFIXES: [&[u8]; 6] = [
    b"BT.OFF",
    b"BT.OVER",
    b"BT.ON",
    b"BT.ONOV",
    b"BT.NA",
    b"BT.MASK",
];

/// Hard cap on generated CG commands per call; a larger sum falls back to the
/// interpreter rather than allocating an unbounded plan.  Real calls emit a
/// handful of CGs (P3 measured ~4.74 per call).
const XYREF3_MAX_CGS: usize = 1_000_000;

/// Read `$id[i]` after checking it is a 1-D STR array long enough for `i`.
fn read_xyref3_str_1d(
    store: &crate::value::VariableStore,
    id: u16,
    i: i64,
    iu: usize,
) -> Option<Vec<u8>> {
    match store.shape(at_str(id)) {
        Some((ElemType::Str, dims)) if dims.len() == 1 && dims[0] > iu => {}
        _ => return None,
    }
    match store.read(at_str(id), &[i]) {
        Ok(Value::Str(bytes)) => Some(bytes),
        _ => None,
    }
}

/// Read-only inputs for the pure XYREF3 plan (everything pc3235..3268 reads
/// except the call argument and the trailing `IF @113` sysvar).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Xyref3Inputs {
    pub i: i64,
    pub key: Vec<u8>,
    /// `$1219..$1224[i]`; empty bytes = state block absent.
    pub state_names: [Vec<u8>; 6],
    /// `@1273[i][0..6]`; meaningful only for non-empty states.
    pub counts: [i64; 6],
    pub group_y: i64,
    pub btn_y: i64,
    /// XYREF2 only: `@1309[i]` extra coordinate offset; 0 for XYREF3.
    pub extra: i64,
    /// XYREF2 only: `@1326[group] + @1250[i]` (wrapping); None for XYREF3.
    pub x: Option<i64>,
}

/// One `CG("BT.<state>" + key + TOSTR(@48), y)` command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Xyref3Cg {
    /// State block index 0..5.
    pub state: u8,
    /// `@48` (_LC) during this iteration: 1-based loop counter.
    pub counter: i64,
    pub name: Vec<u8>,
    pub x: Option<i64>,
    pub y: i64,
}

/// Pure, side-effect-free XYREF3 result: the three locals plus every CG in
/// emission order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Xyref3Plan {
    pub i: i64,
    pub key: Vec<u8>,
    pub x: Option<i64>,
    pub y: i64,
    pub cgs: Vec<Xyref3Cg>,
}

/// Gather all store inputs from the freshly-read `i`.  Pure: no writes, no
/// diagnostics, no host calls.  Reads mirror the bytecode lazily where it
/// matters: `@1273[i][*]` is only touched when at least one state prefix is
/// non-empty (`LOOP` is inside the `IF`).  Every shape/type/index problem
/// returns `None` so the interpreter runs the call unchanged.
fn read_xyref3_store(
    store: &crate::value::VariableStore,
    roles: &Xyref3Roles,
    i: i64,
) -> Option<Xyref3Inputs> {
    if i < 0 {
        return None;
    }
    let iu = usize::try_from(i).ok()?;
    // The three locals must already exist (first call: not declared yet).
    if !is_int_scalar(store.shape(at(roles.local_i)))
        || !is_str_scalar(store.shape(at_str(roles.local_key)))
        || !is_int_scalar(store.shape(at(roles.local_y)))
        || (roles.has_x && !is_int_scalar(store.shape(at(roles.local_x))))
    {
        return None;
    }
    let key = read_xyref3_str_1d(store, roles.btn_key, i, iu)?;
    let mut state_names: [Vec<u8>; 6] = std::array::from_fn(|_| Vec::new());
    for k in 0..6 {
        state_names[k] = read_xyref3_str_1d(store, roles.state_prefix[k], i, iu)?;
    }
    // pc3237: `@1327[@1302[i]] + @1251[i]`.
    if store.int_array_len(at(roles.group_id))? <= iu {
        return None;
    }
    let gid = store.int_at(at(roles.group_id), i)?;
    if gid < 0 {
        return None;
    }
    let gu = usize::try_from(gid).ok()?;
    if store.int_array_len(at(roles.group_y))? <= gu {
        return None;
    }
    let group_y = store.int_at(at(roles.group_y), gid)?;
    if store.int_array_len(at(roles.btn_y))? <= iu {
        return None;
    }
    let btn_y = store.int_at(at(roles.btn_y), i)?;
    let extra = if roles.coord_extra != 0 {
        if store.int_array_len(at(roles.coord_extra))? <= iu {
            return None;
        }
        store.int_at(at(roles.coord_extra), i)?
    } else {
        0
    };
    let x = if roles.has_x {
        if store.int_array_len(at(roles.group_x))? <= gu {
            return None;
        }
        let group_x = store.int_at(at(roles.group_x), gid)?;
        if store.int_array_len(at(roles.btn_x))? <= iu {
            return None;
        }
        let btn_x = store.int_at(at(roles.btn_x), i)?;
        Some(group_x.wrapping_add(btn_x))
    } else {
        None
    };
    let mut counts = [0i64; 6];
    if state_names.iter().any(|s| !s.is_empty()) {
        let (rows, cols) = store.int_2d_dims(at(roles.anim_frames))?;
        if rows <= iu || cols < 6 {
            return None;
        }
        for k in 0..6 {
            counts[k] = store.int_2d_get(at(roles.anim_frames), iu, k)?;
        }
    }
    Some(Xyref3Inputs {
        i,
        key,
        state_names,
        counts,
        group_y,
        btn_y,
        extra,
        x,
    })
}

/// Pure translation of `es.BT.XYREF3` pc3235..3268.
///
/// * six state blocks in order OFF, OVER, ON, ONOV, NA, MASK; a block runs
///   only when `$1219+k[i]` is non-empty;
/// * its `LOOP @1273[i][k]` emits `limit` CGs with `@48` = 1..=limit (the
///   interpreter's LOOP frame starts at counter 1 and LOOPEND increments
///   before the bound check; a 0 limit emits nothing, a negative limit is an
///   infinite loop and is refused);
/// * name = prefix ++ key ++ decimal(counter), raw CP932 bytes;
/// * `@1612 = group_y.wrapping_add(btn_y)` (i64 wrapping add, as in the VM).
fn compute_xyref3_plan(inp: &Xyref3Inputs) -> Option<Xyref3Plan> {
    let y = inp
        .group_y
        .wrapping_add(inp.btn_y)
        .wrapping_add(inp.extra);
    let x = inp.x;
    let mut total: usize = 0;
    for k in 0..6 {
        if inp.state_names[k].is_empty() {
            continue;
        }
        let n = inp.counts[k];
        if n < 0 {
            return None;
        }
        let n = usize::try_from(n).ok()?;
        total = total.checked_add(n)?;
        if total > XYREF3_MAX_CGS {
            return None;
        }
    }
    let mut cgs = Vec::with_capacity(total.min(4096));
    for k in 0..6 {
        if inp.state_names[k].is_empty() {
            continue;
        }
        let n = usize::try_from(inp.counts[k]).ok()?;
        let prefix = XYREF3_PREFIXES[k];
        for c in 1..=n {
            let mut name = Vec::with_capacity(prefix.len() + inp.key.len() + 20);
            name.extend_from_slice(prefix);
            name.extend_from_slice(&inp.key);
            name.extend_from_slice(c.to_string().as_bytes());
            cgs.push(Xyref3Cg {
                state: k as u8,
                counter: c as i64,
                name,
                x,
                y,
            });
        }
    }
    Some(Xyref3Plan {
        i: inp.i,
        key: inp.key.clone(),
        x,
        y,
        cgs,
    })
}

/// Cheap per-command prefilter used by `step_one` before calling the native
/// hook. Keeps non-entry commands down to a couple of integer comparisons.
#[inline]
pub(crate) fn is_entry_pc(pc: u32) -> bool {
    KEYCHECK_BINDINGS.iter().any(|b| b.entry_pc == pc)
        || MOUSECHECK_BINDINGS.iter().any(|b| b.entry_pc == pc)
        || XYREF3_BINDINGS.iter().any(|b| b.entry_pc == pc)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct NativeConfig {
    /// Execute these function bits (shadow bits take precedence at dispatch).
    pub execute: u64,
    /// Shadow-compare these function bits while the interpreter runs.
    pub shadow: u64,
    pub debug: bool,
}

impl NativeConfig {
    pub(crate) fn from_env() -> Self {
        let raw = std::env::var("YURIS_NATIVE").unwrap_or_default();
        let exec_tokens: Vec<&str> = raw
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .collect();
        let mut execute = 0u64;
        let mut shadow = 0u64;
        for token in &exec_tokens {
            match token.to_ascii_lowercase().as_str() {
                "0" | "off" | "none" | "false" | "" => {}
                "1" | "on" | "true" | "all" | "*" => execute |= ALL_NATIVE_BITS,
                "shadow" => shadow |= ALL_NATIVE_BITS,
                "keycheck" | "es.bt.keycheck" => execute |= FN_KEYCHECK,
                "mousecheck" | "es.bt.mousecheck" => execute |= FN_MOUSECHECK,
                "xyref3" | "es.bt.xyref3" => execute |= FN_XYREF3,
                "xyref2" | "es.bt.xyref2" => execute |= FN_XYREF2,
                _ => {}
            }
        }
        let shadow_env = std::env::var("YURIS_NATIVE_SHADOW").unwrap_or_default();
        for token in shadow_env.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            match token.to_ascii_lowercase().as_str() {
                "0" | "off" | "none" | "false" => {}
                "1" | "on" | "true" | "all" | "*" => shadow |= ALL_NATIVE_BITS,
                "keycheck" | "es.bt.keycheck" => shadow |= FN_KEYCHECK,
                "mousecheck" | "es.bt.mousecheck" => shadow |= FN_MOUSECHECK,
                "xyref3" | "es.bt.xyref3" => shadow |= FN_XYREF3,
                "xyref2" | "es.bt.xyref2" => shadow |= FN_XYREF2,
                _ => {}
            }
        }
        let debug = matches!(
            std::env::var("YURIS_NATIVE_DEBUG").as_deref(),
            Ok("1") | Ok("on") | Ok("true") | Ok("yes")
        );
        Self {
            execute,
            shadow,
            debug,
        }
    }

    #[inline]
    pub(crate) fn active(&self) -> bool {
        (self.execute | self.shadow) != 0
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct NativeStats {
    /// Successfully executed native calls (interpreter skipped).
    pub hits: u64,
    /// Identity matched but a read/shape/host guard refused native execution
    /// (or shadow planning); interpreter ran unchanged.
    pub fallbacks: u64,
    /// Shadow comparisons that matched in full.
    pub shadow_ok: u64,
    pub shadow_mismatches: u64,
    /// Shadow plans that could not be computed (same guards as execution).
    pub shadow_fallbacks: u64,
    /// Shadow pending state not resolved before the next frame.
    pub shadow_unresolved: u64,
    /// MOUSECHECK branch coverage over accepted plans (shadow) / commits
    /// (execute): number of calls with `@1540 != 0`, `@1541 != 0`, and the
    /// number of plans that consume the press via `_MOUSE_L = 2`.
    pub mouse_hover_true: u64,
    pub mouse_click_true: u64,
    pub mouse_l_writes: u64,
    /// `CG` commands emitted by native XYREF3/XYREF2 commits.
    pub cgs: u64,
    /// `CG` commands compared inside XYREF shadow windows.
    pub shadow_cgs: u64,
    pub first_mismatch: Option<String>,
}

/// Pure, side-effect-free KEYCHECK result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeyCheckPlan {
    pub locals: [i64; 9],
    pub writes: [i64; 4],
    pub write_count: usize,
}

#[derive(Clone, Copy, Debug, Default)]
struct KeyCheckInputs {
    i: i64,
    key_alt: i64,
    fullscreen: i64,
    fullscreen2: i64,
    mouse_x: i64,
    mouse_y: i64,
    screen_sx: i64,
    screen_sy: i64,
    config_portal: i64,
    powers: [i64; 4],
    btflag: i64,
    bind1: [i64; 8],
    bind2: [i64; 8],
    lens: [i64; 8],
    mouse_codes: [i64; 3],
}

fn is_int_scalar(shape: Option<(ElemType, &[usize])>) -> bool {
    matches!(shape, Some((ElemType::Int, dims)) if dims.is_empty())
}

fn is_str_scalar(shape: Option<(ElemType, &[usize])>) -> bool {
    matches!(shape, Some((ElemType::Str, dims)) if dims.is_empty())
}

/// Pure, side-effect-free MOUSECHECK result.  The actual `CGINFO` host query
/// is performed through the closure passed to `compute_mousecheck_plan`; the
/// plan itself only records the returned value and the derived locals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MouseCheckPlan {
    /// `@1534,@1535,@1536,@1537,@1538,@1540,@1541`.
    pub locals: [i64; 7],
    /// `$1539` (exact bytes of `$1236[i]`).
    pub layer_key: Vec<u8>,
    /// True iff the trigger path must execute `_MOUSE_L = 2` (via
    /// `InputState::set_counter("MOUSE_L", 2)`; never a store write).
    pub write_mouse_l: bool,
}

/// One raw CGINFO query request derived from the hover rect + `$1224[i]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MouseCheckQuery {
    /// `"BT.OFF" + $1236[i] + TOSTR(@1272[i][0])` or
    /// `"BT.MASK" + $1236[i] + TOSTR(@1272[i][5])`, raw bytes.
    pub name: Vec<u8>,
    /// Raw ysc argument slot: 24 = ONMOUSE2 (alpha), 23 = ONMOUSE (mask/rgb).
    pub slot: u8,
    /// True when the MASK query (ONMOUSE / rgb) was selected.
    pub is_mask: bool,
}

#[derive(Clone, Debug, Default)]
struct MouseCheckInputs {
    i: i64,
    pint2: i64,
    mouse_x: i64,
    mouse_y: i64,
    mouse_l: i64,
    screen_sx: i64,
    screen_sy: i64,
    group_x: i64,
    group_y: i64,
    btn_x: i64,
    btn_y: i64,
    offset_x: i64,
    offset_y: i64,
    size_w: i64,
    size_h: i64,
    threshold: i64,
    consume: i64,
    btflag: i64,
    is_mask: bool,
    anim_off: i64,
    anim_mask: i64,
    layer_key: Vec<u8>,
    onmouse2_slot: u8,
    onmouse_slot: u8,
}

/// Exact translation of `es.BT.MOUSECHECK` pc2828..2861.  `query` stands for
/// the single read-only `CGINFO` host query (it is only called when the mouse
/// is inside the inclusive hover rectangle).  `None` means "fall back to the
/// interpreter": unsupported `_PINT(2)` (present and non-zero), host query
/// error / unavailable host / non-Int answer.  No VM state is touched here.
fn compute_mousecheck_plan<F>(
    inp: &MouseCheckInputs,
    mut query: F,
) -> Option<MouseCheckPlan>
where
    F: FnMut(MouseCheckQuery) -> Option<i64>,
{
    // Summer never passes `_PINT(2)`; the observed argument is always
    // missing/zero.  Be conservative for any other caller: let the
    // interpreter execute the `@1535 != 0` branch.
    if inp.pint2 != 0 {
        return None;
    }

    // @1537 = ((@1326[@1302[i]] + @1309[i]) + @1250[i]); same for Y.
    // The VM's integer `+` is wrapping i64; mirror that exactly.
    let rect_x = inp
        .group_x
        .wrapping_add(inp.btn_x)
        .wrapping_add(inp.offset_x);
    let rect_y = inp
        .group_y
        .wrapping_add(inp.btn_y)
        .wrapping_add(inp.offset_y);

    // pc2834: upper bounds are INCLUSIVE (`@133 <= @1537 + w`).
    let in_rect = inp.mouse_x >= rect_x
        && inp.mouse_x <= rect_x.wrapping_add(inp.size_w)
        && inp.mouse_y >= rect_y
        && inp.mouse_y <= rect_y.wrapping_add(inp.size_h);

    // @1536 starts at -1; only the query inside the rect can replace it.
    let mut cginfo = -1i64;
    if in_rect {
        let (prefix, frame, slot) = if inp.is_mask {
            (&b"BT.MASK"[..], inp.anim_mask, inp.onmouse_slot)
        } else {
            (&b"BT.OFF"[..], inp.anim_off, inp.onmouse2_slot)
        };
        let mut name = Vec::with_capacity(prefix.len() + inp.layer_key.len() + 24);
        name.extend_from_slice(prefix);
        name.extend_from_slice(&inp.layer_key);
        name.extend_from_slice(frame.to_string().as_bytes());
        cginfo = query(MouseCheckQuery {
            name,
            slot,
            is_mask: inp.is_mask,
        })?;
    }

    // pc2842-2844: @1540 = (@1536 >= @1293[i]); @1540 &= window test.
    // Window bounds are half-open ([0,@1039) x [0,@1040)), unlike the rect.
    let inside_window = inp.mouse_x >= 0
        && inp.mouse_y >= 0
        && inp.mouse_x < inp.screen_sx
        && inp.mouse_y < inp.screen_sy;
    let hover = ((cginfo >= inp.threshold) as i64) & (inside_window as i64) != 0;

    // pc2845-2861.  `_PINT(2) == 0` is checked above, so the outer IF is true.
    let mut click = false;
    let mut write_mouse_l = false;
    if hover {
        if inp.btflag == 0 {
            // Trigger: only a press edge (`_MOUSE_L == 1`) counts.
            if inp.mouse_l == 1 {
                if inp.consume == 0 {
                    write_mouse_l = true;
                }
                click = true;
            }
        } else if inp.mouse_l > 0 {
            // Hold/repeat: any positive counter counts; no `_MOUSE_L` write.
            click = true;
        }
    }

    Some(MouseCheckPlan {
        locals: [
            inp.i,
            0,
            cginfo,
            rect_x,
            rect_y,
            i64::from(hover),
            i64::from(click),
        ],
        layer_key: inp.layer_key.clone(),
        write_mouse_l,
    })
}

/// Read-only store precheck + gather for MOUSECHECK.  Every required local and
/// array shape is validated up front; any missing/wrong-typed/short array or
/// out-of-range index returns `None` before anything is mutated.  Sysvars
/// (`_MOUSE_X/_Y/_L`) are filled in by `Vm::gather_mousecheck_inputs`.
fn read_mousecheck_store(
    store: &VariableStore,
    roles: &MouseCheckRoles,
    i: i64,
    pint2: i64,
    onmouse2_slot: u8,
    onmouse_slot: u8,
) -> Option<MouseCheckInputs> {
    // All [401] arrays are indexed by i; the bytecode's own domain is 0..401.
    if !(0..401).contains(&i) {
        return None;
    }
    let iu = i as usize;
    // First call: the 7 INT + 1 STR locals have not been declared yet.
    for &id in &roles.int_locals {
        if !is_int_scalar(store.shape(at(id))) {
            return None;
        }
    }
    if !is_str_scalar(store.shape(at_str(roles.str_local))) {
        return None;
    }
    let int_1d = |id: u16, min_len: usize| -> Option<()> {
        match store.shape(at(id)) {
            Some((ElemType::Int, dims)) if dims.len() == 1 && dims[0] >= min_len => Some(()),
            _ => None,
        }
    };
    let str_1d = |id: u16, min_len: usize| -> Option<()> {
        match store.shape(at_str(id)) {
            Some((ElemType::Str, dims)) if dims.len() == 1 && dims[0] >= min_len => Some(()),
            _ => None,
        }
    };
    int_1d(roles.group_origin_x, 257)?;
    int_1d(roles.group_origin_y, 257)?;
    for &id in &[
        roles.group_id,
        roles.btn_x,
        roles.btn_y,
        roles.offset_x,
        roles.offset_y,
        roles.size_w,
        roles.size_h,
        roles.threshold,
        roles.consume,
        roles.btflag,
    ] {
        int_1d(id, 401)?;
    }
    str_1d(roles.mask_key, 401)?;
    str_1d(roles.layer_key, 401)?;
    let (anim_rows, anim_cols) = store.int_2d_dims(at(roles.anim_frames))?;
    if anim_rows < 401 || anim_cols < 6 {
        return None;
    }
    if !is_int_scalar(store.shape(at(roles.screen_sx)))
        || !is_int_scalar(store.shape(at(roles.screen_sy)))
    {
        return None;
    }

    let group = store.int_at(at(roles.group_id), i)?;
    if !(0..257).contains(&group) {
        return None;
    }
    let mask_value = match store.read(at_str(roles.mask_key), &[i]) {
        Ok(Value::Str(bytes)) => bytes,
        _ => return None,
    };
    let layer_key = match store.read(at_str(roles.layer_key), &[i]) {
        Ok(Value::Str(bytes)) => bytes,
        _ => return None,
    };

    let inp = MouseCheckInputs {
        i,
        pint2,
        // Sysvars are filled by the Vm wrapper.
        mouse_x: 0,
        mouse_y: 0,
        mouse_l: 0,
        screen_sx: store.scalar_int(at(roles.screen_sx))?,
        screen_sy: store.scalar_int(at(roles.screen_sy))?,
        group_x: store.int_at(at(roles.group_origin_x), group)?,
        group_y: store.int_at(at(roles.group_origin_y), group)?,
        btn_x: store.int_at(at(roles.btn_x), i)?,
        btn_y: store.int_at(at(roles.btn_y), i)?,
        offset_x: store.int_at(at(roles.offset_x), i)?,
        offset_y: store.int_at(at(roles.offset_y), i)?,
        size_w: store.int_at(at(roles.size_w), i)?,
        size_h: store.int_at(at(roles.size_h), i)?,
        threshold: store.int_at(at(roles.threshold), i)?,
        consume: store.int_at(at(roles.consume), i)?,
        btflag: store.int_at(at(roles.btflag), i)?,
        is_mask: !mask_value.is_empty(),
        anim_off: store.int_2d_get(at(roles.anim_frames), iu, 0)?,
        anim_mask: store.int_2d_get(at(roles.anim_frames), iu, 5)?,
        layer_key,
        onmouse2_slot,
        onmouse_slot,
    };
    Some(inp)
}

/// Exact translation of `es.BT.KEYCHECK` pc2755..2826.  Returns `None` for
/// every path that must fall back to the interpreter (out-of-shape arrays,
/// invalid combo length, zero power divisor, overflow).  The caller commits
/// only after this function returns `Some`.
fn compute_keycheck_plan<F>(
    inp: &KeyCheckInputs,
    mut get_inp: F,
) -> Option<KeyCheckPlan>
where
    F: FnMut(i64) -> Option<i64>,
{
    let mut loc = [0i64; 9];
    loc[0] = inp.i;
    loc[7] = inp.fullscreen;
    loc[8] = inp.fullscreen2;

    // `_KEY_ALT>0`: after WINDOWINFO the original GOes to LEnd and returns 0,0.
    if inp.key_alt > 0 {
        return Some(KeyCheckPlan {
            locals: loc,
            writes: [0; 4],
            write_count: 0,
        });
    }

    // Guard all inner-loop bounds before any use (also re-checked in the loop).
    // `lens` is zero-filled when group1 is gate-false; `powers` is only read
    // by the group1 path and therefore checked lazily inside that branch.
    if inp.lens.iter().any(|&l| !(0..=4).contains(&l)) {
        return None;
    }

    if inp.bind1[0] > 0 {
        if inp.powers.iter().any(|&p| p == 0) {
            return None;
        }
        for col in 1..=8usize {
            loc[1] = col as i64;
            loc[2] = 0;
            loc[4] = 0;
            let len = inp.lens[col - 1];
            let packed = inp.bind1[col - 1];
            for j in 1..=len {
                let power = inp.powers[(j - 1) as usize];
                let code = packed.checked_div(power)? & 0xffff;
                loc[3] = code;
                if code == inp.mouse_codes[0]
                    || code == inp.mouse_codes[1]
                    || code == inp.mouse_codes[2]
                {
                    if inp.fullscreen == 0 && inp.fullscreen2 == 0 {
                        let in_bounds = inp.mouse_x >= 0
                            && inp.mouse_x < inp.screen_sx
                            && inp.mouse_y >= 0
                            && inp.mouse_y < inp.screen_sy;
                        if !in_bounds && inp.config_portal != 1 {
                            // LOOPCONTINUE: skip this key; @1527 and @1529 unchanged.
                            continue;
                        }
                    }
                    loc[4] = 1;
                }
                let v = get_inp(code)?;
                if j == len {
                    if inp.btflag == 0 {
                        if v == 1 {
                            loc[2] += 1;
                        }
                    } else if v > 0 {
                        loc[2] += 1;
                    }
                } else if v > 0 {
                    loc[2] += 1;
                }
            }
            if loc[2] > 0 && loc[2] == len {
                loc[5] = col as i64;
                loc[6] = loc[4];
            }
        }
    }

    if inp.bind2[0] > 0 {
        for col in 1..=8usize {
            let code = inp.bind2[col - 1];
            let v = get_inp(code)?;
            if v > 0 {
                loc[5] = 10 + col as i64;
                // group2 never overwrites @1531.
            }
        }
    }

    let mut writes = [0i64; 4];
    let mut write_count = 0usize;
    if loc[5] != 0 {
        if loc[5] < 10 {
            let col = loc[5] as usize;
            let len = inp.lens[col - 1];
            let packed = inp.bind1[col - 1];
            for j in 1..=len {
                let power = inp.powers[(j - 1) as usize];
                let code = packed.checked_div(power)? & 0xffff;
                if write_count >= writes.len() {
                    return None;
                }
                writes[write_count] = code;
                write_count += 1;
            }
        }
    } else {
        loc[5] = 0;
    }
    if loc[5] > 0 {
        loc[5] = 2;
        if loc[6] != 0 {
            loc[5] = 1;
        }
    }

    Some(KeyCheckPlan {
        locals: loc,
        writes,
        write_count,
    })
}

#[derive(Clone, Debug)]
enum ShadowPlan {
    KeyCheck {
        plan: KeyCheckPlan,
        roles: KeyCheckRoles,
    },
    MouseCheck {
        plan: MouseCheckPlan,
        roles: MouseCheckRoles,
    },
}

pub(crate) struct ShadowPending {
    work: &'static str,
    script_id: u32,
    exit_pc: u32,
    frame: u64,
    plan: ShadowPlan,
    /// Store generation before entry. Every mutating VariableStore call is
    /// traced while shadow is active; trace count + trace targets must match
    /// this delta, proving no untracked/extra store write happened.
    generation_before: u64,
    input_before: crate::input::InputState,
    frames: usize,
    ifs: usize,
    loops: usize,
    lc: u16,
    lc_before: Option<i64>,
}

/// Common identity fields of a content-addressed function binding.
pub(crate) trait NativeBinding {
    fn work(&self) -> &'static str;
    fn label(&self) -> &'static str;
    fn script_fp(&self) -> u64;
    fn body_fp(&self) -> u64;
    fn version(&self) -> u32;
    fn groups(&self) -> usize;
    fn entry_pc(&self) -> u32;
    fn exit_pc(&self) -> u32;
}

impl NativeBinding for KeyCheckBinding {
    fn work(&self) -> &'static str {
        self.work
    }
    fn label(&self) -> &'static str {
        self.label
    }
    fn script_fp(&self) -> u64 {
        self.script_fp
    }
    fn body_fp(&self) -> u64 {
        self.body_fp
    }
    fn version(&self) -> u32 {
        self.version
    }
    fn groups(&self) -> usize {
        self.groups
    }
    fn entry_pc(&self) -> u32 {
        self.entry_pc
    }
    fn exit_pc(&self) -> u32 {
        self.exit_pc
    }
}

impl NativeBinding for MouseCheckBinding {
    fn work(&self) -> &'static str {
        self.work
    }
    fn label(&self) -> &'static str {
        self.label
    }
    fn script_fp(&self) -> u64 {
        self.script_fp
    }
    fn body_fp(&self) -> u64 {
        self.body_fp
    }
    fn version(&self) -> u32 {
        self.version
    }
    fn groups(&self) -> usize {
        self.groups
    }
    fn entry_pc(&self) -> u32 {
        self.entry_pc
    }
    fn exit_pc(&self) -> u32 {
        self.exit_pc
    }
}

impl NativeBinding for Xyref3Binding {
    fn work(&self) -> &'static str {
        self.work
    }
    fn label(&self) -> &'static str {
        self.label
    }
    fn script_fp(&self) -> u64 {
        self.script_fp
    }
    fn body_fp(&self) -> u64 {
        self.body_fp
    }
    fn version(&self) -> u32 {
        self.version
    }
    fn groups(&self) -> usize {
        self.groups
    }
    fn entry_pc(&self) -> u32 {
        self.entry_pc
    }
    fn exit_pc(&self) -> u32 {
        self.exit_pc
    }
}

/// Human-readable first difference between the interpreter's `InputState`
/// and the state expected from the native plan (`InputState` itself derives
/// `PartialEq`; this helper only improves mismatch diagnostics).
fn describe_input_mismatch(
    actual: &crate::input::InputState,
    expected: &crate::input::InputState,
) -> String {
    let mut codes: BTreeSet<u16> = BTreeSet::new();
    codes.extend(actual.counter_codes());
    codes.extend(expected.counter_codes());
    for code in codes {
        let a = actual.counter_code(i64::from(code));
        let e = expected.counter_code(i64::from(code));
        if a != e {
            return format!("input counter code={code} actual={a} expected={e}");
        }
    }
    if actual.keylast() != expected.keylast() {
        return format!(
            "keylast actual={} expected={}",
            actual.keylast(),
            expected.keylast()
        );
    }
    if actual.mouselast() != expected.mouselast() {
        return format!(
            "mouselast actual={} expected={}",
            actual.mouselast(),
            expected.mouselast()
        );
    }
    if actual.cursor() != expected.cursor() {
        return format!(
            "cursor actual={:?} expected={:?}",
            actual.cursor(),
            expected.cursor()
        );
    }
    "InputState differs outside counters/keylast/mouselast/cursor \
     (down flag, settings, cache or snapshot)"
        .to_string()
}

/// One CG event observed while an XYREF3 shadow window is open.  Captured at
/// `emit_domain_borrowed` BEFORE the host applies it, so the interpreter's
/// real side effects and event arguments are unchanged.
pub(crate) struct Xyref3ObservedCg {
    script: u32,
    pc: u32,
    frame: u64,
    name: String,
    args: Vec<ArgValue>,
}

/// Shadow state for one in-flight `es.BT.XYREF3` call: the native plan is
/// computed read-only at entry, the interpreter runs the body (emitting the
/// CG events, which `capture_xyref3_shadow` records), and at the exit pc the
/// observed sequence and final state are compared against the plan.
pub(crate) struct Xyref3ShadowPending {
    work: &'static str,
    script_id: u32,
    exit_pc: u32,
    frame: u64,
    plan: Xyref3Plan,
    /// Copied binding (Copy) so the pending state owns no borrow.
    binding: Xyref3Binding,
    generation_before: u64,
    frames: usize,
    base_a: u8,
    if_before: Vec<super::IfFrame>,
    loops_before: Vec<super::LoopFrame>,
    lc_before: Option<i64>,
    observed: Vec<Xyref3ObservedCg>,
}

impl Vm {
    #[inline]
    fn native_enabled_mask(&self) -> bool {
        self.native_cfg.active()
    }

    #[inline]
    fn read_int_sys(&self, st: &ExecState, id: u16, indices: &[i64]) -> Option<i64> {
        match self.read_var(st, at(id), indices) {
            Ok(Value::Int(v)) => Some(v),
            _ => None,
        }
    }

    /// Validate whole-script + body fingerprints for one binding.  Cached per
    /// `(script_id, kind, binding_index)`; a changed content never matches.
    fn native_identity_matches<B: NativeBinding>(
        &mut self,
        script_id: u32,
        kind: NativeKind,
        binding_index: usize,
        b: &B,
    ) -> bool {
        let key = (script_id, kind as u8, binding_index as u32);
        if let Some(&(whole, body)) = self.native_identity.get(&key) {
            return whole == b.script_fp() && body == b.body_fp();
        }
        let (whole, body, version, groups) = {
            let Some(script) = self.tables.script(script_id) else {
                return false;
            };
            // Cheap header prefilter first: pc=1 occurs in many unrelated
            // scripts; do not hash their whole bodies when version/count
            // cannot match any registered binding.
            if script.version != b.version() || script.group_count() != b.groups() {
                return false;
            }
            (
                super::fastpath::script_fingerprint(script),
                body_fingerprint(script, b.entry_pc(), b.exit_pc()),
                script.version,
                script.group_count(),
            )
        };
        let ok = version == b.version()
            && groups == b.groups()
            && whole == b.script_fp()
            && body == b.body_fp();
        self.native_identity.insert(key, (whole, body));
        if self.native_cfg.debug && ok {
            eprintln!(
                "[native] identity work={} label={} script={} entry_pc={} whole=0x{whole:016x} body=0x{body:016x}",
                b.work(),
                b.label(),
                script_id,
                b.entry_pc()
            );
        } else if self.native_cfg.debug && !ok {
            eprintln!(
                "[native] identity-mismatch work={} script={} entry_pc={} got_whole=0x{whole:016x} got_body=0x{body:016x}",
                b.work(),
                script_id,
                b.entry_pc()
            );
        }
        ok
    }

    fn read_window_flags(&mut self, b: &KeyCheckBinding) -> Option<(i64, i64)> {
        let mut host = self.graphics_host.take()?;
        let q1 = host.query(
            "WINDOWINFO",
            &[
                ArgValue::new(0, Value::Int(0)),
                ArgValue::new(b.fullscreen_slot, Value::Int(1)),
            ],
        );
        let q2 = host.query(
            "WINDOWINFO",
            &[
                ArgValue::new(0, Value::Int(0)),
                ArgValue::new(b.fullscreen2_slot, Value::Int(1)),
            ],
        );
        self.graphics_host = Some(host);
        let a = match q1 {
            Ok(Value::Int(v)) => v,
            _ => return None,
        };
        let c = match q2 {
            Ok(Value::Int(v)) => v,
            _ => return None,
        };
        Some((a, c))
    }

    /// Read-only gather.  Every shape/read failure returns `None`; nothing in
    /// the store, input state, stack or pc is touched.  Reads are lazy: the
    /// common gate-false call only reads the two gate columns and key-alt,
    /// while powers/mouse/config/btflag are touched only when group1 is live.
    fn gather_keycheck_inputs(
        &self,
        st: &ExecState,
        roles: &KeyCheckRoles,
    ) -> Option<KeyCheckInputs> {
        let i = match st.frames.last().and_then(|f| f.args[0].clone()) {
            Some(Value::Int(v)) => v,
            _ => return None,
        };
        let iu = usize::try_from(i).ok()?;
        for id in roles.locals {
            if !is_int_scalar(self.store.shape(at(id))) {
                return None;
            }
        }
        let (rows1, cols1) = self.store.int_2d_dims(at(roles.bind1))?;
        let (rows2, cols2) = self.store.int_2d_dims(at(roles.bind2))?;
        if rows1 <= iu || cols1 < 8 || rows2 <= iu || cols2 < 8 {
            return None;
        }
        let mut inp = KeyCheckInputs::default();
        inp.i = i;
        inp.bind1[0] = self.store.int_2d_get(at(roles.bind1), iu, 0)?;
        inp.bind2[0] = self.store.int_2d_get(at(roles.bind2), iu, 0)?;
        inp.key_alt = self.read_int_sys(st, roles.key_alt, &[])?;
        if inp.key_alt > 0 {
            // Alt early exit: no binding/power/mouse reads in the interpreter.
            return Some(inp);
        }

        if inp.bind1[0] > 0 {
            let (rows3, cols3) = self.store.int_2d_dims(at(roles.combo_len))?;
            if rows3 <= iu || cols3 < 8 {
                return None;
            }
            let btflag_len = self.store.int_array_len(at(roles.btflag))?;
            if btflag_len <= iu {
                return None;
            }
            let powers_len = self.store.int_array_len(at(roles.powers))?;
            if powers_len < 49 {
                return None;
            }
            let (cfg_rows, cfg_cols) = self.store.int_2d_dims(at(roles.config))?;
            if cfg_rows < 142 || cfg_cols < 3 {
                return None;
            }
            for col in 0..8 {
                inp.bind1[col] = self.store.int_2d_get(at(roles.bind1), iu, col)?;
                inp.lens[col] = self.store.int_2d_get(at(roles.combo_len), iu, col)?;
            }
            if inp.lens.iter().any(|&l| !(0..=4).contains(&l)) {
                return None;
            }
            inp.powers = [
                self.store.int_at(at(roles.powers), 0)?,
                self.store.int_at(at(roles.powers), 16)?,
                self.store.int_at(at(roles.powers), 32)?,
                self.store.int_at(at(roles.powers), 48)?,
            ];
            if inp.powers.iter().any(|&p| p == 0) {
                return None;
            }
            inp.btflag = self.store.int_at(at(roles.btflag), i)?;
            inp.screen_sx = self.store.scalar_int(at(roles.screen_sx))?;
            inp.screen_sy = self.store.scalar_int(at(roles.screen_sy))?;
            inp.config_portal = self.store.int_2d_get(at(roles.config), 141, 2)?;
            inp.mouse_x = self.read_int_sys(st, roles.mouse_x, &[])?;
            inp.mouse_y = self.read_int_sys(st, roles.mouse_y, &[])?;
            inp.mouse_codes = [
                self.read_int_sys(st, roles.code_mouse_l, &[])?,
                self.read_int_sys(st, roles.code_mouse_r, &[])?,
                self.read_int_sys(st, roles.code_mouse_m, &[])?,
            ];
        }
        if inp.bind2[0] > 0 {
            for col in 0..8 {
                inp.bind2[col] = self.store.int_2d_get(at(roles.bind2), iu, col)?;
            }
        }
        Some(inp)
    }

    /// Read-only MOUSECHECK gather: store precheck (`read_mousecheck_store`)
    /// plus `_MOUSE_X`, `_MOUSE_Y`, `_MOUSE_L` from the same `InputState` the
    /// interpreter reads.  `_PINT(2)` missing/zero is accepted; any other
    /// present value makes us fall back (Summer never passes it).
    fn gather_mousecheck_inputs(
        &self,
        st: &ExecState,
        b: &MouseCheckBinding,
    ) -> Option<MouseCheckInputs> {
        let i = match st.frames.last().and_then(|f| f.args[0].as_ref()) {
            Some(Value::Int(v)) => *v,
            _ => return None,
        };
        let pint2 = match st.frames.last().and_then(|f| f.args[1].as_ref()) {
            None => 0i64,
            Some(Value::Int(0)) => 0i64,
            _ => return None,
        };
        let mut inp = read_mousecheck_store(
            &self.store,
            &b.roles,
            i,
            pint2,
            b.onmouse2_slot,
            b.onmouse_slot,
        )?;
        inp.mouse_x = self.read_int_sys(st, b.roles.mouse_x, &[])?;
        inp.mouse_y = self.read_int_sys(st, b.roles.mouse_y, &[])?;
        inp.mouse_l = self.read_int_sys(st, b.roles.mouse_l, &[])?;
        Some(inp)
    }

    /// Raw, read-only `CGINFO` query used by native MOUSECHECK.  The host is
    /// taken and always restored.  Any `Err`, non-`Int` answer or missing host
    /// returns `None`, making the plan fall back to the interpreter (which owns
    /// the MFILE asset-size retry and the diagnostics path).
    fn query_mousecheck_cginfo(
        &mut self,
        b: &MouseCheckBinding,
        q: MouseCheckQuery,
    ) -> Option<i64> {
        let mut host = self.graphics_host.take()?;
        let result = host.query(
            "CGINFO",
            &[
                ArgValue::new(b.id_slot, Value::Str(q.name)),
                ArgValue::new(q.slot, Value::Int(1)),
            ],
        );
        self.graphics_host = Some(host);
        match result {
            Ok(Value::Int(v)) => Some(v),
            _ => None,
        }
    }

    fn note_native_fallback(&mut self, shadow: bool, why: &str) {
        self.native_stats.fallbacks = self.native_stats.fallbacks.saturating_add(1);
        if shadow {
            self.native_stats.shadow_fallbacks =
                self.native_stats.shadow_fallbacks.saturating_add(1);
        }
        if self.native_cfg.debug && self.native_stats.fallbacks <= 3 {
            eprintln!("[native] fallback ({why}) shadow={shadow}");
        }
    }

    fn make_shadow_pending(
        &mut self,
        st: &ExecState,
        work: &'static str,
        exit_pc: u32,
        lc: u16,
        plan: ShadowPlan,
    ) -> ShadowPending {
        let lc_before = self.read_int_sys(st, lc, &[]);
        let generation_before = self.store.generation();
        self.store.trace_start();
        ShadowPending {
            work,
            script_id: st.script_id,
            exit_pc,
            frame: self.frame,
            plan,
            generation_before,
            input_before: self.input().clone(),
            frames: st.frames.len(),
            ifs: st.if_stack.len(),
            loops: st.loops.len(),
            lc,
            lc_before,
        }
    }

    /// Content-identity check for a XYREF3/XYREF2 binding.  Uses its own
    /// `NativeKind` cache slot, so it can never collide with KEYCHECK or
    /// MOUSECHECK entries (all Summer tables have binding index 0).  Also verifies the raw CG window layout (two windows; name
    /// kind 0, Y kind 5; no compound-offset high byte) so a binding/data
    /// mismatch can never emit a differently-shaped event.
    fn native_identity_matches_xyref3(
        &mut self,
        script_id: u32,
        binding_index: usize,
        b: &Xyref3Binding,
    ) -> bool {
        let kind = if b.bit == FN_XYREF3 {
            NativeKind::Xyref3
        } else {
            NativeKind::Xyref2
        };
        let key = (script_id, kind as u8, binding_index as u32);
        if let Some(&(whole, body)) = self.native_identity.get(&key) {
            return whole == b.script_fp && body == b.body_fp;
        }
        let (whole, body, version, groups, windows_ok) = {
            let Some(script) = self.tables.script(script_id) else {
                return false;
            };
            if script.version != b.version || script.group_count() != b.groups {
                return false;
            }
            let windows_ok = b.cg_pcs.iter().all(|&pc| {
                let pc = pc as usize;
                if pc >= script.group_count() {
                    return false;
                }
                let ws = script.group_windows(pc);
                let base_ok = ws.first().map_or(false, |w| {
                    w.kind == b.cg_name_kind && (w.slot >> 8) == 0
                });
                match b.cg_x_kind {
                    Some(xk) => {
                        ws.len() == 3
                            && base_ok
                            && ws[1].kind == xk
                            && (ws[1].slot >> 8) == 0
                            && ws[2].kind == b.cg_y_kind
                            && (ws[2].slot >> 8) == 0
                    }
                    None => {
                        ws.len() == 2
                            && base_ok
                            && ws[1].kind == b.cg_y_kind
                            && (ws[1].slot >> 8) == 0
                    }
                }
            });
            (
                super::fastpath::script_fingerprint(script),
                body_fingerprint(script, b.entry_pc, b.exit_pc),
                script.version,
                script.group_count(),
                windows_ok,
            )
        };
        let ok = version == b.version
            && groups == b.groups
            && whole == b.script_fp
            && body == b.body_fp
            && windows_ok;
        // Only cache the fingerprint once the CG window layout was also
        // verified: a cache hit skips the layout check.
        if windows_ok {
            self.native_identity.insert(key, (whole, body));
        }
        if self.native_cfg.debug && ok {
            eprintln!(
                "[native] identity work={} label={} script={} entry_pc={} whole=0x{whole:016x} body=0x{body:016x}",
                b.work, b.label, script_id, b.entry_pc
            );
        } else if self.native_cfg.debug && !ok {
            eprintln!(
                "[native] identity-mismatch work={} script={} entry_pc={} got_whole=0x{whole:016x} got_body=0x{body:016x} windows_ok={windows_ok}",
                b.work, script_id, b.entry_pc
            );
        }
        ok
    }

    /// Read-only gather for XYREF3: `_PINT(1)` argument (missing = 0, like
    /// sysvar `_PINT`), the trailing `IF @113` read, then store shapes.
    /// Nothing is written and no diagnostic is emitted; any failure -> None.
    fn gather_xyref3_inputs(&self, st: &ExecState, roles: &Xyref3Roles) -> Option<Xyref3Inputs> {
        let i = match st.frames.last().and_then(|f| f.args[0].as_ref()) {
            Some(Value::Int(v)) => *v,
            Some(_) => return None,
            // sysvar `_PINT`: unwrap_or(Value::Int(0)).
            None => 0,
        };
        // pc3268 `IF @113` (empty body).  The interpreter reads the sysvar
        // (`_DXMODE`, INT) and only proceeds when the read succeeds with a
        // numeric truthy value; a failing/odd read (which could report a
        // diagnostic or take an error path) falls back to it.
        match self.read_var(st, at(roles.if_tail), &[]) {
            Ok(Value::Int(_)) | Ok(Value::Float(_)) => {}
            _ => return None,
        }
        read_xyref3_store(&self.store, roles, i)
    }

    fn make_xyref3_shadow_pending(
        &mut self,
        st: &ExecState,
        b: &Xyref3Binding,
        plan: Xyref3Plan,
    ) -> Xyref3ShadowPending {
        let lc_before = self.read_int_sys(st, b.roles.lc, &[]);
        let generation_before = self.store.generation();
        self.store.trace_start();
        Xyref3ShadowPending {
            work: b.work,
            script_id: st.script_id,
            exit_pc: b.exit_pc,
            frame: self.frame,
            plan,
            binding: *b,
            generation_before,
            frames: st.frames.len(),
            base_a: st.base_a,
            if_before: st.if_stack.clone(),
            loops_before: st.loops.clone(),
            lc_before,
            observed: Vec::new(),
        }
    }

    /// Compare the interpreter's CG events + final state at the exit pc with
    /// the native plan.  Shadow mode never applies the plan, so the only
    /// observable difference would be a mismatch found here.
    fn compare_xyref3_shadow(
        &mut self,
        st: &ExecState,
        p: &Xyref3ShadowPending,
    ) -> Result<(), String> {
        let traces = self.store.trace_finish();
        let generation_delta = self.store.generation().wrapping_sub(p.generation_before);
        let b = &p.binding;
        let roles = &b.roles;
        // 1) Exact store write sequence: XYREF3 @1610,$1611,@1612; XYREF2
        //    adds @1615 between the key and Y (@1613,$1614,@1615,@1616).
        // `op_declare` on an existing same-shape scalar does one reset/bump, so
        // the interpreter must produce exactly these three traced writes.
        let mut want_trace = vec![at(roles.local_i), at_str(roles.local_key)];
        if roles.has_x {
            want_trace.push(at(roles.local_x));
        }
        want_trace.push(at(roles.local_y));
        if traces.as_slice() != want_trace.as_slice() {
            return Err(format!(
                "store write trace {:?} != expected {:?} (generation delta {generation_delta})",
                traces, want_trace
            ));
        }
        if traces.len() as u64 != generation_delta {
            return Err(format!(
                "store write trace count {} != generation delta {generation_delta}",
                traces.len()
            ));
        }
        // 2) Local values.
        let actual_i = self.store.scalar_int(at(roles.local_i));
        if actual_i != Some(p.plan.i) {
            return Err(format!(
                "local @{} actual={actual_i:?} expected={}",
                roles.local_i, p.plan.i
            ));
        }
        let actual_key = match self.store.read(at_str(roles.local_key), &[]) {
            Ok(Value::Str(bytes)) => Some(bytes),
            _ => None,
        };
        if actual_key.as_deref() != Some(p.plan.key.as_slice()) {
            return Err(format!(
                "local ${} actual={:?} expected={:?}",
                roles.local_key,
                actual_key.as_ref().map(|k| String::from_utf8_lossy(k)),
                String::from_utf8_lossy(&p.plan.key)
            ));
        }
        if roles.has_x {
            let actual_x = self.store.scalar_int(at(roles.local_x));
            if actual_x != p.plan.x {
                return Err(format!(
                    "local @{} actual={actual_x:?} expected={:?}",
                    roles.local_x, p.plan.x
                ));
            }
        }
        let actual_y = self.store.scalar_int(at(roles.local_y));
        if actual_y != Some(p.plan.y) {
            return Err(format!(
                "local @{} actual={actual_y:?} expected={}",
                roles.local_y, p.plan.y
            ));
        }
        // 3) Emitted CG sequence: count, script/pc/frame, name, and args
        //    (XYREF3: name,Y; XYREF2: name,X,Y).
        if p.observed.len() != p.plan.cgs.len() {
            return Err(format!(
                "CG count actual={} expected={}",
                p.observed.len(),
                p.plan.cgs.len()
            ));
        }
        for (idx, (obs, cg)) in p.observed.iter().zip(p.plan.cgs.iter()).enumerate() {
            let want_pc = b.cg_pcs[cg.state as usize];
            if obs.script != p.script_id || obs.pc != want_pc || obs.frame != p.frame {
                return Err(format!(
                    "cg[{idx}] at script={} pc={} frame={}, expected script={} pc={} frame={} (state={} @48={})",
                    obs.script,
                    obs.pc,
                    obs.frame,
                    p.script_id,
                    want_pc,
                    p.frame,
                    cg.state,
                    cg.counter
                ));
            }
            if obs.name != "CG" {
                return Err(format!("cg[{idx}] name={:?}, expected CG", obs.name));
            }
            let mut want_args =
                vec![ArgValue::new(b.cg_name_kind, Value::Str(cg.name.clone()))];
            if let Some(xk) = b.cg_x_kind {
                let Some(xv) = cg.x else {
                    return Err(format!("cg[{idx}] missing X for binding {}", b.label));
                };
                want_args.push(ArgValue::new(xk, Value::Int(xv)));
            }
            want_args.push(ArgValue::new(b.cg_y_kind, Value::Int(cg.y)));
            if obs.args.as_slice() != want_args.as_slice() {
                return Err(format!(
                    "cg[{idx}] args actual={:?} expected={:?} (state={} @48={})",
                    obs.args, want_args, cg.state, cg.counter
                ));
            }
        }
        // 4) Block/loop/return-visible state: stacks back to entry, base_a
        // unchanged, @48 (_LC) restored to the caller's loop counter.
        if st.frames.len() != p.frames {
            return Err(format!(
                "frames depth actual={} expected={}",
                st.frames.len(),
                p.frames
            ));
        }
        if st.base_a != p.base_a {
            return Err(format!(
                "base_a actual={} expected={}",
                st.base_a, p.base_a
            ));
        }
        if st.if_stack != p.if_before {
            return Err(format!(
                "if stack actual={:?} expected={:?}",
                st.if_stack, p.if_before
            ));
        }
        if st.loops != p.loops_before {
            return Err(format!(
                "loop stack actual={:?} expected={:?}",
                st.loops, p.loops_before
            ));
        }
        if let Some(lc) = p.lc_before {
            let actual = self.read_int_sys(st, roles.lc, &[]);
            if actual != Some(lc) {
                return Err(format!(
                    "@48(_LC) actual={actual:?} expected={lc} after loops popped"
                ));
            }
        }
        Ok(())
    }

    fn resolve_xyref3_shadow_pending(&mut self, st: &ExecState, cmd: &Cmd) {
        let Some(p) = self.native_xyref3_pending.as_ref() else {
            return;
        };
        if self.frame != p.frame {
            self.native_stats.shadow_unresolved =
                self.native_stats.shadow_unresolved.saturating_add(1);
            let _ = self.store.trace_finish();
            self.native_xyref3_pending = None;
            return;
        }
        if st.script_id != p.script_id || cmd.pc != p.exit_pc {
            return;
        }
        let p = self.native_xyref3_pending.take().unwrap();
        match self.compare_xyref3_shadow(st, &p) {
            Ok(()) => {
                self.native_stats.shadow_ok = self.native_stats.shadow_ok.saturating_add(1);
                self.native_stats.shadow_cgs = self
                    .native_stats
                    .shadow_cgs
                    .saturating_add(p.plan.cgs.len() as u64);
                if self.native_cfg.debug && self.native_stats.shadow_ok <= 3 {
                    eprintln!(
                        "[native] xyref3 shadow ok work={} script={} exit_pc={} cgs={} shadow_ok={}",
                        p.work,
                        p.script_id,
                        p.exit_pc,
                        p.plan.cgs.len(),
                        self.native_stats.shadow_ok
                    );
                }
            }
            Err(why) => {
                self.native_stats.shadow_mismatches =
                    self.native_stats.shadow_mismatches.saturating_add(1);
                if self.native_stats.first_mismatch.is_none() {
                    self.native_stats.first_mismatch = Some(format!(
                        "work={} script={} exit={} {why}",
                        p.work, p.script_id, p.exit_pc
                    ));
                }
                eprintln!(
                    "[native] SHADOW MISMATCH work={} script={} exit_pc={} {why}",
                    p.work, p.script_id, p.exit_pc
                );
            }
        }
    }

    /// Capture a DomainCall emitted while an XYREF3 shadow window is open.
    /// Called from `emit_domain_borrowed` before the host applies anything;
    /// this only records clones for comparison and never alters the event.
    pub(crate) fn capture_xyref3_shadow(
        &mut self,
        domain: crate::event::Domain,
        name: &str,
        args: &[ArgValue],
    ) {
        if domain != crate::event::Domain::Graphics || name != "CG" {
            return;
        }
        if let Some(p) = self.native_xyref3_pending.as_mut() {
            p.observed.push(Xyref3ObservedCg {
                script: self.cur_script,
                pc: self.cur_pc,
                frame: self.frame,
                name: name.to_string(),
                args: args.to_vec(),
            });
        }
    }

    /// Commit a prechecked XYREF3 plan.  Writes the three locals in bytecode
    /// order, emits every CG through the normal `emit_domain_borrowed` path
    /// (so GfxHost/GfxState apply, diagnostics and event queueing are
    /// identical to the interpreter), then leaves the original RETURN at
    /// exit_pc to the interpreter (GOSUB frame pop / ret flags untouched).
    fn commit_xyref3(
        &mut self,
        st: &mut ExecState,
        b: &Xyref3Binding,
        plan: &Xyref3Plan,
    ) -> bool {
        let roles = &b.roles;
        // Re-check the local shapes before the first write so a commit can
        // never half-apply (XYREF3: 3 locals; XYREF2: 4 incl. @local_x).
        if !is_int_scalar(self.store.shape(at(roles.local_i)))
            || !is_str_scalar(self.store.shape(at_str(roles.local_key)))
            || !is_int_scalar(self.store.shape(at(roles.local_y)))
            || (roles.has_x && !is_int_scalar(self.store.shape(at(roles.local_x))))
        {
            return false;
        }
        if !self.store.set_int_scalar(at(roles.local_i), plan.i) {
            return false;
        }
        if self
            .store
            .write(
                at_str(roles.local_key),
                &[],
                &Value::Str(plan.key.clone()),
            )
            .is_err()
        {
            return false;
        }
        if roles.has_x {
            let Some(x) = plan.x else { return false };
            if !self.store.set_int_scalar(at(roles.local_x), x) {
                return false;
            }
        }
        if !self.store.set_int_scalar(at(roles.local_y), plan.y) {
            return false;
        }
        for cg in &plan.cgs {
            let pc = b.cg_pcs[cg.state as usize];
            // Same `cur_script`/`cur_pc` the interpreter would expose to the
            // host/event layer for this CG command.
            self.cur_script = st.script_id;
            self.cur_pc = pc;
            let mut args =
                vec![ArgValue::new(b.cg_name_kind, Value::Str(cg.name.clone()))];
            if let Some(xk) = b.cg_x_kind {
                let Some(xv) = cg.x else { return false };
                args.push(ArgValue::new(xk, Value::Int(xv)));
            }
            args.push(ArgValue::new(b.cg_y_kind, Value::Int(cg.y)));
            self.emit_domain_borrowed(crate::event::Domain::Graphics, "CG", args);
        }
        st.pc = b.exit_pc;
        true
    }

    /// Compare the interpreter's state at the exit pc with the native plan.
    fn compare_shadow(
        &mut self,
        st: &ExecState,
        p: &ShadowPending,
    ) -> Result<(), String> {
        let traces = self.store.trace_finish();
        let generation_delta = self
            .store
            .generation()
            .wrapping_sub(p.generation_before);
        let mut expected_input = p.input_before.clone();
        match &p.plan {
            ShadowPlan::KeyCheck { plan, roles } => {
                for (k, &id) in roles.locals.iter().enumerate() {
                    let actual = self.store.scalar_int(at(id));
                    if actual != Some(plan.locals[k]) {
                        return Err(format!(
                            "local @{id} actual={actual:?} expected={} (k={k})",
                            plan.locals[k]
                        ));
                    }
                }
                // Every VariableStore mutation bumps generation and, while
                // tracing is active, pushes its VarRef.  If the counts differ
                // some write bypassed the trace; if any target is outside the
                // nine locals it is an extra write.  Together with the locals
                // comparison this is a full store differential proof at
                // O(number of writes), not O(store size).
                if traces.len() as u64 != generation_delta {
                    return Err(format!(
                        "store write trace count {} != generation delta {generation_delta}",
                        traces.len()
                    ));
                }
                for r in &traces {
                    let is_local = r.space == VarSpace::At && roles.locals.contains(&r.id);
                    if !is_local {
                        return Err(format!("unexpected store write target {r:?}"));
                    }
                }
                for &code in &plan.writes[..plan.write_count] {
                    expected_input.set_counter_code(code, 2);
                }
            }
            ShadowPlan::MouseCheck { plan, roles } => {
                // 7 INT locals + the STR local $1539, all compared to the plan.
                for (k, &id) in roles.int_locals.iter().enumerate() {
                    let actual = self.store.scalar_int(at(id));
                    if actual != Some(plan.locals[k]) {
                        return Err(format!(
                            "mouse local @{id} actual={actual:?} expected={} (k={k})",
                            plan.locals[k]
                        ));
                    }
                }
                let actual_key = match self.store.read(at_str(roles.str_local), &[]) {
                    Ok(Value::Str(bytes)) => Some(bytes),
                    _ => None,
                };
                match &actual_key {
                    Some(bytes) if bytes.as_slice() == plan.layer_key.as_slice() => {}
                    other => {
                        return Err(format!(
                            "mouse local ${} actual={other:?} expected={:?}",
                            roles.str_local,
                            String::from_utf8_lossy(&plan.layer_key)
                        ));
                    }
                }
                // Store writes may only target the 7 INT locals or $1539.
                if traces.len() as u64 != generation_delta {
                    return Err(format!(
                        "store write trace count {} != generation delta {generation_delta}",
                        traces.len()
                    ));
                }
                for r in &traces {
                    let is_local = (r.space == VarSpace::At
                        && roles.int_locals.contains(&r.id))
                        || (r.space == VarSpace::Dollar && r.id == roles.str_local);
                    if !is_local {
                        return Err(format!("unexpected store write target {r:?}"));
                    }
                }
                // `_MOUSE_L` lives in `InputState`, never in the store.
                if plan.write_mouse_l {
                    expected_input.set_counter("MOUSE_L", 2);
                }
            }
        }

        // Full `InputState` equality after applying the expected effect
        // (counters + down flags + keylast/mouselast/cursor + settings/snapshots).
        if self.input() != &expected_input {
            return Err(describe_input_mismatch(self.input(), &expected_input));
        }
        if st.frames.len() != p.frames {
            return Err(format!(
                "frames depth actual={} expected={}",
                st.frames.len(),
                p.frames
            ));
        }
        if st.if_stack.len() != p.ifs {
            return Err(format!(
                "if depth actual={} expected={}",
                st.if_stack.len(),
                p.ifs
            ));
        }
        if st.loops.len() != p.loops {
            return Err(format!(
                "loop depth actual={} expected={}",
                st.loops.len(),
                p.loops
            ));
        }
        if let Some(lc) = p.lc_before {
            if self.read_int_sys(st, p.lc, &[]) != Some(lc) {
                return Err("@48(_LC) differs".to_string());
            }
        }
        Ok(())
    }

    fn resolve_shadow_pending(&mut self, st: &ExecState, cmd: &Cmd) {
        let Some(p) = self.native_shadow_pending.as_ref() else {
            return;
        };
        if self.frame != p.frame {
            self.native_stats.shadow_unresolved =
                self.native_stats.shadow_unresolved.saturating_add(1);
            let _ = self.store.trace_finish();
            self.native_shadow_pending = None;
            return;
        }
        if st.script_id != p.script_id || cmd.pc != p.exit_pc {
            return;
        }
        let p = self.native_shadow_pending.take().unwrap();
        match self.compare_shadow(st, &p) {
            Ok(()) => {
                self.native_stats.shadow_ok = self.native_stats.shadow_ok.saturating_add(1);
                if self.native_cfg.debug && self.native_stats.shadow_ok <= 3 {
                    eprintln!(
                        "[native] shadow ok work={} script={} exit_pc={} shadow_ok={}",
                        p.work, p.script_id, p.exit_pc, self.native_stats.shadow_ok
                    );
                }
            }
            Err(why) => {
                self.native_stats.shadow_mismatches =
                    self.native_stats.shadow_mismatches.saturating_add(1);
                if self.native_stats.first_mismatch.is_none() {
                    self.native_stats.first_mismatch = Some(format!(
                        "work={} script={} exit={} {why}",
                        p.work, p.script_id, p.exit_pc
                    ));
                }
                eprintln!(
                    "[native] SHADOW MISMATCH work={} script={} exit_pc={} {why}",
                    p.work, p.script_id, p.exit_pc
                );
            }
        }
    }

    /// Commit a precomputed plan. Only called after every precheck succeeded.
    fn commit_keycheck(
        &mut self,
        st: &mut ExecState,
        b: &KeyCheckBinding,
        plan: &KeyCheckPlan,
    ) -> bool {
        for (k, &id) in b.roles.locals.iter().enumerate() {
            if !self.store.set_int_scalar(at(id), plan.locals[k]) {
                return false;
            }
        }
        for &code in &plan.writes[..plan.write_count] {
            self.input_state_mut().set_counter_code(code, 2);
        }
        st.pc = b.exit_pc;
        true
    }

    /// Commit a precomputed MOUSECHECK plan.  Only called after every precheck
    /// and the read-only host query succeeded.  The store writes are exactly
    /// the 7 INT locals + `$1539`; `_MOUSE_L` goes through `InputState` and is
    /// never written as a store variable.
    fn commit_mousecheck(
        &mut self,
        st: &mut ExecState,
        b: &MouseCheckBinding,
        plan: &MouseCheckPlan,
    ) -> bool {
        for (k, &id) in b.roles.int_locals.iter().enumerate() {
            if !self.store.set_int_scalar(at(id), plan.locals[k]) {
                return false;
            }
        }
        if self
            .store
            .write(
                VarRef::new(VarSpace::Dollar, b.roles.str_local),
                &[],
                &Value::Str(plan.layer_key.clone()),
            )
            .is_err()
        {
            return false;
        }
        if plan.write_mouse_l {
            // Same write path as the interpreter's sysvar LET `@147=2`:
            // button-family counter write, clamped by the physical down flag.
            self.input_state_mut().set_counter("MOUSE_L", 2);
        }
        st.pc = b.exit_pc;
        true
    }

    /// Hook called from `step_one` after the guarded loop fast paths.  Returns
    /// `Some(Continue)` only when the whole entry body (KEYCHECK 2755..2826 /
    /// 1..72; MOUSECHECK 2828..2861; XYREF3 3235..3269; XYREF2 3199..3233)
    /// was executed natively and the original RETURN at the exit pc is next.
    pub(crate) fn try_native_function(
        &mut self,
        st: &mut ExecState,
        cmd: &Cmd,
    ) -> Option<StepOutcome> {
        // Resolve a pending shadow comparison at the exit pc, even when the
        // config is shadow-only.  The pending is always same-frame (neither
        // native function yields); an unresolved pending is cleared on frame
        // change.
        if self.native_shadow_pending.is_some() {
            self.resolve_shadow_pending(st, cmd);
        }
        if self.native_xyref3_pending.is_some() {
            self.resolve_xyref3_shadow_pending(st, cmd);
        }
        if !self.native_enabled_mask() {
            return None;
        }
        // Fast reject: only registered entry pcs proceed to identity lookup.
        if !is_entry_pc(cmd.pc) {
            return None;
        }
        if cmd.name != "INT" {
            return None;
        }
        if let Some(out) = self.try_keycheck_native(st, cmd) {
            return Some(out);
        }
        if let Some(out) = self.try_mousecheck_native(st, cmd) {
            return Some(out);
        }
        if let Some(out) = self.try_xyref_native(st, cmd) {
            return Some(out);
        }
        None
    }

    fn try_keycheck_native(
        &mut self,
        st: &mut ExecState,
        cmd: &Cmd,
    ) -> Option<StepOutcome> {
        for (idx, b) in KEYCHECK_BINDINGS.iter().enumerate() {
            if b.entry_pc != cmd.pc {
                continue;
            }
            if !self.native_identity_matches(st.script_id, NativeKind::KeyCheck, idx, b) {
                continue;
            }
            let bit = FN_KEYCHECK;
            let shadow_mode = (self.native_cfg.shadow & bit) != 0;
            let exec_mode = (self.native_cfg.execute & bit) != 0
                && !shadow_mode
                && !self.record_events
                && !self.prof_commands
                && self.pump_cap.is_none()
                && self.other.is_none();
            let shadow_allowed = shadow_mode
                && !self.prof_commands
                && self.pump_cap.is_none()
                && self.native_shadow_pending.is_none()
                && self.native_xyref3_pending.is_none();
            if !exec_mode && !shadow_allowed {
                return None;
            }

            let Some(inputs0) = self.gather_keycheck_inputs(st, &b.roles) else {
                self.note_native_fallback(shadow_allowed, "gather");
                return None;
            };
            let Some((fullscreen, fullscreen2)) = self.read_window_flags(b) else {
                self.note_native_fallback(shadow_allowed, "windowinfo");
                return None;
            };
            let inputs = KeyCheckInputs {
                fullscreen,
                fullscreen2,
                ..inputs0
            };
            let plan = compute_keycheck_plan(&inputs, |code| {
                self.read_int_sys(st, b.roles.inp, &[code])
            });
            let Some(plan) = plan else {
                self.note_native_fallback(shadow_allowed, "plan");
                return None;
            };

            if shadow_allowed {
                let pending = self.make_shadow_pending(
                    st,
                    b.work,
                    b.exit_pc,
                    b.roles.lc,
                    ShadowPlan::KeyCheck {
                        plan,
                        roles: b.roles,
                    },
                );
                self.native_shadow_pending = Some(pending);
                return None;
            }

            if self.commit_keycheck(st, b, &plan) {
                self.native_stats.hits = self.native_stats.hits.saturating_add(1);
                if self.native_cfg.debug
                    && (self.native_stats.hits <= 3 || self.native_stats.hits % 10000 == 0)
                {
                    eprintln!(
                        "[native] hit work={} entry_pc={} hits={} \
                         ret1={} ret2={} writes={}",
                        b.work,
                        b.entry_pc,
                        self.native_stats.hits,
                        plan.locals[5],
                        plan.locals[6],
                        plan.write_count
                    );
                }
                return Some(StepOutcome::Continue);
            }
            self.note_native_fallback(shadow_allowed, "commit");
            return None;
        }
        None
    }

    fn try_mousecheck_native(
        &mut self,
        st: &mut ExecState,
        cmd: &Cmd,
    ) -> Option<StepOutcome> {
        for (idx, b) in MOUSECHECK_BINDINGS.iter().enumerate() {
            if b.entry_pc != cmd.pc {
                continue;
            }
            if !self.native_identity_matches(st.script_id, NativeKind::MouseCheck, idx, b) {
                continue;
            }
            let bit = FN_MOUSECHECK;
            let shadow_mode = (self.native_cfg.shadow & bit) != 0;
            // Same execute gates as KEYCHECK, plus `!fn_profile` so diagnostic
            // function-profiling measurements see only interpreted commands.
            let exec_mode = (self.native_cfg.execute & bit) != 0
                && !shadow_mode
                && !self.record_events
                && !self.prof_commands
                && self.pump_cap.is_none()
                && self.other.is_none()
                && !self.fn_profile;
            let shadow_allowed = shadow_mode
                && !self.prof_commands
                && self.pump_cap.is_none()
                && self.other.is_none()
                && !self.fn_profile
                && self.native_shadow_pending.is_none()
                && self.native_xyref3_pending.is_none();
            if !exec_mode && !shadow_allowed {
                return None;
            }

            let Some(inputs) = self.gather_mousecheck_inputs(st, b) else {
                self.note_native_fallback(shadow_allowed, "gather");
                return None;
            };
            // The closure performs the single read-only CGINFO host query at
            // most once (hover rect path).  Err/no host/non-Int -> None.
            let plan =
                compute_mousecheck_plan(&inputs, |q| self.query_mousecheck_cginfo(b, q));
            let Some(plan) = plan else {
                self.note_native_fallback(shadow_allowed, "plan");
                return None;
            };
            if self.native_cfg.debug && !shadow_allowed {
                use std::sync::atomic::{AtomicU64, Ordering};
                static MOUSE_GEOM_LOGS: AtomicU64 = AtomicU64::new(0);
                if MOUSE_GEOM_LOGS.fetch_add(1, Ordering::Relaxed) < 80 {
                    eprintln!(
                        "[native] mousegeom i={} rect=({},{},{},{}) mouse=({},{}) \
                         thresh={} mask={} hover={} click={} cginfo={} mouse_l={} write={}",
                        inputs.i,
                        plan.locals[3],
                        plan.locals[4],
                        inputs.size_w,
                        inputs.size_h,
                        inputs.mouse_x,
                        inputs.mouse_y,
                        inputs.threshold,
                        inputs.is_mask,
                        plan.locals[5],
                        plan.locals[6],
                        plan.locals[2],
                        inputs.mouse_l,
                        plan.write_mouse_l
                    );
                }
            }

            if shadow_allowed {
                self.note_mousecheck_plan(&plan);
                let pending = self.make_shadow_pending(
                    st,
                    b.work,
                    b.exit_pc,
                    b.roles.lc,
                    ShadowPlan::MouseCheck {
                        plan,
                        roles: b.roles,
                    },
                );
                self.native_shadow_pending = Some(pending);
                return None;
            }

            if self.commit_mousecheck(st, b, &plan) {
                self.note_mousecheck_plan(&plan);
                self.native_stats.hits = self.native_stats.hits.saturating_add(1);
                if self.native_cfg.debug
                    && (self.native_stats.hits <= 3 || self.native_stats.hits % 10000 == 0)
                {
                    eprintln!(
                        "[native] hit work={} entry_pc={} hits={} \
                         hover={} click={} mouse_l_write={} cginfo={}",
                        b.work,
                        b.entry_pc,
                        self.native_stats.hits,
                        plan.locals[5],
                        plan.locals[6],
                        plan.write_mouse_l,
                        plan.locals[2]
                    );
                }
                return Some(StepOutcome::Continue);
            }
            self.note_native_fallback(shadow_allowed, "commit");
            return None;
        }
        None
    }

    fn try_xyref_native(
        &mut self,
        st: &mut ExecState,
        cmd: &Cmd,
    ) -> Option<StepOutcome> {
        for (idx, b) in XYREF3_BINDINGS.iter().enumerate() {
            if b.entry_pc != cmd.pc {
                continue;
            }
            if !self.native_identity_matches_xyref3(st.script_id, idx, b) {
                continue;
            }
            let bit = b.bit;
            let shadow_mode = (self.native_cfg.shadow & bit) != 0;
            // Execute only on the default non-diagnostic path: record_events,
            // per-command profilers, pump_cap, other work-station and the
            // IF/loop diagnostic counters must see the interpreter's commands.
            let exec_mode = (self.native_cfg.execute & bit) != 0
                && !shadow_mode
                && !self.record_events
                && !self.prof_commands
                && self.pump_cap.is_none()
                && self.other.is_none()
                && !self.if_stats_enabled
                && !self.fast_loops_debug
                && !self.if_skip_debug
                && !self.fn_profile;
            // Shadow still lets the interpreter run (source of truth); it only
            // needs the non-profile path so command accounting stays exact.
            let shadow_allowed = shadow_mode
                && !self.prof_commands
                && self.pump_cap.is_none()
                && self.native_shadow_pending.is_none()
                && self.native_xyref3_pending.is_none()
                && !self.fn_profile;
            if !exec_mode && !shadow_allowed {
                return None;
            }
            let Some(inputs) = self.gather_xyref3_inputs(st, &b.roles) else {
                self.note_native_fallback(shadow_allowed, "xyref3-gather");
                return None;
            };
            let Some(plan) = compute_xyref3_plan(&inputs) else {
                self.note_native_fallback(shadow_allowed, "xyref3-plan");
                return None;
            };
            if shadow_allowed {
                let pending = self.make_xyref3_shadow_pending(st, b, plan);
                self.native_xyref3_pending = Some(pending);
                return None;
            }
            if self.commit_xyref3(st, b, &plan) {
                self.native_stats.hits = self.native_stats.hits.saturating_add(1);
                self.native_stats.cgs = self
                    .native_stats
                    .cgs
                    .saturating_add(plan.cgs.len() as u64);
                if self.native_cfg.debug
                    && (self.native_stats.hits <= 3 || self.native_stats.hits % 10000 == 0)
                {
                    eprintln!(
                        "[native] xyref3 hit work={} entry_pc={} hits={} cgs={} y={}",
                        b.work,
                        b.entry_pc,
                        self.native_stats.hits,
                        plan.cgs.len(),
                        plan.y
                    );
                }
                return Some(StepOutcome::Continue);
            }
            self.note_native_fallback(shadow_allowed, "xyref3-commit");
            return None;
        }
        None
    }

    fn note_mousecheck_plan(&mut self, plan: &MouseCheckPlan) {
        if plan.locals[5] != 0 {
            self.native_stats.mouse_hover_true =
                self.native_stats.mouse_hover_true.saturating_add(1);
        }
        if plan.locals[6] != 0 {
            self.native_stats.mouse_click_true =
                self.native_stats.mouse_click_true.saturating_add(1);
        }
        if plan.write_mouse_l {
            self.native_stats.mouse_l_writes =
                self.native_stats.mouse_l_writes.saturating_add(1);
        }
    }

    /// One-line diagnostic summary for the host at shutdown (only when a
    /// native switch is active).  All counters from every native family are
    /// printed; the prefix/order of the original fields is kept, `cgs` /
    /// `shadow_cgs` are inserted before `first_mismatch`, and the mouse
    /// coverage counters stay at the end.
    pub fn native_summary(&self) -> Option<String> {
        if !self.native_cfg.active() {
            return None;
        }
        let s = &self.native_stats;
        Some(format!(
            "execute=0x{:x} shadow=0x{:x} hits={} fallbacks={} shadow_ok={} shadow_mismatches={} shadow_fallbacks={} shadow_unresolved={} cgs={} shadow_cgs={} first_mismatch={:?} mouse_hover_true={} mouse_click_true={} mouse_l_writes={}",
            self.native_cfg.execute,
            self.native_cfg.shadow,
            s.hits,
            s.fallbacks,
            s.shadow_ok,
            s.shadow_mismatches,
            s.shadow_fallbacks,
            s.shadow_unresolved,
            s.cgs,
            s.shadow_cgs,
            s.first_mismatch,
            s.mouse_hover_true,
            s.mouse_click_true,
            s.mouse_l_writes
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_inputs() -> KeyCheckInputs {
        InputsBuilder::new().build()
    }

    struct InputsBuilder {
        inp: KeyCheckInputs,
    }

    impl InputsBuilder {
        fn new() -> Self {
            let mut inp = KeyCheckInputs::default();
            inp.i = 3;
            inp.powers = [1, 65536, 1i64 << 32, 1i64 << 48];
            inp.mouse_codes = [415, 419, 423];
            inp.screen_sx = 1280;
            inp.screen_sy = 720;
            inp.lens = [0; 8];
            Self { inp }
        }
        fn build(&self) -> KeyCheckInputs {
            self.inp
        }
    }

    fn hit(inp: &KeyCheckInputs, vals: &[(i64, i64)]) -> Option<KeyCheckPlan> {
        let mut map = BTreeMap::new();
        for &(k, v) in vals {
            map.insert(k, v);
        }
        compute_keycheck_plan(inp, |code| Some(map.get(&code).copied().unwrap_or(0)))
    }

    #[test]
    fn empty_no_input_returns_zero_and_resets_locals() {
        let mut b = InputsBuilder::new();
        b.inp.bind1[0] = 65; // gate true, len[0] = 0 (empty loop)
        let inp = b.build();
        let p = hit(&inp, &[]).unwrap();
        assert_eq!(p.locals[0], 3);
        assert_eq!(p.locals[1], 8, "col ends at 8 when gate1 is true");
        assert_eq!(p.locals[2], 0);
        assert_eq!(p.locals[3], 0);
        assert_eq!(p.locals[4], 0);
        assert_eq!(p.locals[5], 0);
        assert_eq!(p.locals[6], 0);
        assert_eq!(p.locals[7], 0);
        assert_eq!(p.locals[8], 0);
        assert_eq!(p.write_count, 0);
    }

    #[test]
    fn single_key_trigger_and_hold_and_release() {
        let mut b = InputsBuilder::new();
        b.inp.bind1[0] = 65;
        b.inp.lens[0] = 1;
        let mut inp = b.build();

        // trigger: press == 1 -> hit, ret1=2, ret2=0, write 65
        let p = hit(&inp, &[(65, 1)]).unwrap();
        assert_eq!(p.locals[5], 2);
        assert_eq!(p.locals[6], 0);
        assert_eq!(&p.writes[..p.write_count], &[65]);
        // @1527 is reset at the start of every column; later empty columns
        // leave the last column's count (0), while @1528 keeps the last code.
        assert_eq!(p.locals[2], 0);
        assert_eq!(p.locals[3], 65);

        // trigger held (3) -> no hit (last key must be ==1)
        let p = hit(&inp, &[(65, 3)]).unwrap();
        assert_eq!(p.locals[5], 0);
        assert_eq!(p.write_count, 0);
        assert_eq!(p.locals[2], 0);

        // hold mode: >0 -> hit
        inp.btflag = 1;
        let p = hit(&inp, &[(65, 3)]).unwrap();
        assert_eq!(p.locals[5], 2);
        assert_eq!(&p.writes[..p.write_count], &[65]);

        // release is negative -> no hit
        inp.btflag = 0;
        let p = hit(&inp, &[(65, -1)]).unwrap();
        assert_eq!(p.locals[5], 0);
        assert_eq!(p.write_count, 0);
    }

    #[test]
    fn two_key_combo_trigger_requires_last_one() {
        let mut b = InputsBuilder::new();
        b.inp.bind1[0] = 65 | (66 << 16);
        b.inp.lens[0] = 2;
        let inp = b.build();

        // first held (>0), last pressed (==1) -> hit, writes [65,66]
        let p = hit(&inp, &[(65, 3), (66, 1)]).unwrap();
        assert_eq!(p.locals[5], 2);
        assert_eq!(p.locals[2], 0);
        assert_eq!(p.locals[3], 66);
        assert_eq!(&p.writes[..p.write_count], &[65, 66]);

        // last held (3) -> trigger miss
        let p = hit(&inp, &[(65, 3), (66, 3)]).unwrap();
        assert_eq!(p.locals[5], 0);
        assert_eq!(p.write_count, 0);
    }

    #[test]
    fn later_column_and_group2_override_without_consuming() {
        let mut b = InputsBuilder::new();
        b.inp.bind1[0] = 65;
        b.inp.lens[0] = 1;
        b.inp.bind1[1] = 67;
        b.inp.lens[1] = 1;
        b.inp.bind2[0] = 66;
        b.inp.lens[2] = 0;
        let inp = b.build();

        // group1 col1 and col2 both hit; col2 wins -> ret1=2, writes [67]
        let p = hit(&inp, &[(65, 1), (67, 1)]).unwrap();
        assert_eq!(p.locals[5], 2);
        assert_eq!(&p.writes[..p.write_count], &[67]);

        // group2 also hits -> @1530=10+1 but @1531 stays 0; writes none.
        let p = hit(&inp, &[(65, 1), (67, 1), (66, 3)]).unwrap();
        assert_eq!(p.locals[5], 2);
        assert_eq!(p.locals[6], 0);
        assert_eq!(p.write_count, 0, "group2 hit must skip _INP consumption");
    }

    #[test]
    fn mouse_bounds_fullscreen_and_portal() {
        let mut b = InputsBuilder::new();
        b.inp.bind1[0] = 415; // _CODE_MOUSE_L
        b.inp.lens[0] = 1;
        let mut inp = b.build();

        // out of bounds, not fullscreen, portal off -> skipped, no hit
        inp.mouse_x = 5000;
        let p = hit(&inp, &[(415, 1)]).unwrap();
        assert_eq!(p.locals[5], 0);
        assert_eq!(p.locals[4], 0);
        assert_eq!(p.locals[3], 415, "code was assigned before the skip");
        assert_eq!(p.locals[2], 0);

        // portal flag bypasses bounds -> hit with mouse flag -> ret1=1
        inp.config_portal = 1;
        let p = hit(&inp, &[(415, 1)]).unwrap();
        assert_eq!(p.locals[5], 1);
        assert_eq!(p.locals[6], 1);
        assert_eq!(&p.writes[..p.write_count], &[415]);

        // fullscreen or fullscreen2 bypasses bounds
        inp.config_portal = 0;
        inp.fullscreen = 1;
        assert_eq!(hit(&inp, &[(415, 1)]).unwrap().locals[5], 1);
        inp.fullscreen = 0;
        inp.fullscreen2 = 1;
        assert_eq!(hit(&inp, &[(415, 1)]).unwrap().locals[5], 1);

        // in bounds without bypass works
        inp.fullscreen2 = 0;
        inp.mouse_x = 100;
        inp.mouse_y = 100;
        assert_eq!(hit(&inp, &[(415, 1)]).unwrap().locals[5], 1);

        // group2 mouse code has no mouse gate
        let mut b2 = InputsBuilder::new();
        b2.inp.bind2[0] = 415;
        let mut inp2 = b2.build();
        inp2.mouse_x = 5000;
        let p = hit(&inp2, &[(415, 1)]).unwrap();
        assert_eq!(p.locals[5], 2);
        assert_eq!(p.locals[6], 0);
        assert_eq!(p.write_count, 0);
    }

    #[test]
    fn key_alt_early_exit_keeps_window_flags_and_writes_nothing() {
        let mut b = InputsBuilder::new();
        b.inp.bind1[0] = 65;
        b.inp.lens[0] = 1;
        let mut inp = b.build();
        inp.key_alt = 1;
        inp.fullscreen = 7;
        inp.fullscreen2 = 9;
        let p = hit(&inp, &[(65, 1)]).unwrap();
        assert_eq!(p.locals[0], 3);
        assert_eq!(&p.locals[1..7], &[0, 0, 0, 0, 0, 0]);
        assert_eq!(p.locals[7], 7);
        assert_eq!(p.locals[8], 9);
        assert_eq!(p.write_count, 0);
    }

    #[test]
    fn gate_false_paths_do_not_require_power_table() {
        // Lazy gathering leaves powers zero-filled when group1 is gate-false;
        // the plan must not reject that path (and group2-only must still work).
        let mut b = InputsBuilder::new();
        b.inp.powers = [0; 4];
        b.inp.bind1[0] = 0;
        let p = hit(&b.build(), &[]).unwrap();
        assert_eq!(p.locals[5], 0);
        b.inp.bind2[0] = 66;
        b.inp.bind2[1] = 67;
        let p = hit(&b.build(), &[(67, 1)]).unwrap();
        assert_eq!(p.locals[5], 2); // group2 col2 -> 12 -> final 2
        assert_eq!(p.write_count, 0);
    }

    #[test]
    fn gate_only_col0_quirk_and_invalid_lengths_fallback() {
        let mut b = InputsBuilder::new();
        b.inp.bind1[0] = 0;
        b.inp.bind1[1] = 65;
        b.inp.lens[1] = 1;
        let inp = b.build();
        let p = hit(&inp, &[(65, 1)]).unwrap();
        assert_eq!(p.locals[5], 0, "col0 gate false ignores col1 binding");
        assert_eq!(p.locals[1], 0);
        assert_eq!(p.locals[2], 0);

        let mut b = InputsBuilder::new();
        b.inp.bind1[0] = 65;
        b.inp.lens[0] = 5;
        assert!(hit(&b.build(), &[(65, 1)]).is_none());
        b.inp.lens[0] = -1;
        assert!(hit(&b.build(), &[(65, 1)]).is_none());
        b.inp.lens[0] = 1;
        b.inp.powers[0] = 0;
        assert!(hit(&b.build(), &[(65, 1)]).is_none());
    }

    #[test]
    fn negative_packed_uses_truncating_div_and_mask() {
        let mut b = InputsBuilder::new();
        // gate is decided only by col0 (must be >0); put the negative packed
        // value in col1 so the original loop still evaluates it.
        b.inp.bind1[0] = 1;
        b.inp.lens[0] = 0;
        b.inp.bind1[1] = -1;
        b.inp.lens[1] = 1;
        let inp = b.build();
        let p = hit(&inp, &[(65535, 1)]).unwrap();
        assert_eq!(p.locals[3], 65535);
        assert_eq!(p.locals[5], 2);
        assert_eq!(&p.writes[..p.write_count], &[65535]);
    }

    #[test]
    fn native_config_mask_parsing_is_off_by_default() {
        // We cannot safely mutate process env in parallel tests; test the
        // primitive bit contract and default struct instead.
        let d = NativeConfig::default();
        assert!(!d.active());
        assert_eq!(FN_KEYCHECK & ALL_NATIVE_BITS, FN_KEYCHECK);
        assert_eq!(FN_MOUSECHECK & ALL_NATIVE_BITS, FN_MOUSECHECK);
        assert_eq!(FN_XYREF3 & ALL_NATIVE_BITS, FN_XYREF3);
        assert_eq!(FN_XYREF2 & ALL_NATIVE_BITS, FN_XYREF2);
        assert_eq!(
            FN_KEYCHECK | FN_MOUSECHECK | FN_XYREF3 | FN_XYREF2,
            ALL_NATIVE_BITS
        );
        assert_eq!((FN_KEYCHECK, FN_MOUSECHECK, FN_XYREF3, FN_XYREF2), (1, 2, 4, 8));
        assert_eq!(FN_KEYCHECK & FN_MOUSECHECK, 0);
        assert_eq!(FN_XYREF3 & FN_XYREF2, 0);
        assert_eq!(FN_KEYCHECK & FN_XYREF3, 0);
        assert_eq!(FN_MOUSECHECK & FN_XYREF3, 0);
        assert_eq!(FN_KEYCHECK & FN_XYREF2, 0);
        assert_eq!(FN_MOUSECHECK & FN_XYREF2, 0);
        let on = NativeConfig {
            execute: FN_KEYCHECK,
            shadow: 0,
            debug: false,
        };
        assert!(on.active());
        assert!(base_inputs().lens.iter().all(|&l| l == 0));
    }

    // ---------------------------------------------------------- MOUSECHECK

    /// Inside the inclusive rect (100..=150 x 100..=120) and inside the
    /// window; trigger press edge (`_MOUSE_L == 1`), `@1266 == 0`.
    fn mouse_inputs() -> MouseCheckInputs {
        MouseCheckInputs {
            i: 3,
            pint2: 0,
            mouse_x: 110,
            mouse_y: 110,
            mouse_l: 1,
            screen_sx: 1280,
            screen_sy: 720,
            group_x: 100,
            group_y: 100,
            btn_x: 0,
            btn_y: 0,
            offset_x: 0,
            offset_y: 0,
            size_w: 50,
            size_h: 20,
            threshold: 1,
            consume: 0,
            btflag: 0,
            is_mask: false,
            anim_off: 0,
            anim_mask: 5,
            layer_key: b"btn_".to_vec(),
            onmouse2_slot: 24,
            onmouse_slot: 23,
        }
    }

    fn mouse_hit(inp: &MouseCheckInputs, cginfo: i64) -> Option<MouseCheckPlan> {
        compute_mousecheck_plan(inp, |_q| Some(cginfo))
    }

    #[test]
    fn mousecheck_trigger_hits_and_consumes_mouse_l() {
        let inp = mouse_inputs();
        let p = mouse_hit(&inp, 200).unwrap();
        assert_eq!(p.locals, [3, 0, 200, 100, 100, 1, 1]);
        assert_eq!(p.layer_key, b"btn_");
        assert!(p.write_mouse_l);

        // Below the @1293 threshold: no hover, no click, no write.
        let p = mouse_hit(&inp, 0).unwrap();
        assert_eq!(p.locals[2], 0);
        assert_eq!(p.locals[5], 0);
        assert_eq!(p.locals[6], 0);
        assert!(!p.write_mouse_l);
    }

    #[test]
    fn mousecheck_not_in_rect_skips_query_and_uses_minus_one() {
        let mut inp = mouse_inputs();
        inp.mouse_x = 151; // rect x is 100..=150
        let mut calls = 0;
        let p = compute_mousecheck_plan(&inp, |_q| {
            calls += 1;
            Some(200)
        })
        .unwrap();
        assert_eq!(calls, 0, "no CGINFO query outside the hover rectangle");
        assert_eq!(p.locals, [3, 0, -1, 100, 100, 0, 0]);
        assert!(!p.write_mouse_l);

        // Inclusive upper bounds: x == rect_x + w and y == rect_y + h are in.
        inp.mouse_x = 150;
        inp.mouse_y = 120;
        let p = mouse_hit(&inp, 200).unwrap();
        assert_eq!(p.locals[2], 200);
        assert_eq!(p.locals[5], 1);
        assert_eq!(p.locals[6], 1);
        // One past either upper bound is outside.
        inp.mouse_x = 151;
        inp.mouse_y = 110;
        let p = compute_mousecheck_plan(&inp, |_q| panic!("queried outside rect")).unwrap();
        assert_eq!(p.locals[2], -1);
        inp.mouse_x = 110;
        inp.mouse_y = 121;
        let p = compute_mousecheck_plan(&inp, |_q| panic!("queried outside rect")).unwrap();
        assert_eq!(p.locals[2], -1);
    }

    #[test]
    fn mousecheck_hold_hits_without_writing_mouse_l() {
        let mut inp = mouse_inputs();
        inp.btflag = 1;
        inp.mouse_l = 2;
        let p = mouse_hit(&inp, 200).unwrap();
        assert_eq!(p.locals[5], 1);
        assert_eq!(p.locals[6], 1);
        assert!(!p.write_mouse_l, "hold branch never writes _MOUSE_L");
        // @1266 is irrelevant on the hold branch.
        inp.consume = 1;
        let p = mouse_hit(&inp, 200).unwrap();
        assert_eq!(p.locals[6], 1);
        assert!(!p.write_mouse_l);
        // Hold needs _MOUSE_L > 0.
        inp.mouse_l = 0;
        let p = mouse_hit(&inp, 200).unwrap();
        assert_eq!(p.locals[5], 1);
        assert_eq!(p.locals[6], 0);
        assert!(!p.write_mouse_l);
    }

    #[test]
    fn mousecheck_trigger_requires_edge_and_respects_consume() {
        let mut inp = mouse_inputs();
        // @1266 != 0: click still signals, but `_MOUSE_L` is not rewritten.
        inp.consume = 1;
        let p = mouse_hit(&inp, 200).unwrap();
        assert_eq!(p.locals[5], 1);
        assert_eq!(p.locals[6], 1);
        assert!(!p.write_mouse_l, "@1266 != 0 -> no _MOUSE_L write");

        inp.consume = 0;
        for bad in [0, 2, 3, -1] {
            inp.mouse_l = bad;
            let p = mouse_hit(&inp, 200).unwrap();
            assert_eq!(p.locals[5], 1);
            assert_eq!(p.locals[6], 0, "trigger needs _MOUSE_L == 1 (was {bad})");
            assert!(!p.write_mouse_l);
        }
        inp.mouse_l = 1;
        let p = mouse_hit(&inp, 200).unwrap();
        assert_eq!(p.locals[6], 1);
        assert!(p.write_mouse_l);
    }

    #[test]
    fn mousecheck_window_bounds_are_half_open_but_query_still_runs() {
        let mut inp = mouse_inputs();
        inp.screen_sx = 100;
        inp.screen_sy = 100;
        let mut calls = 0;
        let p = compute_mousecheck_plan(&inp, |_q| {
            calls += 1;
            Some(200)
        })
        .unwrap();
        assert_eq!(calls, 1, "CGINFO runs before the window check");
        assert_eq!(p.locals[2], 200);
        assert_eq!(p.locals[5], 0, "x == @1039 is outside the window");
        assert_eq!(p.locals[6], 0);
        assert!(!p.write_mouse_l);

        // x == @1039-1 and y == @1040-1 are inside (shift the rect to cover
        // them: rect 49..=99 x 79..=99).
        inp.group_x = 49;
        inp.group_y = 79;
        inp.mouse_x = 99;
        inp.mouse_y = 99;
        let p = mouse_hit(&inp, 200).unwrap();
        assert_eq!(p.locals[5], 1);
        assert_eq!(p.locals[6], 1);

        // Negative coordinates: inside a shifted rect, outside the window.
        inp.screen_sx = 1280;
        inp.screen_sy = 720;
        inp.group_y = 100;
        inp.group_x = -10;
        inp.mouse_x = -1;
        inp.mouse_y = 110;
        let mut calls = 0;
        let p = compute_mousecheck_plan(&inp, |_q| {
            calls += 1;
            Some(200)
        })
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(p.locals[5], 0);
        inp.group_x = 100;
        inp.group_y = -10;
        inp.mouse_x = 110;
        inp.mouse_y = -1;
        assert_eq!(mouse_hit(&inp, 200).unwrap().locals[5], 0);
        // Zero screen size: 0 <= x < 0 is always false.
        inp.group_y = 100;
        inp.group_x = 0;
        inp.screen_sx = 0;
        inp.mouse_x = 0;
        inp.mouse_y = 110;
        assert_eq!(mouse_hit(&inp, 200).unwrap().locals[5], 0);
    }

    #[test]
    fn mousecheck_threshold_is_inclusive_and_minus_one_can_still_hover() {
        let mut inp = mouse_inputs();
        inp.threshold = 255;
        assert_eq!(mouse_hit(&inp, 254).unwrap().locals[5], 0);
        assert_eq!(mouse_hit(&inp, 255).unwrap().locals[5], 1);

        // Not in rect => @1536 stays -1.  With @1293 == -1, `-1 >= -1` is true
        // and only the window mask decides @1540 (same formula as the script).
        inp.threshold = -1;
        inp.mouse_x = 999;
        let p = mouse_hit(&inp, 200).unwrap();
        assert_eq!(p.locals[2], -1);
        assert_eq!(p.locals[5], 1);
        assert_eq!(p.locals[6], 1);
        assert!(p.write_mouse_l);
    }

    #[test]
    fn mousecheck_query_selection_alpha_vs_mask_and_name_bytes() {
        let mut inp = mouse_inputs();
        inp.layer_key = b"L_\x82\xa0".to_vec();
        inp.anim_off = 7;
        let mut queries = Vec::new();
        let p = compute_mousecheck_plan(&inp, |q| {
            queries.push(q);
            Some(42)
        })
        .unwrap();
        assert_eq!(queries.len(), 1);
        assert_eq!(queries[0].name, b"BT.OFFL_\x82\xa07".to_vec());
        assert_eq!(queries[0].slot, 24);
        assert!(!queries[0].is_mask);
        assert_eq!(p.locals[2], 42);

        inp.is_mask = true;
        inp.anim_mask = -5;
        queries.clear();
        let p = compute_mousecheck_plan(&inp, |q| {
            queries.push(q);
            Some(0x123456)
        })
        .unwrap();
        assert_eq!(queries.len(), 1);
        assert_eq!(queries[0].name, b"BT.MASKL_\x82\xa0-5".to_vec());
        assert_eq!(queries[0].slot, 23);
        assert!(queries[0].is_mask);
        assert_eq!(p.locals[2], 0x123456);

        // Slots come from the binding data, not hard-coded literals.
        inp.onmouse2_slot = 77;
        inp.onmouse_slot = 78;
        inp.is_mask = false;
        queries.clear();
        compute_mousecheck_plan(&inp, |q| {
            queries.push(q);
            Some(1)
        })
        .unwrap();
        assert_eq!(queries[0].slot, 77);
        inp.is_mask = true;
        queries.clear();
        compute_mousecheck_plan(&inp, |q| {
            queries.push(q);
            Some(1)
        })
        .unwrap();
        assert_eq!(queries[0].slot, 78);
    }

    #[test]
    fn mousecheck_pint2_and_query_failure_fall_back() {
        let mut inp = mouse_inputs();
        inp.pint2 = 2;
        let mut calls = 0;
        assert!(compute_mousecheck_plan(&inp, |_q| {
            calls += 1;
            Some(200)
        })
        .is_none());
        assert_eq!(calls, 0, "unsupported _PINT(2) falls back before querying");

        // Query Err / non-Int / missing host => closure returns None => fallback.
        inp.pint2 = 0;
        assert!(compute_mousecheck_plan(&inp, |_q| None).is_none());

        // Not in rect: no query is needed, so a failing host does not matter.
        inp.mouse_x = 999;
        let p = compute_mousecheck_plan(&inp, |_q| None).unwrap();
        assert_eq!(p.locals[2], -1);
        assert_eq!(p.locals[5], 0);
    }

    #[test]
    fn mousecheck_rect_math_uses_wrapping_i64_like_the_vm() {
        let mut inp = mouse_inputs();
        inp.group_x = i64::MAX - 10;
        inp.offset_x = 10;
        inp.btn_x = 1; // (MAX-10 + 1) + 10 wraps to i64::MIN
        inp.mouse_x = i64::MIN;
        inp.size_w = 50;
        let p = mouse_hit(&inp, 200).unwrap();
        assert_eq!(p.locals[3], i64::MIN);
        assert_eq!(p.locals[2], 200, "mouse_x == i64::MIN is in the wrapped rect");
        assert_eq!(p.locals[5], 0, "but negative x is outside the window");

        // Upper bound uses wrapping add too: rect_x = MAX, w = 1 -> upper =
        // MIN, so mouse_x = MAX must NOT be inside (non-wrapping would say yes).
        let mut inp = mouse_inputs();
        inp.group_x = i64::MAX;
        inp.mouse_x = i64::MAX;
        inp.size_w = 1;
        let p = compute_mousecheck_plan(&inp, |_q| panic!("queried outside wrapped rect")).unwrap();
        assert_eq!(p.locals[2], -1);
        assert_eq!(p.locals[5], 0);
    }

    fn declare_int_1d(s: &mut VariableStore, id: u16, len: usize) {
        s.declare(at(id), ElemType::Int, &[len], &Value::Int(0));
    }

    fn declare_str_1d(s: &mut VariableStore, id: u16, len: usize) {
        s.declare(
            VarRef::new(VarSpace::Dollar, id),
            ElemType::Str,
            &[len],
            &Value::Str(Vec::new()),
        );
    }

    fn mouse_store(roles: &MouseCheckRoles) -> VariableStore {
        let mut s = VariableStore::new();
        for &id in &roles.int_locals {
            s.declare(at(id), ElemType::Int, &[], &Value::Int(0));
        }
        s.declare(
            VarRef::new(VarSpace::Dollar, roles.str_local),
            ElemType::Str,
            &[],
            &Value::Str(Vec::new()),
        );
        declare_int_1d(&mut s, roles.group_origin_x, 257);
        declare_int_1d(&mut s, roles.group_origin_y, 257);
        for &id in &[
            roles.group_id,
            roles.btn_x,
            roles.btn_y,
            roles.offset_x,
            roles.offset_y,
            roles.size_w,
            roles.size_h,
            roles.threshold,
            roles.consume,
            roles.btflag,
        ] {
            declare_int_1d(&mut s, id, 401);
        }
        declare_str_1d(&mut s, roles.mask_key, 401);
        declare_str_1d(&mut s, roles.layer_key, 401);
        s.declare(
            at(roles.anim_frames),
            ElemType::Int,
            &[401, 6],
            &Value::Int(0),
        );
        s.declare(at(roles.screen_sx), ElemType::Int, &[], &Value::Int(1280));
        s.declare(at(roles.screen_sy), ElemType::Int, &[], &Value::Int(720));
        s
    }

    fn fill_mouse_store(s: &mut VariableStore, roles: &MouseCheckRoles) {
        assert!(s.set_int_at(at(roles.group_id), 3, 5));
        assert!(s.set_int_at(at(roles.group_origin_x), 5, 100));
        assert!(s.set_int_at(at(roles.group_origin_y), 5, 100));
        assert!(s.set_int_at(at(roles.size_w), 3, 50));
        assert!(s.set_int_at(at(roles.size_h), 3, 20));
        assert!(s.set_int_at(at(roles.threshold), 3, 1));
        assert_eq!(s.int_2d_set(at(roles.anim_frames), 3, 0, 7), Some(true));
        assert_eq!(s.int_2d_set(at(roles.anim_frames), 3, 5, 9), Some(true));
        s.write(
            VarRef::new(VarSpace::Dollar, roles.layer_key),
            &[3],
            &Value::Str(b"k".to_vec()),
        )
        .unwrap();
    }

    #[test]
    fn mousecheck_store_gather_accepts_valid_shapes_and_reads_fields() {
        let roles = SUMMER_MOUSECHECK_ROLES;
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        let inp = read_mousecheck_store(&s, &roles, 3, 0, 24, 23).unwrap();
        assert_eq!(inp.i, 3);
        assert_eq!(inp.pint2, 0);
        assert_eq!(inp.screen_sx, 1280);
        assert_eq!(inp.screen_sy, 720);
        assert_eq!((inp.group_x, inp.group_y), (100, 100));
        assert_eq!((inp.btn_x, inp.btn_y), (0, 0));
        assert_eq!((inp.offset_x, inp.offset_y), (0, 0));
        assert_eq!((inp.size_w, inp.size_h), (50, 20));
        assert_eq!(inp.threshold, 1);
        assert_eq!((inp.consume, inp.btflag), (0, 0));
        assert!(!inp.is_mask, "empty $1224[i] selects the alpha query");
        assert_eq!((inp.anim_off, inp.anim_mask), (7, 9));
        assert_eq!(inp.layer_key, b"k");
        assert_eq!((inp.onmouse2_slot, inp.onmouse_slot), (24, 23));

        // Non-empty $1224[i] selects the MASK query.
        s.write(
            VarRef::new(VarSpace::Dollar, roles.mask_key),
            &[3],
            &Value::Str(b"1".to_vec()),
        )
        .unwrap();
        let inp = read_mousecheck_store(&s, &roles, 3, 0, 24, 23).unwrap();
        assert!(inp.is_mask);
    }

    #[test]
    fn mousecheck_store_gather_falls_back_on_bad_shapes_and_indexes() {
        let roles = SUMMER_MOUSECHECK_ROLES;
        let valid = |s: &VariableStore| read_mousecheck_store(s, &roles, 3, 0, 24, 23);
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        assert!(valid(&s).is_some());

        // i domain: negative or >= 401.
        assert!(read_mousecheck_store(&s, &roles, -1, 0, 24, 23).is_none());
        assert!(read_mousecheck_store(&s, &roles, 401, 0, 24, 23).is_none());

        // First-call locals missing (INT local or the STR local).
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        s.remove(at(roles.int_locals[0]));
        assert!(valid(&s).is_none());
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        s.remove(VarRef::new(VarSpace::Dollar, roles.str_local));
        assert!(valid(&s).is_none());
        // Wrong local type.
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        s.declare(
            VarRef::new(VarSpace::Dollar, roles.str_local),
            ElemType::Int,
            &[],
            &Value::Int(0),
        );
        assert!(valid(&s).is_none());

        // Group origin arrays must be >= 257 and @1302[i] must index them.
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        s.declare(at(roles.group_origin_x), ElemType::Int, &[256], &Value::Int(0));
        assert!(valid(&s).is_none());
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        assert!(s.set_int_at(at(roles.group_id), 3, 257));
        assert!(valid(&s).is_none());
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        assert!(s.set_int_at(at(roles.group_id), 3, -1));
        assert!(valid(&s).is_none());

        // Every [401] array must be long enough and of the right type.
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        s.declare(at(roles.size_w), ElemType::Int, &[400], &Value::Int(0));
        assert!(valid(&s).is_none());
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        s.declare(at(roles.group_origin_y), ElemType::Str, &[257], &Value::Str(Vec::new()));
        assert!(valid(&s).is_none());
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        s.declare(VarRef::new(VarSpace::Dollar, roles.layer_key), ElemType::Int, &[401], &Value::Int(0));
        assert!(valid(&s).is_none());
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        s.declare(VarRef::new(VarSpace::Dollar, roles.mask_key), ElemType::Int, &[401], &Value::Int(0));
        assert!(valid(&s).is_none());

        // @1272 must be INT 2D with rows >= 401 and cols >= 6.
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        s.declare(at(roles.anim_frames), ElemType::Int, &[401, 5], &Value::Int(0));
        assert!(valid(&s).is_none());
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        s.declare(at(roles.anim_frames), ElemType::Int, &[400, 6], &Value::Int(0));
        assert!(valid(&s).is_none());

        // @1039/@1040 must be readable INT scalars.
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        s.declare(at(roles.screen_sx), ElemType::Str, &[], &Value::Str(Vec::new()));
        assert!(valid(&s).is_none());
        let mut s = mouse_store(&roles);
        fill_mouse_store(&mut s, &roles);
        s.remove(at(roles.screen_sy));
        assert!(valid(&s).is_none());
    }

    // ---- XYREF3 pure plan / store-gather tests -------------------------
    //
    // These cover the whole pure model (no Vm, no host): six state blocks,
    // empty states, per-state loop counts and @48 counter values, name bytes /
    // decimal TOSTR, i64 wrapping add for Y, and the fallback guards (first
    // call locals absent, wrong shapes/types, i out of bounds, bad group id,
    // negative/huge loop counts).  Shadow/execute integration is exercised by
    // the 4400-frame differential run, not here.

    use crate::value::VariableStore;

    const XYREF3_R: Xyref3Roles = SUMMER_XYREF3_ROLES;

    fn xyref3_int_1d(s: &mut VariableStore, id: u16, len: usize) {
        s.declare(at(id), ElemType::Int, &[len], &Value::Int(0));
    }

    fn xyref3_str_1d(s: &mut VariableStore, id: u16, len: usize) {
        s.declare(at_str(id), ElemType::Str, &[len], &Value::Str(Vec::new()));
    }

    fn xyref3_store(roles: &Xyref3Roles) -> VariableStore {
        let mut s = VariableStore::new();
        s.declare(at(roles.local_i), ElemType::Int, &[], &Value::Int(0));
        s.declare(
            at_str(roles.local_key),
            ElemType::Str,
            &[],
            &Value::Str(Vec::new()),
        );
        if roles.has_x {
            s.declare(at(roles.local_x), ElemType::Int, &[], &Value::Int(0));
        }
        s.declare(at(roles.local_y), ElemType::Int, &[], &Value::Int(0));
        xyref3_int_1d(&mut s, roles.group_id, 401);
        xyref3_int_1d(&mut s, roles.group_y, 257);
        if roles.has_x {
            xyref3_int_1d(&mut s, roles.group_x, 257);
        }
        xyref3_int_1d(&mut s, roles.btn_y, 401);
        if roles.has_x {
            xyref3_int_1d(&mut s, roles.btn_x, 401);
        }
        if roles.coord_extra != 0 {
            xyref3_int_1d(&mut s, roles.coord_extra, 401);
        }
        xyref3_str_1d(&mut s, roles.btn_key, 401);
        for k in 0..6 {
            xyref3_str_1d(&mut s, roles.state_prefix[k], 401);
        }
        s.declare(
            at(roles.anim_frames),
            ElemType::Int,
            &[401, 6],
            &Value::Int(0),
        );
        s
    }

    fn xyref3_fill(s: &mut VariableStore, roles: &Xyref3Roles, i: i64) {
        let iu = i as usize;
        assert!(s.set_int_at(at(roles.group_id), i, 5));
        assert!(s.set_int_at(at(roles.group_y), 5, 100));
        assert!(s.set_int_at(at(roles.btn_y), i, 23));
        if roles.has_x {
            assert!(s.set_int_at(at(roles.group_x), 5, 40));
            assert!(s.set_int_at(at(roles.btn_x), i, -5));
        }
        if roles.coord_extra != 0 {
            assert!(s.set_int_at(at(roles.coord_extra), i, 7));
        }
        s.write(at_str(roles.btn_key), &[i], &Value::Str(b"key".to_vec()))
            .unwrap();
        for k in 0..6 {
            s.write(
                at_str(roles.state_prefix[k]),
                &[i],
                &Value::Str(b"on".to_vec()),
            )
            .unwrap();
            assert_eq!(
                s.int_2d_set(at(roles.anim_frames), iu, k, k as i64 + 1),
                Some(true)
            );
        }
    }

    fn xyref3_bare_inputs() -> Xyref3Inputs {
        Xyref3Inputs {
            i: 0,
            key: b"k".to_vec(),
            state_names: std::array::from_fn(|_| Vec::new()),
            counts: [0; 6],
            group_y: 0,
            btn_y: 0,
            extra: 0,
            x: None,
        }
    }

    #[test]
    fn xyref3_store_gather_reads_fields_and_lazy_counts() {
        let roles = &XYREF3_R;
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        let inp = read_xyref3_store(&s, roles, 3).unwrap();
        assert_eq!(inp.i, 3);
        assert_eq!(inp.key.as_slice(), &b"key"[..]);
        assert_eq!((inp.group_y, inp.btn_y), (100, 23));
        assert!(inp.state_names.iter().all(|n| n.as_slice() == &b"on"[..]));
        assert_eq!(inp.counts, [1, 2, 3, 4, 5, 6]);
        let plan = compute_xyref3_plan(&inp).unwrap();
        assert_eq!(plan.y, 123);
        assert_eq!(plan.cgs.len(), 21);
        assert_eq!(plan.cgs[0].name.as_slice(), &b"BT.OFFkey1"[..]);
        assert_eq!(plan.cgs[0].state, 0);
        assert_eq!(plan.cgs[0].counter, 1);
        assert_eq!(plan.cgs[20].state, 5);
        assert_eq!(plan.cgs[20].counter, 6);
        assert_eq!(plan.cgs[20].name.as_slice(), &b"BT.MASKkey6"[..]);

        // Lazy: all prefixes empty -> @1273 is never read, even if it is
        // absent/wrong-shaped; counts are zero and no CG is planned.
        for k in 0..6 {
            s.write(
                at_str(roles.state_prefix[k]),
                &[3],
                &Value::Str(Vec::new()),
            )
            .unwrap();
        }
        assert!(s.remove(at(roles.anim_frames)).is_some());
        let inp = read_xyref3_store(&s, roles, 3).unwrap();
        assert_eq!(inp.counts, [0; 6]);
        assert!(compute_xyref3_plan(&inp).unwrap().cgs.is_empty());
    }

    #[test]
    fn xyref3_six_states_emit_in_order_with_lc_counters() {
        let mut inp = Xyref3Inputs {
            i: 5,
            key: b"001".to_vec(),
            state_names: std::array::from_fn(|_| b"x".to_vec()),
            counts: [2, 1, 0, 1, 3, 1],
            group_y: 70,
            btn_y: 7,
            extra: 0,
            x: None,
        };
        let p = compute_xyref3_plan(&inp).unwrap();
        assert_eq!(p.y, 77);
        assert_eq!(p.i, 5);
        assert_eq!(p.key.as_slice(), &b"001"[..]);
        let states: Vec<u8> = p.cgs.iter().map(|c| c.state).collect();
        assert_eq!(states, vec![0, 0, 1, 3, 4, 4, 4, 5]);
        let counters: Vec<i64> = p.cgs.iter().map(|c| c.counter).collect();
        assert_eq!(counters, vec![1, 2, 1, 1, 1, 2, 3, 1]);
        let names: Vec<&[u8]> = p.cgs.iter().map(|c| c.name.as_slice()).collect();
        assert_eq!(
            names,
            vec![
                &b"BT.OFF0011"[..],
                &b"BT.OFF0012"[..],
                &b"BT.OVER0011"[..],
                &b"BT.ONOV0011"[..],
                &b"BT.NA0011"[..],
                &b"BT.NA0012"[..],
                &b"BT.NA0013"[..],
                &b"BT.MASK0011"[..],
            ]
        );
        assert!(p.cgs.iter().all(|c| c.y == 77));

        // Loop counts are honoured per state: 10 stays decimal (not hex) and
        // the 10th counter is 10.
        inp.counts = [0, 0, 10, 0, 0, 0];
        let p = compute_xyref3_plan(&inp).unwrap();
        assert_eq!(p.cgs.len(), 10);
        assert_eq!(p.cgs[0].state, 2);
        assert_eq!(p.cgs[0].counter, 1);
        assert_eq!(p.cgs[0].name.as_slice(), &b"BT.ON0011"[..]);
        assert_eq!(p.cgs[9].counter, 10);
        assert_eq!(p.cgs[9].name.as_slice(), &b"BT.ON00110"[..]);
    }

    #[test]
    fn xyref3_empty_states_skip_loops_and_ignore_their_counts() {
        let mut inp = Xyref3Inputs {
            counts: [-1, 5, 0, -7, 2, 100],
            group_y: 1,
            btn_y: 2,
            ..xyref3_bare_inputs()
        };
        let p = compute_xyref3_plan(&inp).unwrap();
        assert!(p.cgs.is_empty(), "empty prefixes never run their LOOP");
        assert_eq!(p.y, 3);

        // Only the states whose prefix is non-empty participate.
        inp.state_names[0] = b"off".to_vec();
        inp.counts[0] = 2;
        let p = compute_xyref3_plan(&inp).unwrap();
        assert_eq!(p.cgs.len(), 2);
        assert!(p.cgs.iter().all(|c| c.state == 0));
    }

    #[test]
    fn xyref3_negative_or_huge_loop_counts_fall_back() {
        let mut inp = Xyref3Inputs {
            state_names: std::array::from_fn(|_| b"on".to_vec()),
            counts: [1, 0, 0, 0, 0, 0],
            ..xyref3_bare_inputs()
        };
        assert!(compute_xyref3_plan(&inp).is_some());
        inp.counts[1] = -1;
        assert!(
            compute_xyref3_plan(&inp).is_none(),
            "negative LOOP limit is an infinite loop"
        );
        inp.counts[1] = 0;
        inp.counts[2] = i64::MAX;
        assert!(compute_xyref3_plan(&inp).is_none(), "unbounded loop refused");
        inp.counts = [500_000, 500_001, 0, 0, 0, 0];
        assert!(
            compute_xyref3_plan(&inp).is_none(),
            "sum over XYREF3_MAX_CGS refused before allocating"
        );
        inp.counts = [XYREF3_MAX_CGS as i64 + 1, 0, 0, 0, 0, 0];
        assert!(compute_xyref3_plan(&inp).is_none());
    }

    #[test]
    fn xyref3_names_use_raw_cp932_key_bytes_and_decimal_counter() {
        let inp = Xyref3Inputs {
            i: 2,
            key: vec![0x82, 0xa0, b'x'],
            state_names: std::array::from_fn(|_| b"on".to_vec()),
            counts: [11, 0, 0, 0, 0, 0],
            group_y: 0,
            btn_y: 0,
            extra: 0,
            x: None,
        };
        let p = compute_xyref3_plan(&inp).unwrap();
        assert_eq!(p.cgs.len(), 11);
        assert_eq!(
            p.cgs[0].name.as_slice(),
            &[b'B', b'T', b'.', b'O', b'F', b'F', 0x82, 0xa0, b'x', b'1'][..]
        );
        assert_eq!(
            p.cgs[10].name.as_slice(),
            &[b'B', b'T', b'.', b'O', b'F', b'F', 0x82, 0xa0, b'x', b'1', b'1'][..]
        );
        // An empty key just yields the prefix + counter.
        let inp = Xyref3Inputs {
            key: Vec::new(),
            counts: [1, 0, 0, 0, 0, 0],
            ..inp
        };
        let p = compute_xyref3_plan(&inp).unwrap();
        assert_eq!(p.cgs[0].name.as_slice(), &b"BT.OFF1"[..]);
    }

    #[test]
    fn xyref3_y_add_wraps_like_the_vm() {
        let base = Xyref3Inputs {
            state_names: std::array::from_fn(|_| b"on".to_vec()),
            counts: [1, 0, 0, 0, 0, 0],
            group_y: i64::MAX,
            btn_y: 1,
            ..xyref3_bare_inputs()
        };
        let p = compute_xyref3_plan(&base).unwrap();
        assert_eq!(p.y, i64::MIN);
        assert_eq!(p.cgs[0].y, i64::MIN);

        let p = compute_xyref3_plan(&Xyref3Inputs {
            group_y: i64::MAX,
            btn_y: i64::MAX,
            ..base
        })
        .unwrap();
        assert_eq!(p.y, -2);
        assert_eq!(p.cgs[0].y, -2);
    }

    #[test]
    fn xyref3_store_gather_falls_back_on_bad_shapes_and_indexes() {
        let roles = &XYREF3_R;
        let valid = |s: &VariableStore, i: i64| read_xyref3_store(s, roles, i);
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        assert!(valid(&s, 3).is_some());

        // i bounds: negative or beyond the arrays.
        assert!(valid(&s, -1).is_none());
        assert!(valid(&s, 401).is_none());
        assert!(valid(&s, i64::MAX).is_none());

        // First call: any of the three locals missing -> fallback.
        for id in [roles.local_i, roles.local_y] {
            let mut s = xyref3_store(roles);
            xyref3_fill(&mut s, roles, 3);
            assert!(s.remove(at(id)).is_some());
            assert!(valid(&s, 3).is_none());
        }
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        assert!(s.remove(at_str(roles.local_key)).is_some());
        assert!(valid(&s, 3).is_none());

        // Wrong local type.
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        s.declare(at_str(roles.local_key), ElemType::Int, &[], &Value::Int(0));
        assert!(valid(&s, 3).is_none());

        // `$1236` / `$1219..$1224` must be 1-D STR arrays longer than i.
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        xyref3_str_1d(&mut s, roles.btn_key, 3);
        assert!(valid(&s, 3).is_none(), "key array too short for i");
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        xyref3_str_1d(&mut s, roles.state_prefix[4], 3);
        assert!(valid(&s, 3).is_none(), "prefix array too short for i");
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        s.declare(at_str(roles.state_prefix[4]), ElemType::Int, &[401], &Value::Int(0));
        assert!(valid(&s, 3).is_none(), "prefix array is INT, not STR");

        // `@1327[@1302[i]]` and `@1251[i]` bounds.
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        assert!(s.set_int_at(at(roles.group_id), 3, 257));
        assert!(valid(&s, 3).is_none(), "group id beyond @1327");
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        assert!(s.set_int_at(at(roles.group_id), 3, -1));
        assert!(valid(&s, 3).is_none(), "negative group id");
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        xyref3_int_1d(&mut s, roles.btn_y, 3);
        assert!(valid(&s, 3).is_none(), "btn_y array too short for i");

        // `@1273[i][0..6]` is needed only when a state is active.
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        s.declare(at(roles.anim_frames), ElemType::Int, &[401, 5], &Value::Int(0));
        assert!(valid(&s, 3).is_none(), "@1273 needs 6 columns");
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        s.declare(at(roles.anim_frames), ElemType::Int, &[3, 6], &Value::Int(0));
        assert!(valid(&s, 3).is_none(), "@1273 has no row i=3");

        // With every prefix empty, the broken @1273 is not needed.
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        s.remove(at(roles.anim_frames));
        for k in 0..6 {
            s.write(
                at_str(roles.state_prefix[k]),
                &[3],
                &Value::Str(Vec::new()),
            )
            .unwrap();
        }
        assert!(valid(&s, 3).is_some(), "empty states never read @1273");
    }

    #[test]
    fn xyref3_binding_and_config_bits() {
        // Bit 1 is reserved for FN_MOUSECHECK (perf/fast4-mouse); XYREF3 is bit 2.
        assert_eq!(FN_XYREF3, 1 << 2);
        assert_ne!(FN_XYREF3 & ALL_NATIVE_BITS, 0);
        assert_eq!(FN_KEYCHECK & FN_XYREF3, 0);
        let b = &XYREF3_BINDINGS[0];
        assert_eq!(b.label, "es.BT.XYREF3");
        assert_eq!(b.entry_pc, 3235);
        assert_eq!(b.exit_pc, 3270);
        assert_eq!(b.version, 481);
        assert_eq!(b.groups, 3634);
        assert_eq!(b.script_fp, 0x9016_a06f_ce34_2555);
        assert_eq!(b.body_fp, 0xe562_9f57_5a3b_a4ff);
        assert_eq!(b.cg_pcs, [3240, 3245, 3250, 3255, 3260, 3265]);
        assert!(b.cg_pcs.iter().all(|&pc| pc > b.entry_pc && pc < b.exit_pc));
        assert_eq!(b.cg_name_kind, 0);
        assert_eq!(b.cg_y_kind, 5);
        let r = &b.roles;
        assert_eq!(r.lc, 48);
        assert_eq!(r.if_tail, 113);
        assert_eq!(r.group_id, 1302);
        assert_eq!(r.group_y, 1327);
        assert_eq!(r.btn_y, 1251);
        assert_eq!(r.btn_key, 1236);
        assert_eq!(r.state_prefix, [1219, 1220, 1221, 1222, 1223, 1224]);
        assert_eq!(r.anim_frames, 1273);
        assert_eq!((r.local_i, r.local_key, r.local_y), (1610, 1611, 1612));
        assert!(XYREF3_PREFIXES.iter().all(|p| !p.is_empty()));
        let b2 = &XYREF3_BINDINGS[1];
        assert_eq!(b2.label, "es.BT.XYREF2");
        assert_eq!(b2.entry_pc, 3199);
        assert_eq!(b2.exit_pc, 3234);
        assert_eq!(b2.body_fp, 0xc0ca_480b_4c39_d79f);
        assert_eq!(b2.bit, FN_XYREF2);
        assert_eq!(b2.cg_x_kind, None);
        assert_eq!(b2.cg_y_kind, 4);
        assert_eq!(b2.cg_pcs, [3204, 3209, 3214, 3219, 3224, 3229]);
        assert!(!b2.roles.has_x);
        assert_eq!((b2.roles.local_i, b2.roles.local_key, b2.roles.local_y), (1607, 1608, 1609));
        assert_eq!((b2.roles.group_y, b2.roles.btn_y, b2.roles.coord_extra), (1326, 1250, 1309));
    }

    #[test]
    fn xyref2_gathers_coord_and_plans_name() {
        let roles = &SUMMER_XYREF2_ROLES;
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        let inp = read_xyref3_store(&s, roles, 3).unwrap();
        assert_eq!(inp.extra, 7);
        assert_eq!(inp.x, None);
        assert_eq!((inp.group_y, inp.btn_y, inp.extra), (100, 23, 7));
        let p = compute_xyref3_plan(&inp).unwrap();
        assert_eq!(p.x, None);
        assert_eq!(p.y, 130);
        assert_eq!(p.cgs.len(), 21);
        assert!(p.cgs.iter().all(|c| c.x.is_none() && c.y == 130));
        assert_eq!(p.cgs[0].name.as_slice(), &b"BT.OFFkey1"[..]);
        assert_eq!(p.cgs[20].name.as_slice(), &b"BT.MASKkey6"[..]);
    }

    #[test]
    fn xyref2_falls_back_on_bad_coord_shapes() {
        let roles = &SUMMER_XYREF2_ROLES;
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        assert!(read_xyref3_store(&s, roles, 3).is_some());
        // group origin array (@1326) too short for the group id 5.
        xyref3_int_1d(&mut s, roles.group_y, 5);
        assert!(read_xyref3_store(&s, roles, 3).is_none());
        // button coordinate array (@1250) too short for i=3.
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        xyref3_int_1d(&mut s, roles.btn_y, 3);
        assert!(read_xyref3_store(&s, roles, 3).is_none());
        // extra coordinate array (@1309) too short for i=3.
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        xyref3_int_1d(&mut s, roles.coord_extra, 3);
        assert!(read_xyref3_store(&s, roles, 3).is_none());
        // local_y (@1609) missing (first call) -> fallback.
        let mut s = xyref3_store(roles);
        xyref3_fill(&mut s, roles, 3);
        assert!(s.remove(at(roles.local_y)).is_some());
        assert!(read_xyref3_store(&s, roles, 3).is_none());
    }
}

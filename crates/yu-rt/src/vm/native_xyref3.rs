//! X55 P2 pilot: native whole-function XYREF3 for Summer v481 (Fast5 logic,
//! adapted to v2 API). Enabled by default, disable with `X55_NATIVE_XYREF3=0`; fingerprint gated.

use super::{ExecState, Vm};
use crate::event::ArgValue;
use crate::value::{ElemType, Value, VarRef, VarSpace};

#[inline]
fn at(id: u16) -> VarRef { VarRef::new(VarSpace::At, id) }
#[inline]
fn at_str(id: u16) -> VarRef { VarRef::new(VarSpace::Dollar, id) }
fn is_int_scalar(shape: Option<(ElemType, &[usize])>) -> bool { matches!(shape, Some((ElemType::Int, dims)) if dims.is_empty()) }
fn is_str_scalar(shape: Option<(ElemType, &[usize])>) -> bool { matches!(shape, Some((ElemType::Str, dims)) if dims.is_empty()) }
const FN_XYREF3: u64 = 1 << 2;
const FN_XYREF2: u64 = 1 << 3;

const FNV1A_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;
#[inline]
fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 { for &byte in bytes { hash ^= u64::from(byte); hash = hash.wrapping_mul(FNV1A_PRIME); } hash }
fn script_fingerprint(script: &crate::tables::ScriptFile) -> u64 {
    let mut hash = FNV1A_OFFSET;
    hash = fnv1a(hash, &script.version.to_le_bytes());
    hash = fnv1a(hash, &(script.groups.len() as u64).to_le_bytes());
    for group in &script.groups { hash = fnv1a(hash, &[group.opcode, group.window_count]); hash = fnv1a(hash, &group.param.to_le_bytes()); }
    hash = fnv1a(hash, &(script.windows.len() as u64).to_le_bytes());
    for window in &script.windows { hash = fnv1a(hash, &[window.kind, window.flag]); hash = fnv1a(hash, &window.slot.to_le_bytes()); hash = fnv1a(hash, &window.length.to_le_bytes()); hash = fnv1a(hash, &window.offset.to_le_bytes()); }
    for pc in 0..script.groups.len() { for window in script.group_windows(pc) { match script.window_payload(window) { Some(p) => { hash = fnv1a(hash, &(p.len() as u64).to_le_bytes()); hash = fnv1a(hash, p); }, None => hash = fnv1a(hash, &[0xff; 8]) } } }
    hash
}
fn body_fingerprint(script: &crate::tables::ScriptFile, lo: u32, hi: u32) -> u64 {
    let lo = lo as usize; let hi = hi as usize;
    if lo > hi || hi >= script.groups.len() { return 0; }
    let mut hash = FNV1A_OFFSET;
    hash = fnv1a(hash, &script.version.to_le_bytes()); hash = fnv1a(hash, &((hi - lo + 1) as u64).to_le_bytes());
    for pc in lo..=hi { let g=&script.groups[pc]; hash=fnv1a(hash,&[g.opcode,g.window_count]); hash=fnv1a(hash,&g.param.to_le_bytes()); }
    let nw: u64=(lo..=hi).map(|pc| u64::from(script.groups[pc].window_count)).sum(); hash=fnv1a(hash,&nw.to_le_bytes());
    for pc in lo..=hi { for w in script.group_windows(pc) { hash=fnv1a(hash,&[w.kind,w.flag]); hash=fnv1a(hash,&w.slot.to_le_bytes()); hash=fnv1a(hash,&w.length.to_le_bytes()); hash=fnv1a(hash,&w.offset.to_le_bytes()); } }
    for pc in lo..=hi { for w in script.group_windows(pc) { match script.window_payload(w) { Some(p) => { hash=fnv1a(hash,&(p.len() as u64).to_le_bytes()); hash=fnv1a(hash,p); }, None => hash=fnv1a(hash,&[0xff;8]) } } }
    hash
}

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

impl Vm {
    #[inline]
    fn native_xyref3_enabled() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| !matches!(std::env::var("X55_NATIVE_XYREF3").ok().as_deref(), Some("0" | "off" | "false" | "no")))
    }

    fn xyref3_identity_matches(&mut self, script_id: u32, b: &Xyref3Binding) -> bool {
        if let Some((sid, _, _, ok)) = self.native_xyref3_identity {
            if sid == script_id { return ok; }
        }
        let (whole, body, ok) = {
            let Some(script) = self.tables.script(script_id) else { return false; };
            if script.version != b.version || script.group_count() != b.groups {
                (0u64, 0u64, false)
            } else {
                let whole = script_fingerprint(script);
                let body = body_fingerprint(script, b.entry_pc, b.exit_pc);
                (whole, body, whole == b.script_fp && body == b.body_fp)
            }
        };
        self.native_xyref3_identity = Some((script_id, whole, body, ok));
        eprintln!("[x55-xy3] identity script={} whole=0x{:016x} body=0x{:016x} ok={}", script_id, whole, body, ok);
        ok
    }

    fn xy_int_2d_dims(&self, id: u16) -> Option<(usize, usize)> {
        let (ty, dims) = self.store.shape(at(id))?;
        if ty != ElemType::Int || dims.len() != 2 { return None; }
        Some((dims[0], dims[1]))
    }
    #[inline]
    fn xy_int_2d_get(&self, id: u16, row: usize, col: usize) -> Option<i64> {
        self.store
            .read_indexed_int(at(id), &[row as i64, col as i64])
    }
    #[inline]
    fn xy_int_at(&self, id: u16, index: i64) -> Option<i64> {
        self.store.read_indexed_int(at(id), &[index])
    }

    fn xy_gather_inputs(&self, st: &ExecState, roles: &Xyref3Roles) -> Option<Xyref3Inputs> {
        let i = match st.frames.last().and_then(|f| f.arg(0)) {
            Some(Value::Int(v)) => *v,
            Some(_) => return None,
            None => 0,
        };
        if self.store.read_indexed_int(at(roles.if_tail), &[]).is_none() {
            match self.read_var(st, at(roles.if_tail), &[]) {
                Ok(Value::Int(_)) | Ok(Value::Float(_)) => {}
                _ => return None,
            }
        }
        if i < 0 { return None; }
        let iu = usize::try_from(i).ok()?;
        if !is_int_scalar(self.store.shape(at(roles.local_i)))
            || !is_str_scalar(self.store.shape(at_str(roles.local_key)))
            || !is_int_scalar(self.store.shape(at(roles.local_y)))
            || (roles.has_x && !is_int_scalar(self.store.shape(at(roles.local_x))))
        { return None; }
        // read strings via store.read after shape check
        let read_str = |id: u16| -> Option<Vec<u8>> {
            match self.store.shape(at_str(id)) {
                Some((ElemType::Str, dims)) if dims.len() == 1 && dims[0] > iu => {}
                _ => return None,
            }
            match self.store.read(at_str(id), &[i]) { Ok(Value::Str(b)) => Some(b), _ => None }
        };
        let key = read_str(roles.btn_key)?;
        let mut state_names: [Vec<u8>; 6] = std::array::from_fn(|_| Vec::new());
        for k in 0..6 { state_names[k] = read_str(roles.state_prefix[k])?; }
        let gid = self.xy_int_at(roles.group_id, i)?;
        if gid < 0 { return None; }
        let gu = usize::try_from(gid).ok()?;
        let group_y = self.xy_int_at(roles.group_y, gid)?;
        let btn_y = self.xy_int_at(roles.btn_y, i)?;
        let extra = if roles.coord_extra != 0 {
            if self.xy_int_at(roles.coord_extra, i).is_none() { return None; }
            self.xy_int_at(roles.coord_extra, i)?
        } else { 0 };
        let x = if roles.has_x {
            let group_x = self.xy_int_at(roles.group_x, gid)?;
            let btn_x = self.xy_int_at(roles.btn_x, i)?;
            Some(group_x.wrapping_add(btn_x))
        } else { None };
        let mut counts = [0i64; 6];
        if state_names.iter().any(|s| !s.is_empty()) {
            let (rows, cols) = self.xy_int_2d_dims(roles.anim_frames)?;
            if rows <= iu || cols < 6 { return None; }
            for k in 0..6 { counts[k] = self.xy_int_2d_get(roles.anim_frames, iu, k)?; }
        }
        Some(Xyref3Inputs { i, key, state_names, counts, group_y, btn_y, extra, x })
    }

    fn xy_commit(&mut self, st: &mut ExecState, b: &Xyref3Binding, plan: &Xyref3Plan) -> bool {
        let roles = &b.roles;
        if !is_int_scalar(self.store.shape(at(roles.local_i)))
            || !is_str_scalar(self.store.shape(at_str(roles.local_key)))
            || !is_int_scalar(self.store.shape(at(roles.local_y)))
            || (roles.has_x && !is_int_scalar(self.store.shape(at(roles.local_x))))
        { return false; }
        if !self.store.write_scalar_int(at(roles.local_i), plan.i) { return false; }
        if self.store.write(at_str(roles.local_key), &[], &Value::Str(plan.key.clone())).is_err() { return false; }
        if roles.has_x {
            let Some(x) = plan.x else { return false; };
            if !self.store.write_scalar_int(at(roles.local_x), x) { return false; }
        }
        if !self.store.write_scalar_int(at(roles.local_y), plan.y) { return false; }
        for cg in &plan.cgs {
            let pc = b.cg_pcs[cg.state as usize];
            self.cur_script = st.script_id;
            self.cur_pc = pc;
            let mut args: smallvec::SmallVec<[ArgValue; 3]> = smallvec::SmallVec::new();
            args.push(ArgValue::new(b.cg_name_kind, Value::Str(cg.name.clone())));
            if let Some(xk) = b.cg_x_kind {
                let Some(xv) = cg.x else { return false; };
                args.push(ArgValue::new(xk, Value::Int(xv)));
            }
            args.push(ArgValue::new(b.cg_y_kind, Value::Int(cg.y)));
            self.emit_domain_borrowed_slice(crate::event::Domain::Graphics, "CG", &args);
        }
        st.pc = b.exit_pc;
        true
    }

    pub(super) fn try_native_xyref3_entry(&mut self, st: &mut ExecState, script_id: u32, pc: u32) -> bool {
        if !Self::native_xyref3_enabled() || pc != 3235 { return false; }
        if self.record_events || self.prof_commands { return false; }
        let b = &XYREF3_BINDINGS[0];
        if !self.xyref3_identity_matches(script_id, b) { return false; }
        let Some(inputs) = self.xy_gather_inputs(st, &b.roles) else { return false; };
        let Some(plan) = compute_xyref3_plan(&inputs) else { return false; };
        self.xy_commit(st, b, &plan)
    }
}

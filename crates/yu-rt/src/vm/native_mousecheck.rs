//! X55 P2: native whole-function fast path for Fast5 `es.BT.MOUSECHECK`
//! (Summer v481).  Ported from fast5 `vm/native.rs` roles/plan/gather to the
//! official v2 VM store/input/Plan APIs.
//! Enabled by default, disable with `X55_NATIVE_MOUSECHECK=0`.  Fingerprint gated (whole script + body).
//! Every precheck/query failure falls back to the interpreter (returns false).

use super::{ExecState, Vm};
use crate::event::ArgValue;
use crate::value::{ElemType, Value, VarRef, VarSpace, VariableStore};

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

fn script_fingerprint(script: &crate::tables::ScriptFile) -> u64 {
    let mut hash = FNV1A_OFFSET;
    hash = fnv1a(hash, &script.version.to_le_bytes());
    hash = fnv1a(hash, &(script.groups.len() as u64).to_le_bytes());
    for group in &script.groups {
        hash = fnv1a(hash, &[group.opcode, group.window_count]);
        hash = fnv1a(hash, &group.param.to_le_bytes());
    }
    hash = fnv1a(hash, &(script.windows.len() as u64).to_le_bytes());
    for window in &script.windows {
        hash = fnv1a(hash, &[window.kind, window.flag]);
        hash = fnv1a(hash, &window.slot.to_le_bytes());
        hash = fnv1a(hash, &window.length.to_le_bytes());
        hash = fnv1a(hash, &window.offset.to_le_bytes());
    }
    for pc in 0..script.groups.len() {
        for window in script.group_windows(pc) {
            match script.window_payload(window) {
                Some(p) => {
                    hash = fnv1a(hash, &(p.len() as u64).to_le_bytes());
                    hash = fnv1a(hash, p);
                }
                None => hash = fnv1a(hash, &[0xff; 8]),
            }
        }
    }
    hash
}

fn body_fingerprint(script: &crate::tables::ScriptFile, lo: u32, hi: u32) -> u64 {
    let lo = lo as usize;
    let hi = hi as usize;
    if lo > hi || hi >= script.groups.len() {
        return 0;
    }
    let mut hash = FNV1A_OFFSET;
    hash = fnv1a(hash, &script.version.to_le_bytes());
    hash = fnv1a(hash, &((hi - lo + 1) as u64).to_le_bytes());
    for pc in lo..=hi {
        let g = &script.groups[pc];
        hash = fnv1a(hash, &[g.opcode, g.window_count]);
        hash = fnv1a(hash, &g.param.to_le_bytes());
    }
    let nw: u64 = (lo..=hi).map(|pc| u64::from(script.groups[pc].window_count)).sum();
    hash = fnv1a(hash, &nw.to_le_bytes());
    for pc in lo..=hi {
        for w in script.group_windows(pc) {
            hash = fnv1a(hash, &[w.kind, w.flag]);
            hash = fnv1a(hash, &w.slot.to_le_bytes());
            hash = fnv1a(hash, &w.length.to_le_bytes());
            hash = fnv1a(hash, &w.offset.to_le_bytes());
        }
    }
    for pc in lo..=hi {
        for w in script.group_windows(pc) {
            match script.window_payload(w) {
                Some(p) => {
                    hash = fnv1a(hash, &(p.len() as u64).to_le_bytes());
                    hash = fnv1a(hash, p);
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
fn is_int_scalar(shape: Option<(ElemType, &[usize])>) -> bool {
    matches!(shape, Some((ElemType::Int, dims)) if dims.is_empty())
}
fn is_str_scalar(shape: Option<(ElemType, &[usize])>) -> bool {
    matches!(shape, Some((ElemType::Str, dims)) if dims.is_empty())
}

/// Role-mapped variable ids for `es.BT.MOUSECHECK` (Summer v481).
#[derive(Clone, Copy, Debug)]
pub(crate) struct MouseCheckRoles {
    pub lc: u16,
    pub mouse_x: u16,
    pub mouse_y: u16,
    pub mouse_l: u16,
    pub screen_sx: u16,
    pub screen_sy: u16,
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
    pub mask_key: u16,
    pub layer_key: u16,
    pub anim_frames: u16,
    pub int_locals: [u16; 7],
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

const MOUSECHECK_BINDINGS: &[MouseCheckBinding] = &[MouseCheckBinding {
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MouseCheckPlan {
    pub locals: [i64; 7],
    pub layer_key: Vec<u8>,
    pub write_mouse_l: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MouseCheckQuery {
    pub name: Vec<u8>,
    pub slot: u8,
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

fn compute_mousecheck_plan<F>(
    inp: &MouseCheckInputs,
    mut query: F,
) -> Option<MouseCheckPlan>
where
    F: FnMut(MouseCheckQuery) -> Option<i64>,
{
    if inp.pint2 != 0 {
        return None;
    }
    let rect_x = inp.group_x.wrapping_add(inp.btn_x).wrapping_add(inp.offset_x);
    let rect_y = inp.group_y.wrapping_add(inp.btn_y).wrapping_add(inp.offset_y);
    let in_rect = inp.mouse_x >= rect_x
        && inp.mouse_x <= rect_x.wrapping_add(inp.size_w)
        && inp.mouse_y >= rect_y
        && inp.mouse_y <= rect_y.wrapping_add(inp.size_h);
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
    let inside_window = inp.mouse_x >= 0
        && inp.mouse_y >= 0
        && inp.mouse_x < inp.screen_sx
        && inp.mouse_y < inp.screen_sy;
    let hover = ((cginfo >= inp.threshold) as i64) & (inside_window as i64) != 0;
    let mut click = false;
    let mut write_mouse_l = false;
    if hover {
        if inp.btflag == 0 {
            if inp.mouse_l == 1 {
                if inp.consume == 0 {
                    write_mouse_l = true;
                }
                click = true;
            }
        } else if inp.mouse_l > 0 {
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

fn read_mousecheck_store(
    store: &VariableStore,
    roles: &MouseCheckRoles,
    i: i64,
    pint2: i64,
    onmouse2_slot: u8,
    onmouse_slot: u8,
) -> Option<MouseCheckInputs> {
    if !(0..401).contains(&i) {
        return None;
    }
    let iu = i as usize;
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
    let (anim_rows, anim_cols) = match store.shape(at(roles.anim_frames)) {
        Some((ElemType::Int, dims)) if dims.len() == 2 => (dims[0], dims[1]),
        _ => return None,
    };
    if anim_rows < 401 || anim_cols < 6 {
        return None;
    }
    if !is_int_scalar(store.shape(at(roles.screen_sx)))
        || !is_int_scalar(store.shape(at(roles.screen_sy)))
    {
        return None;
    }

    let group = store.read_indexed_int(at(roles.group_id), &[i])?;
    if !(0..257).contains(&group) {
        return None;
    }
    let is_mask = !store.read_indexed_str_ref(at_str(roles.mask_key), &[i])?.is_empty();
    let layer_key = store.read_indexed_str_owned(at_str(roles.layer_key), &[i])?;

    Some(MouseCheckInputs {
        i,
        pint2,
        mouse_x: 0,
        mouse_y: 0,
        mouse_l: 0,
        screen_sx: store.scalar_int(at(roles.screen_sx))?,
        screen_sy: store.scalar_int(at(roles.screen_sy))?,
        group_x: store.read_indexed_int(at(roles.group_origin_x), &[group])?,
        group_y: store.read_indexed_int(at(roles.group_origin_y), &[group])?,
        btn_x: store.read_indexed_int(at(roles.btn_x), &[i])?,
        btn_y: store.read_indexed_int(at(roles.btn_y), &[i])?,
        offset_x: store.read_indexed_int(at(roles.offset_x), &[i])?,
        offset_y: store.read_indexed_int(at(roles.offset_y), &[i])?,
        size_w: store.read_indexed_int(at(roles.size_w), &[i])?,
        size_h: store.read_indexed_int(at(roles.size_h), &[i])?,
        threshold: store.read_indexed_int(at(roles.threshold), &[i])?,
        consume: store.read_indexed_int(at(roles.consume), &[i])?,
        btflag: store.read_indexed_int(at(roles.btflag), &[i])?,
        is_mask,
        anim_off: store.read_indexed_int(at(roles.anim_frames), &[iu as i64, 0])?,
        anim_mask: store.read_indexed_int(at(roles.anim_frames), &[iu as i64, 5])?,
        layer_key,
        onmouse2_slot,
        onmouse_slot,
    })
}

impl Vm {
    #[inline]
    fn native_mousecheck_enabled() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| !matches!(std::env::var("X55_NATIVE_MOUSECHECK").ok().as_deref(), Some("0" | "off" | "false" | "no")))
    }

    fn mousecheck_identity_matches(&mut self, script_id: u32, b: &MouseCheckBinding) -> bool {
        if let Some((sid, _, _, ok)) = self.native_mousecheck_identity {
            if sid == script_id {
                return ok;
            }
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
        self.native_mousecheck_identity = Some((script_id, whole, body, ok));
        eprintln!(
            "[x55-mc] identity script={} whole=0x{:016x} body=0x{:016x} want_whole=0x{:016x} want_body=0x{:016x} ok={}",
            script_id, whole, body, b.script_fp, b.body_fp, ok
        );
        ok
    }

    #[inline]
    fn mc_read_int(&self, st: &ExecState, id: u16) -> Option<i64> {
        if let Some(v) = self.store.read_indexed_int(at(id), &[]) {
            return Some(v);
        }
        match self.read_var(st, at(id), &[]) {
            Ok(Value::Int(v)) => Some(v),
            _ => None,
        }
    }

    fn gather_mousecheck_inputs(
        &self,
        st: &ExecState,
        b: &MouseCheckBinding,
    ) -> Option<MouseCheckInputs> {
        let frame = st.frames.last()?;
        let i = match frame.arg(0) {
            Some(Value::Int(v)) => *v,
            _ => return None,
        };
        let pint2 = match frame.arg(1) {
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
        inp.mouse_x = self.mc_read_int(st, b.roles.mouse_x)?;
        inp.mouse_y = self.mc_read_int(st, b.roles.mouse_y)?;
        inp.mouse_l = self.mc_read_int(st, b.roles.mouse_l)?;
        Some(inp)
    }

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

    fn commit_mousecheck(
        &mut self,
        st: &mut ExecState,
        b: &MouseCheckBinding,
        plan: &MouseCheckPlan,
    ) -> bool {
        for (k, &id) in b.roles.int_locals.iter().enumerate() {
            if !self.store.write_scalar_int(at(id), plan.locals[k]) {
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
            self.input_state_mut().set_counter("MOUSE_L", 2);
        }
        st.pc = b.exit_pc;
        true
    }

    /// Called at MOUSECHECK entry (pc 2828) from Plan fast, batch-fast and
    /// reference paths.  Returns true iff the whole function was replaced.
    pub(super) fn try_native_mousecheck_entry(
        &mut self,
        st: &mut ExecState,
        script_id: u32,
        pc: u32,
    ) -> bool {
        if !Self::native_mousecheck_enabled() || pc != 2828 {
            return false;
        }
        if self.record_events || self.prof_commands {
            return false;
        }
        let b = &MOUSECHECK_BINDINGS[0];
        if !self.mousecheck_identity_matches(script_id, b) {
            return false;
        }
        let Some(inputs) = self.gather_mousecheck_inputs(st, b) else { return false; };
        let plan = compute_mousecheck_plan(&inputs, |q| self.query_mousecheck_cginfo(b, q));
        let Some(plan) = plan else { return false; };
        let ok = self.commit_mousecheck(st, b, &plan);
        if ok {
            static HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n < 3 || n % 10000 == 0 {
                eprintln!("[x55-mc] hit={} hover={} click={} write_mouse_l={} cginfo={}", n + 1, plan.locals[5], plan.locals[6], plan.write_mouse_l, plan.locals[2]);
            }
        }
        ok
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn base_inputs() -> MouseCheckInputs {
        MouseCheckInputs {
            i: 3,
            pint2: 0,
            mouse_x: 120,
            mouse_y: 80,
            mouse_l: 1,
            screen_sx: 1152,
            screen_sy: 720,
            group_x: 100,
            group_y: 50,
            btn_x: 10,
            btn_y: 20,
            offset_x: 0,
            offset_y: 0,
            size_w: 40,
            size_h: 30,
            threshold: 5,
            consume: 0,
            btflag: 0,
            is_mask: false,
            anim_off: 7,
            anim_mask: 9,
            layer_key: b"BTN.X".to_vec(),
            onmouse2_slot: 24,
            onmouse_slot: 23,
        }
    }

    #[test]
    fn hit_off_query_trigger_writes_mouse_l() {
        let inp = base_inputs();
        let mut got = None;
        let p = compute_mousecheck_plan(&inp, |q| {
            got = Some(q);
            Some(10)
        })
        .unwrap();
        let q = got.unwrap();
        assert_eq!(q.name, b"BT.OFFBTN.X7");
        assert_eq!(q.slot, 24);
        assert!(!q.is_mask);
        assert_eq!(p.locals, [3, 0, 10, 110, 70, 1, 1]);
        assert_eq!(p.layer_key, b"BTN.X");
        assert!(p.write_mouse_l);
    }

    #[test]
    fn outside_rect_skips_query_and_uses_minus_one() {
        let mut inp = base_inputs();
        inp.mouse_x = 160; // rect inclusive is 110..=150
        let p = compute_mousecheck_plan(&inp, |_| panic!("query outside rect")).unwrap();
        assert_eq!(p.locals[2], -1);
        assert_eq!(p.locals[5], 0);
        assert_eq!(p.locals[6], 0);
        assert!(!p.write_mouse_l);
    }

    #[test]
    fn consume_prevents_mouse_l_write_but_still_clicks() {
        let mut inp = base_inputs();
        inp.consume = 1;
        let p = compute_mousecheck_plan(&inp, |_| Some(5)).unwrap();
        assert_eq!(p.locals[5], 1);
        assert_eq!(p.locals[6], 1);
        assert!(!p.write_mouse_l);
    }

    #[test]
    fn mask_query_uses_mask_frame_and_onmouse_slot() {
        let mut inp = base_inputs();
        inp.is_mask = true;
        let mut got = None;
        compute_mousecheck_plan(&inp, |q| {
            got = Some(q);
            Some(5)
        })
        .unwrap();
        let q = got.unwrap();
        assert_eq!(q.name, b"BT.MASKBTN.X9");
        assert_eq!(q.slot, 23);
        assert!(q.is_mask);
    }

    #[test]
    fn hold_mode_btflag_clicks_without_edge_write() {
        let mut inp = base_inputs();
        inp.btflag = 1;
        inp.mouse_l = 2;
        let p = compute_mousecheck_plan(&inp, |_| Some(5)).unwrap();
        assert_eq!(p.locals[6], 1);
        assert!(!p.write_mouse_l);
    }

    #[test]
    fn window_bounds_half_open_and_pint2_fallback() {
        let mut inp = base_inputs();
        inp.mouse_x = 1152;
        inp.screen_sx = 1152;
        let p = compute_mousecheck_plan(&inp, |_| Some(5)).unwrap();
        assert_eq!(p.locals[5], 0);
        inp.pint2 = 1;
        assert!(compute_mousecheck_plan(&inp, |_| Some(5)).is_none());
        inp.pint2 = 0;
        inp.mouse_x = 120; // inside rect: query runs and its failure must fall back
        assert!(compute_mousecheck_plan(&inp, |_| None).is_none());
    }
}

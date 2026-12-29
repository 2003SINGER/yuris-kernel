//! X55 P2 pilot: native whole-function fast path for Fast5 `es.BT.KEYCHECK`
//! (Summer v481).  Lifted pure plan/roles from our fast5 `vm/native.rs`;
//! adapted to the official v2 VM store/input/Plan APIs.
//! Enabled by default, disable with `X55_NATIVE_KEYCHECK=0`.  Only executes after whole-script and
//! body FNV fingerprints match the registered Summer binding; otherwise the
//! interpreter/Plan IR runs unchanged.

use super::{Cmd, ExecState, Vm};
use crate::event::ArgValue;
use crate::task::StepOutcome;
use crate::value::{ElemType, Value, VarRef, VarSpace};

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

impl Vm {
    #[inline]
    fn native_keycheck_enabled() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| !matches!(std::env::var("X55_NATIVE_KEYCHECK").ok().as_deref(), Some("0" | "off" | "false" | "no")))
    }

    fn keycheck_identity_matches(&mut self, script_id: u32, b: &KeyCheckBinding) -> bool {
        if let Some((sid, _, _, ok)) = self.native_keycheck_identity {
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
        self.native_keycheck_identity = Some((script_id, whole, body, ok));
        eprintln!(
            "[x55-kc] identity script={} version={} groups={} whole=0x{:016x} body=0x{:016x} want_whole=0x{:016x} want_body=0x{:016x} ok={}",
            script_id, b.version, b.groups, whole, body, b.script_fp, b.body_fp, ok
        );
        ok
    }

    #[inline]
    fn read_int_sys(&self, st: &ExecState, id: u16, indices: &[i64]) -> Option<i64> {
        // Fast path: roles are all non-system @int variables. Direct Store
        // indexed-int read avoids `read_var` → `Value` clone/diagnostic path;
        // fall back to read_var for any system variable or unusual slot.
        if let Some(v) = self.store.read_indexed_int(at(id), indices) {
            return Some(v);
        }
        match self.read_var(st, at(id), indices) {
            Ok(Value::Int(v)) => Some(v),
            _ => None,
        }
    }

    fn int_2d_dims(&self, id: u16) -> Option<(usize, usize)> {
        let (ty, dims) = self.store.shape(at(id))?;
        if ty != ElemType::Int || dims.len() != 2 { return None; }
        Some((dims[0], dims[1]))
    }
    fn int_array_len(&self, id: u16) -> Option<usize> {
        let (ty, dims) = self.store.shape(at(id))?;
        if ty != ElemType::Int || dims.len() != 1 { return None; }
        Some(dims[0])
    }
    #[inline]
    fn int_at(&self, id: u16, index: i64) -> Option<i64> {
        self.store.read_indexed_int(at(id), &[index])
    }
    #[inline]
    fn int_2d_get(&self, id: u16, row: usize, col: usize) -> Option<i64> {
        self.store
            .read_indexed_int(at(id), &[row as i64, col as i64])
    }
    fn set_int_scalar(&mut self, id: u16, v: i64) -> bool {
        self.store.write_scalar_int(at(id), v)
    }

    fn read_window_flags(&mut self, b: &KeyCheckBinding) -> Option<(i64, i64)> {
        let mut host = self.graphics_host.take()?;
        let q1 = host.query("WINDOWINFO", &[
            ArgValue::new(0, Value::Int(0)),
            ArgValue::new(b.fullscreen_slot, Value::Int(1)),
        ]);
        let q2 = host.query("WINDOWINFO", &[
            ArgValue::new(0, Value::Int(0)),
            ArgValue::new(b.fullscreen2_slot, Value::Int(1)),
        ]);
        self.graphics_host = Some(host);
        match (q1, q2) {
            (Ok(Value::Int(a)), Ok(Value::Int(c))) => Some((a, c)),
            _ => None,
        }
    }

    fn gather_keycheck_inputs(&self, st: &ExecState, roles: &KeyCheckRoles) -> Option<KeyCheckInputs> {
        let i = match st.frames.last().and_then(|f| f.arg(0).cloned()) {
            Some(Value::Int(v)) => v,
            _ => return None,
        };
        let iu = usize::try_from(i).ok()?;
        for id in roles.locals {
            if !is_int_scalar(self.store.shape(at(id))) { return None; }
        }
        let (rows1, cols1) = self.int_2d_dims(roles.bind1)?;
        let (rows2, cols2) = self.int_2d_dims(roles.bind2)?;
        if rows1 <= iu || cols1 < 8 || rows2 <= iu || cols2 < 8 { return None; }
        let mut inp = KeyCheckInputs::default();
        inp.i = i;
        inp.bind1[0] = self.int_2d_get(roles.bind1, iu, 0)?;
        inp.bind2[0] = self.int_2d_get(roles.bind2, iu, 0)?;
        inp.key_alt = self.read_int_sys(st, roles.key_alt, &[])?;
        if inp.key_alt > 0 { return Some(inp); }
        if inp.bind1[0] > 0 {
            let (rows3, cols3) = self.int_2d_dims(roles.combo_len)?;
            if rows3 <= iu || cols3 < 8 { return None; }
            let btflag_len = self.int_array_len(roles.btflag)?;
            if btflag_len <= iu { return None; }
            let powers_len = self.int_array_len(roles.powers)?;
            if powers_len < 49 { return None; }
            let (cfg_rows, cfg_cols) = self.int_2d_dims(roles.config)?;
            if cfg_rows < 142 || cfg_cols < 3 { return None; }
            for col in 0..8 {
                inp.bind1[col] = self.int_2d_get(roles.bind1, iu, col)?;
                inp.lens[col] = self.int_2d_get(roles.combo_len, iu, col)?;
            }
            if inp.lens.iter().any(|&l| !(0..=4).contains(&l)) { return None; }
            inp.powers = [
                self.int_at(roles.powers, 0)?,
                self.int_at(roles.powers, 16)?,
                self.int_at(roles.powers, 32)?,
                self.int_at(roles.powers, 48)?,
            ];
            if inp.powers.iter().any(|&p| p == 0) { return None; }
            inp.btflag = self.int_at(roles.btflag, i)?;
            inp.screen_sx = self.store.scalar_int(at(roles.screen_sx))?;
            inp.screen_sy = self.store.scalar_int(at(roles.screen_sy))?;
            inp.config_portal = self.int_2d_get(roles.config, 141, 2)?;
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
                inp.bind2[col] = self.int_2d_get(roles.bind2, iu, col)?;
            }
        }
        Some(inp)
    }

    fn commit_keycheck(&mut self, st: &mut ExecState, b: &KeyCheckBinding, plan: &KeyCheckPlan) -> bool {
        for (k, &id) in b.roles.locals.iter().enumerate() {
            if !self.set_int_scalar(id, plan.locals[k]) { return false; }
        }
        for &code in &plan.writes[..plan.write_count] {
            self.input_state_mut().set_counter_code(code, 2);
        }
        st.pc = b.exit_pc;
        true
    }

    /// Called at KEYCHECK entry (pc 2755) from the Plan fast, batch-fast and
    /// reference paths.  Returns true iff the whole function body was replaced
    /// and st.pc was advanced to the original RETURN at 2827.
    pub(super) fn try_native_keycheck_entry(&mut self, st: &mut ExecState, script_id: u32, pc: u32) -> bool {
        if !Self::native_keycheck_enabled() || pc != 2755 { return false; }
        if self.record_events || self.prof_commands { return false; }
        let b = &KEYCHECK_BINDINGS[0];
        if !self.keycheck_identity_matches(script_id, b) { return false; }
        static DBG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dbg = DBG.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let Some(inputs0) = self.gather_keycheck_inputs(st, &b.roles) else {
            if dbg < 3 || dbg % 5000 == 0 { eprintln!("[x55-kc] gather-fail call={}", dbg); }
            return false;
        };
        let Some((fullscreen, fullscreen2)) = self.read_window_flags(b) else {
            if dbg < 3 || dbg % 5000 == 0 { eprintln!("[x55-kc] window-fail call={}", dbg); }
            return false;
        };
        let inputs = KeyCheckInputs { fullscreen, fullscreen2, ..inputs0 };
        let plan = compute_keycheck_plan(&inputs, |code| self.read_int_sys(st, b.roles.inp, &[code]));
        let Some(plan) = plan else {
            if dbg < 3 || dbg % 5000 == 0 { eprintln!("[x55-kc] plan-fail call={}", dbg); }
            return false;
        };
        let ok = self.commit_keycheck(st, b, &plan);
        if !ok && (dbg < 3 || dbg % 5000 == 0) { eprintln!("[x55-kc] commit-fail call={}", dbg); }
        if ok && (dbg < 3 || dbg % 5000 == 0) { eprintln!("[x55-kc] hit call={}", dbg); }
        ok
    }
}

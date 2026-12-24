//! Opt-in guarded fast paths for the hot ERIS sprite-scan loops.
//!
//! Scope (opt in with `YURIS_FAST_LOOPS=1` on the host or target):
//! `es_sprite.yst` v481 / 6565 groups, script id 27 in the Summer Lock data.
//! Identity is bound to the full script projection by a deterministic FNV-1a
//! fingerprint (`ES_SPRITE_FINGERPRINT`); an edited/rebuilt script with the
//! same shape falls back to the interpreter.
//! Every entry is a `LOOP` command. A fast path first re-reads all state that
//! the skipped iterations would inspect, proves they can only take the
//! no-write path, and only then changes `st.pc`. If any read is missing, has
//! another type, is out of range, or finds an active entry, it returns `None`
//! before modifying any state and the interpreter runs the loop unchanged.
//!
//! The fast paths are disabled while event recording, VM profiling or a pump
//! command cap is active, because collapsing iterations would otherwise change
//! event/command-budget accounting. `YURIS_FAST_LOOPS_PROFILE=1` profiles
//! residual interpreted commands only. Do not use that mode for timing.
//! `YURIS_FAST_LOOPS_DEBUG=1` prints each fired site once.
//! These paths introduce no persistent cache and no
//! extra VM state beyond the opt-in flags and the mirrored pump cap.

use super::{Cmd, ExecState, Vm};
use crate::task::StepOutcome;
use crate::value::{ElemType, Value, VarRef, VarSpace};

const ES_SPRITE_SCRIPT_ID: u32 = 27;
const ES_SPRITE_VERSION: u32 = 481;
const ES_SPRITE_GROUPS: usize = 6565;

/// FNV-1a 64 fingerprint of the exact `es_sprite.yst` v481 script data
/// (6565 groups / 12625 windows / 163829-byte args_data+line_numbers pool).
/// The fingerprint projection walks `ScriptFile` in deterministic order:
/// version, group count, all group records, window count, all window records,
/// then every group's window payloads (length-prefixed).
const ES_SPRITE_FINGERPRINT: u64 = 0x762b_08e4_6025_4284;

const ES_BUTTON_SCRIPT_ID: u32 = 0;
const ES_BUTTON_VERSION: u32 = 481;
const ES_BUTTON_GROUPS: usize = 3634;
/// FNV-1a 64 fingerprint of the exact `es_button.yst` v481 script data
/// (3634 groups / 6588 windows / 89466-byte pool), from `yst00000.ybn`.
const ES_BUTTON_FINGERPRINT: u64 = 0x9016_a06f_ce34_2555;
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

/// Content-bound identity for the fast-path target. A translated/rebuilt or
/// otherwise edited `es_sprite.yst` with the same id/version/group count must
/// NOT be able to trigger semantic assumptions baked into pcs 933..3450.
pub(crate) fn script_fingerprint(script: &crate::tables::ScriptFile) -> u64 {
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

#[inline]
fn at(id: u16) -> VarRef {
    VarRef::new(VarSpace::At, id)
}

#[inline]
fn dollar(id: u16) -> VarRef {
    VarRef::new(VarSpace::Dollar, id)
}

impl Vm {
    #[inline]
    fn fast_scalar(&self, id: u16) -> Option<i64> {
        self.store.scalar_int(at(id))
    }

    #[inline]
    fn fast_elem(&self, id: u16, index: i64) -> Option<i64> {
        self.store.int_at(at(id), index)
    }

    #[inline]
    fn fast_scalar_writable(&self, id: u16) -> bool {
        self.store
            .shape(at(id))
            .is_some_and(|(ty, dims)| ty == ElemType::Int && dims.is_empty())
    }

    /// Exact script identity guard: id + version + group count + path +
    /// deterministic content fingerprint. A different game/patch/script
    /// version falls back to the interpreter. The fingerprint is computed
    /// once (loaded scripts are immutable) on the first call. Only when this
    /// check succeeds do the per-loop guards below run.
    fn is_es_sprite_v481(&mut self, script_id: u32) -> bool {
        if script_id != ES_SPRITE_SCRIPT_ID {
            return false;
        }
        if let Some((cached_id, cached_hash)) = self.fast_identity {
            return cached_id == script_id && cached_hash == ES_SPRITE_FINGERPRINT;
        }
        let fingerprint = {
            let Some(script) = self.tables.script(script_id) else {
                return false;
            };
            if script.version != ES_SPRITE_VERSION
                || script.group_count() != ES_SPRITE_GROUPS
                || !self.tables.script_path(script_id).ends_with("es_sprite.yst")
            {
                return false;
            }
            script_fingerprint(script)
        };
        self.fast_identity = Some((script_id, fingerprint));
        if self.fast_loops_debug {
            eprintln!(
                "[fastloop] identity script_id={script_id} fingerprint=0x{fingerprint:016x} expected=0x{ES_SPRITE_FINGERPRINT:016x}"
            );
        }
        fingerprint == ES_SPRITE_FINGERPRINT
    }

    /// Content-bound identity for `es_button.yst` v481. Used only by the
    /// pc1260 clear-block fast path. Same caching rules as es_sprite.
    fn is_es_button_v481(&mut self, script_id: u32) -> bool {
        if script_id != ES_BUTTON_SCRIPT_ID {
            return false;
        }
        if let Some((cached_id, cached_hash)) = self.fast_button_identity {
            return cached_id == script_id && cached_hash == ES_BUTTON_FINGERPRINT;
        }
        let fingerprint = {
            let Some(script) = self.tables.script(script_id) else {
                return false;
            };
            if script.version != ES_BUTTON_VERSION
                || script.group_count() != ES_BUTTON_GROUPS
                || !self.tables.script_path(script_id).ends_with("es_button.yst")
            {
                return false;
            }
            script_fingerprint(script)
        };
        self.fast_button_identity = Some((script_id, fingerprint));
        if self.fast_loops_debug {
            eprintln!(
                "[fastloop] button identity script_id={script_id} fingerprint=0x{fingerprint:016x} expected=0x{ES_BUTTON_FINGERPRINT:016x}"
            );
        }
        fingerprint == ES_BUTTON_FINGERPRINT
    }

    /// Expected `END` target of each guarded `LOOP` site (defence in depth
    /// against a differing script that happens to have the same shape).
    fn fast_loop_end(pc: u32) -> Option<u32> {
        match pc {
            1260 => Some(1269), // es_button.yst (different script identity)
            2570 => Some(2580), // es_button.yst es.BT.PUSH.NO.SET shift (4x6)
            2604 => Some(2613), // es_button.yst es.BT.PUSH.NO.SET shift (3x8)
            933 => Some(940),
            941 => Some(952),
            953 => Some(964),
            966 => Some(979),
            1337 => Some(1341),
            1360 => Some(1438),
            1195 => Some(1199),
            1343 => Some(1358),
            1439 => Some(1446),
            1447 => Some(1449),
            1455 => Some(1462),
            1463 => Some(1465),
            3392 => Some(3444),
            3450 => Some(3491),
            _ => None,
        }
    }

    /// Try the opt-in guarded loop fast paths at the current `LOOP` command.
    ///
    /// Called from `step_one` after `st.pc` was advanced past the current
    /// command. Returning `None` leaves everything untouched for the normal
    /// interpreter path. Returning `Some(Continue)` means the complete loop
    /// (including its `LOOPEND` stack effects) has already been accounted for.
    pub(crate) fn try_fast_loop(&mut self, st: &mut ExecState, cmd: &Cmd) -> Option<StepOutcome> {
        if !self.fast_loops
            || self.record_events
            || (self.prof_commands && !self.fast_loops_profile)
            || self.pump_cap.is_some()
            || self.other.is_some()
        {
            return None;
        }
        let pc = cmd.pc;
        if cmd.name != "LOOP" {
            // Non-loop hooks: the two hot es_button helpers are INT entry
            // points. Everything else returns immediately.
            if !matches!(pc, 199 | 2951) {
                return None;
            }
            if !self.is_es_button_v481(st.script_id) {
                return None;
            }
            let out = match pc {
                199 => self.fast_skip_es_button_group_check(st),
                2951 => self.fast_skip_es_button_no_get(st),
                _ => None,
            };
            if out.is_some() && self.fast_loops_debug {
                let bit = match pc {
                    199 => 19,
                    2951 => 20,
                    _ => 31,
                };
                let mask = 1u32 << bit;
                if self.fast_loops_logged & mask == 0 {
                    self.fast_loops_logged |= mask;
                    eprintln!(
                        "[fastloop] hit pc={pc} script_id={} at frame={}",
                        st.script_id, self.frame
                    );
                }
            }
            return out;
        }
        let end_pc = Self::fast_loop_end(pc)?;
        if cmd.windows.get(1).map(|w| w.rec.length) != Some(end_pc) {
            if self.fast_loops_debug && pc == 1260 && self.fast_loops_logged & (1 << 17) == 0 {
                self.fast_loops_logged |= 1 << 17;
                eprintln!("[fastloop] b1260 END-MISMATCH sc={} end={:?} want=1269", st.script_id, cmd.windows.get(1).map(|w| w.rec.length));
            }
            return None;
        }
        let es_sprite = self.is_es_sprite_v481(st.script_id);
        let es_button = !es_sprite
            && matches!(pc, 1260 | 2570 | 2604)
            && self.is_es_button_v481(st.script_id);
        if !es_sprite && !es_button {
            return None;
        }
        let out = if es_button {
            match pc {
                1260 => self.fast_skip_es_button_1260(st),
                2570 => self.fast_skip_es_button_2570(st),
                2604 => self.fast_skip_es_button_2604(st),
                _ => None,
            }
        } else {
            match pc {
                933 => self.fast_skip_933(st),
                941 => self.fast_skip_941(st),
                953 => self.fast_skip_953(st),
                966 => self.fast_skip_966(st),
                1195 => self.fast_skip_1195(st),
                1337 => self.fast_skip_1337(st),
                1343 => self.fast_skip_1343(st),
                1360 => self.fast_skip_1360(st),
                1439 => self.fast_skip_1439(st),
                1447 => self.fast_skip_1447(st),
                1455 => self.fast_skip_1455(st),
                1463 => self.fast_skip_1463(st),
                3392 => self.fast_skip_3392(st),
                3450 => self.fast_skip_3450(st),
                _ => None,
            }
        };
        if out.is_some() && self.fast_loops_debug {
            let bit = match pc {
                933 => 0,
                941 => 1,
                953 => 2,
                966 => 3,
                1195 => 4,
                1337 => 5,
                1343 => 6,
                1360 => 7,
                1439 => 8,
                1447 => 9,
                1455 => 10,
                1463 => 11,
                3392 => 12,
                3450 => 13,
                1260 => 14,
                2604 => 15,
                2570 => 16,
                _ => 31,
            };
            let mask = 1u32 << bit;
            if self.fast_loops_logged & mask == 0 {
                self.fast_loops_logged |= mask;
                eprintln!("[fastloop] hit pc={pc} script_id={} at frame={}", st.script_id, self.frame);
            }
        }
        out
    }

    /// pc933..940: scan `@2944[1..=200]` for type 3; any type-3 entry makes
    /// the body branch (and possibly write `@3206/@3207`), so only an
    /// all-non-3 snapshot may skip. With no match, only the loop counter and
    /// `@48` change; neither is read before the next `LOOP` at pc941 pushes
    /// its own frame.
    fn fast_skip_933(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if self.fast_scalar(2941)? != 200 {
            return None;
        }
        for i in 1..=200 {
            if self.fast_elem(2944, i)? == 3 {
                return None;
            }
        }
        st.pc = 941;
        Some(StepOutcome::Continue)
    }

    /// pc941..952: ring scan starting at `@3207`; body only acts when
    /// `@2944[idx] == 3`. If no covered slot has type 3, no GOSUB or write
    /// occurs. `@3076` is scratch and is not read again before pc953's loop
    /// overwrites it (verified against the v481 bytecode).
    fn fast_skip_941(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if self.fast_scalar(2941)? != 200 {
            return None;
        }
        let start = self.fast_scalar(3207)?;
        if !(1..=200).contains(&start) {
            return None;
        }
        for i in start..=200 {
            if self.fast_elem(2944, i)? == 3 {
                return None;
            }
        }
        st.pc = 953;
        Some(StepOutcome::Continue)
    }

    /// pc953..964: same ring scan as pc941, but any `@2944[idx] == 3` enters
    /// `es.EF.CHECK`; skip only when no covered slot has type 3.
    fn fast_skip_953(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if self.fast_scalar(2941)? != 200 {
            return None;
        }
        let start = self.fast_scalar(3207)?;
        if !(1..=200).contains(&start) {
            return None;
        }
        for i in start..=200 {
            if self.fast_elem(2944, i)? == 3 {
                return None;
            }
        }
        st.pc = 965;
        Some(StepOutcome::Continue)
    }

    /// pc966..979: a slot enters the inner 100-slot CGINFO loop only when
    /// `@2957[i]` is one of the three BG ids (`@3065/@3064/@3066`). With no
    /// such slot, the outer body is empty and its single write `@3079` is not
    /// touched (`pc965` already set it to 0).
    fn fast_skip_966(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if self.fast_scalar(2941)? != 200 {
            return None;
        }
        let a = self.fast_scalar(3065)?;
        let b = self.fast_scalar(3064)?;
        let c = self.fast_scalar(3066)?;
        for i in 1..=200 {
            let v = self.fast_elem(2957, i)?;
            if v == a || v == b || v == c {
                return None;
            }
        }
        st.pc = 980;
        Some(StepOutcome::Continue)
    }

    /// pc1195..1199: unconditional `@3083/@3084/@3085[0..=100] = 0`.
    /// Reached only inside the UI branch at pc1193. Replace the three 101-slot
    /// clear loops with the exact same native stores; next pc1200 IFEND does
    /// not read `@48`.
    fn fast_skip_1195(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        for id in [3083u16, 3084, 3085] {
            if self.store.int_array_len(at(id))? < 101 {
                return None;
            }
        }
        for id in [3083u16, 3084, 3085] {
            for i in 0..=100 {
                if !self.store.set_int_at(at(id), i, 0) {
                    return None;
                }
            }
        }
        st.pc = 1200;
        Some(StepOutcome::Continue)
    }

    /// pc1343..1358: compares `@2878[0..=100]` against cached load ids and
    /// only calls `es.SP.LOADCGT` / marks dirty when `@2878[i] > 0`. If every
    /// entry is <= 0 the loop only executes IF/IFEND/LOOPEND and writes
    /// nothing; skip it.
    fn fast_skip_1343(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if self.fast_scalar(2940)? != 100 {
            return None;
        }
        for i in 0..=100 {
            if self.fast_elem(2878, i)? > 0 {
                return None;
            }
        }
        st.pc = 1359;
        Some(StepOutcome::Continue)
    }

    /// pc1337..1341: marks `@3052[i] = 1` only where `@2841[i] == 6`
    /// (i = 0..=100, because the loop limit is `@2940 + 1`). Any match falls
    /// back; with none the loop is a pure scan.
    fn fast_skip_1337(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if self.fast_scalar(2940)? != 100 {
            return None;
        }
        for i in 0..=100 {
            if self.fast_elem(2841, i)? == 6 {
                return None;
            }
        }
        st.pc = 1342;
        Some(StepOutcome::Continue)
    }

    /// pc1360..1438: 200-slot effect queue. If all slots are idle
    /// (`@2945[i] == 1`) and the body's only conditional write
    /// (`@2947[i] = @3075` when `@3073 != 0`) is reproduced, the loop reduces
    /// to the final scratch values `@3076 = 200`, `@3077 = @2957[200]`.
    fn fast_skip_1360(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if self.fast_scalar(2941)? != 200 {
            return None;
        }
        let flag = self.fast_scalar(3073)?;
        let clock = if flag != 0 {
            Some(self.fast_scalar(3075)?)
        } else {
            None
        };
        let mut last_target = 0i64;
        for i in 1..=200 {
            if self.fast_elem(2945, i)? != 1 {
                return None;
            }
            last_target = self.fast_elem(2957, i)?;
        }
        if !self.fast_scalar_writable(3076) || !self.fast_scalar_writable(3077) {
            return None;
        }
        if let Some(clock) = clock {
            // All 200 timestamps are written in the original loop; require
            // the Int array to be present for every iteration first.
            if self.store.int_array_len(at(2947))? < 200 {
                return None;
            }
            for i in 1..=200 {
                if !self.store.set_int_at(at(2947), i, clock) {
                    return None;
                }
            }
        }
        if !self.store.set_int_scalar(at(3076), 200)
            || !self.store.set_int_scalar(at(3077), last_target)
        {
            return None;
        }
        st.pc = 1439;
        Some(StepOutcome::Continue)
    }

    /// pc1439..1446: draw/end pass. It only calls `es.SP.DRAW` when
    /// `@3052[i]` is 1 or 2 (i = 1..=100). With none dirty the loop is a pure
    /// scan; the following pc1447 loop pushes its own frame, so `@48` is not
    /// observed in between.
    fn fast_skip_1439(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if self.fast_scalar(2940)? != 100 {
            return None;
        }
        for i in 1..=100 {
            let v = self.fast_elem(3052, i)?;
            if v == 1 || v == 2 {
                return None;
            }
        }
        st.pc = 1447;
        Some(StepOutcome::Continue)
    }

    /// pc1447..1449: unconditional clear of `@3052[0..=100]` (101 entries).
    /// Replace the loop with the exact same native stores; `@48` after the
    /// loop is not read before pc1452 exits/returns.
    fn fast_skip_1447(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if self.fast_scalar(2940)? != 100 {
            return None;
        }
        if self.store.int_array_len(at(3052))? < 101 {
            return None;
        }
        for i in 0..=100 {
            if !self.store.set_int_at(at(3052), i, 0) {
                return None;
            }
        }
        st.pc = 1450;
        Some(StepOutcome::Continue)
    }

    /// `es.EF.TASK.MAIN.DRAW` pc1455..1462: identical draw pass to pc1439,
    /// reached from `es_gamemain` once per frame. No dirty `@3052[1..=100]`
    /// means no `es.SP.DRAW` calls and no writes.
    fn fast_skip_1455(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if self.fast_scalar(2940)? != 100 {
            return None;
        }
        for i in 1..=100 {
            let v = self.fast_elem(3052, i)?;
            if v == 1 || v == 2 {
                return None;
            }
        }
        st.pc = 1463;
        Some(StepOutcome::Continue)
    }

    /// `es.EF.TASK.MAIN.DRAW` pc1463..1465: exact plain clear of
    /// `@3052[0..=100]`, followed by RETURN at pc1466.
    fn fast_skip_1463(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if self.fast_scalar(2940)? != 100 {
            return None;
        }
        if self.store.int_array_len(at(3052))? < 101 {
            return None;
        }
        for i in 0..=100 {
            if !self.store.set_int_at(at(3052), i, 0) {
                return None;
            }
        }
        st.pc = 1466;
        Some(StepOutcome::Continue)
    }

    /// `es.L.STA.MAIN` pc3392..3444: per-slot state machine only enters when
    /// `@2927[i] == 2`; otherwise it only writes `@3354 = i` each iteration.
    /// With no `@2927[i] == 2` for i=1..=100, skip and write final `@3354=100`.
    fn fast_skip_3392(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if self.fast_scalar(2940)? != 100 {
            return None;
        }
        for i in 1..=100 {
            if self.fast_elem(2927, i)? == 2 {
                return None;
            }
        }
        if !self.fast_scalar_writable(3354) {
            return None;
        }
        if !self.store.set_int_scalar(at(3354), 100) {
            return None;
        }
        st.pc = 3445;
        Some(StepOutcome::Continue)
    }

    /// `es.L.STA.MAIN` pc3450..3491: the `@2927[i] == 1` state machine. With
    /// none active the loop only writes `@3354 = i`; skip and write 100,
    /// then return at pc3492.
    fn fast_skip_3450(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if self.fast_scalar(2940)? != 100 {
            return None;
        }
        for i in 1..=100 {
            if self.fast_elem(2927, i)? == 1 {
                return None;
            }
        }
        if !self.fast_scalar_writable(3354) {
            return None;
        }
        if !self.store.set_int_scalar(at(3354), 100) {
            return None;
        }
        st.pc = 3492;
        Some(StepOutcome::Continue)
    }

    /// `es_button.yst` pc1260..1269: the unconditional 77-row clear at the
    /// tail of `es.BT.SET`.
    ///
    /// Original body (77 iterations):
    ///   @1477 = row; @1401[row-1] = 0;
    ///   for col 1..=8: @1350[row-1][col] = 0;
    ///   for col 1..=8: @1351[row-1][col] = "";
    ///
    /// This is a fixed write pattern; the native version clears only cells
    /// that are not already 0 / empty (same observable values) and leaves
    /// every other state cell untouched. It requires the exact script
    /// fingerprint and expected shapes/dims; any mismatch falls back before
    /// writing. @1477 is set to its interpreter final value 77; @48 is not
    /// observed before the next LOOP at pc1273 pushes a new frame.
    fn fast_skip_es_button_1260(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        let trace = self.fast_loops_debug && self.fast_loops_logged & (1 << 18) == 0;
        if trace {
            self.fast_loops_logged |= 1 << 18;
            eprintln!("[fastloop] b1260 GUARD-ENTER");
        }
        let (rows, cols) = match self.store.int_2d_dims(at(1350)) {
            Some(v) => v,
            None => { if trace { eprintln!("[fastloop] b1260 fail dims1350"); } return None; }
        };
        if rows < 77 || cols < 9 {
            if trace { eprintln!("[fastloop] b1260 fail shap1350 rows={rows} cols={cols}"); }
            return None;
        }
        let str_at = VarRef::new(VarSpace::Dollar, 1351);
        let (srows, scols) = match self.store.str_2d_dims(str_at) {
            Some(v) => v,
            None => { if trace { eprintln!("[fastloop] b1260 fail dims1351"); } return None; }
        };
        if srows < 77 || scols < 9 {
            if trace { eprintln!("[fastloop] b1260 fail shape1351 rows={srows} cols={scols}"); }
            return None;
        }
        let flag_len = match self.store.int_array_len(at(1401)) {
            Some(v) => v,
            None => { if trace { eprintln!("[fastloop] b1260 fail len1401"); } return None; }
        };
        if flag_len < 77 {
            if trace { eprintln!("[fastloop] b1260 fail len1401={flag_len}"); }
            return None;
        }
        if !self.fast_scalar_writable(1477) {
            if trace { eprintln!("[fastloop] b1260 fail scalar1477 {:?}", self.store.shape(at(1477))); }
            return None;
        }
        for row in 0..77usize {
            if !self.store.set_int_at(at(1401), row as i64, 0) {
                if trace { eprintln!("[fastloop] b1260 fail set1401 row={row}"); }
                return None;
            }
            for col in 1..=8usize {
                if let Some(_) = self.store.int_2d_clear(at(1350), row, col) {} else { if trace { eprintln!("[fastloop] b1260 fail int2d row={row} col={col}"); } return None; }
                if let Some(_) = self.store.str_2d_clear(str_at, row, col) {} else { if trace { eprintln!("[fastloop] b1260 fail str2d row={row} col={col}"); } return None; }
            }
        }
        if !self.store.set_int_scalar(at(1477), 77) {
            if trace { eprintln!("[fastloop] b1260 fail set1477"); }
            return None;
        }
        st.pc = 1270;
        Some(StepOutcome::Continue)
    }

    /// `es_button.yst` pc2604..2613: `es.BT.PUSH.NO.SET`'s in-place row shift.
    ///
    /// Original body (outer r = 1..=@1516):
    ///   @1517 = @1409 - r + 1; @1518 = @1517 + 1;
    ///   for col 0..=7: @1294/@1295/@1296[@1518][col] = @...[@1517][col]
    ///
    /// Native version validates every row/column bound before the first write,
    /// reproduces the interpreter's final scratch values @1517/@1518/@1519,
    /// and skips to pc2614. For @1516 == 0 the body never runs, so scratch is
    /// left untouched (only the loop end is skipped).
    fn fast_skip_es_button_2604(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        let count = self.fast_scalar(1516)?;
        if count < 0 {
            return None;
        }
        if count == 0 {
            st.pc = 2614;
            return Some(StepOutcome::Continue);
        }
        let max_row = self.fast_scalar(1409)?;
        if max_row < 0 || count > max_row + 1 {
            return None;
        }
        if !self.fast_scalar_writable(1517)
            || !self.fast_scalar_writable(1518)
            || !self.fast_scalar_writable(1519)
        {
            return None;
        }
        let (r1, c1) = self.store.int_2d_dims(at(1294))?;
        let (r2, c2) = self.store.int_2d_dims(at(1295))?;
        let (r3, c3) = self.store.int_2d_dims(at(1296))?;
        let rows = r1.min(r2).min(r3);
        if c1 < 8 || c2 < 8 || c3 < 8 {
            return None;
        }
        // r=1 writes dst=max_row+1; r=count writes src=max_row-count+1>=0.
        if max_row + 1 >= rows as i64 {
            return None;
        }
        for r in 1..=count {
            let src = (max_row - r + 1) as usize;
            let dst = src + 1;
            for col in 0..8usize {
                let a = self.store.int_2d_get(at(1294), src, col)?;
                let b = self.store.int_2d_get(at(1295), src, col)?;
                let c = self.store.int_2d_get(at(1296), src, col)?;
                self.store.int_2d_set(at(1294), dst, col, a)?;
                self.store.int_2d_set(at(1295), dst, col, b)?;
                self.store.int_2d_set(at(1296), dst, col, c)?;
            }
        }
        let last = max_row - count + 1;
        if !self.store.set_int_scalar(at(1517), last)
            || !self.store.set_int_scalar(at(1518), last + 1)
            || !self.store.set_int_scalar(at(1519), 7)
        {
            return None;
        }
        st.pc = 2614;
        Some(StepOutcome::Continue)
    }

    /// `es_button.yst` pc2570..2580: the first row shift in
    /// `es.BT.PUSH.NO.SET` (4 int arrays @1272/@1273/@1274/@1276, 6 cols).
    /// Same guard shape as pc2604; @1519 final is 5 and next pc is 2581.
    fn fast_skip_es_button_2570(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        let count = self.fast_scalar(1516)?;
        if count < 0 {
            return None;
        }
        if count == 0 {
            st.pc = 2581;
            return Some(StepOutcome::Continue);
        }
        let max_row = self.fast_scalar(1409)?;
        if max_row < 0 || count > max_row + 1 {
            return None;
        }
        if !self.fast_scalar_writable(1517)
            || !self.fast_scalar_writable(1518)
            || !self.fast_scalar_writable(1519)
        {
            return None;
        }
        let (r1, c1) = self.store.int_2d_dims(at(1272))?;
        let (r2, c2) = self.store.int_2d_dims(at(1273))?;
        let (r3, c3) = self.store.int_2d_dims(at(1274))?;
        let (r4, c4) = self.store.int_2d_dims(at(1276))?;
        let rows = r1.min(r2).min(r3).min(r4);
        if c1 < 6 || c2 < 6 || c3 < 6 || c4 < 6 {
            return None;
        }
        if max_row + 1 >= rows as i64 {
            return None;
        }
        for r in 1..=count {
            let src = (max_row - r + 1) as usize;
            let dst = src + 1;
            for col in 0..6usize {
                let a = self.store.int_2d_get(at(1272), src, col)?;
                let b = self.store.int_2d_get(at(1273), src, col)?;
                let c = self.store.int_2d_get(at(1274), src, col)?;
                let d = self.store.int_2d_get(at(1276), src, col)?;
                self.store.int_2d_set(at(1272), dst, col, a)?;
                self.store.int_2d_set(at(1273), dst, col, b)?;
                self.store.int_2d_set(at(1274), dst, col, c)?;
                self.store.int_2d_set(at(1276), dst, col, d)?;
            }
        }
        let last = max_row - count + 1;
        if !self.store.set_int_scalar(at(1517), last)
            || !self.store.set_int_scalar(at(1518), last + 1)
            || !self.store.set_int_scalar(at(1519), 5)
        {
            return None;
        }
        st.pc = 2581;
        Some(StepOutcome::Continue)
    }

    /// `es_button.yst` `es.BT.GROUP.CHECK` (pc199..208): pure range test used
    /// by hit detection (162 calls/frame in the steady story state).
    ///
    /// Reads `_PINT(1)`/`_PINT(2)` from the current GOSUB frame (defaulting
    /// missing arguments to 0, matching `sysvar.rs`), checks
    /// `@1302[i] <= x <= @1303[i]` or `@1304[i] <= x <= @1305[i]`, writes
    /// @1417/@1418/@1419, and jumps to the original RETURN at pc208.
    /// The INT declarations must already exist (first call falls back).
    fn fast_skip_es_button_group_check(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if st.frames.len() <= 1 {
            return None;
        }
        let (i, x) = {
            let frame = st.frames.last()?;
            let i = match frame.args.first() {
                Some(Some(Value::Int(v))) => *v,
                Some(None) => 0,
                _ => return None,
            };
            let x = match frame.args.get(1) {
                Some(Some(Value::Int(v))) => *v,
                Some(None) => 0,
                _ => return None,
            };
            (i, x)
        };
        if i < 0 {
            return None;
        }
        if !self.fast_scalar_writable(1417)
            || !self.fast_scalar_writable(1418)
            || !self.fast_scalar_writable(1419)
        {
            return None;
        }
        let a = self.fast_elem(1302, i)?;
        let b = self.fast_elem(1303, i)?;
        let c = self.fast_elem(1304, i)?;
        let d = self.fast_elem(1305, i)?;
        let hit = (a <= x && x <= b) || (c <= x && x <= d);
        if !self.store.set_int_scalar(at(1417), i)
            || !self.store.set_int_scalar(at(1418), x)
            || !self.store.set_int_scalar(at(1419), i64::from(hit))
        {
            return None;
        }
        st.pc = 208;
        Some(StepOutcome::Continue)
    }

    /// `es_button.yst` `es.BT.NO.GET` (pc2951..2959): lookup by button name.
    ///
    /// Original effect:
    ///   @1548 = 0; @1549 = 0;
    ///   if _PSTR(1) != "":
    ///       @1549 = VARINFO SEARCH in $1236 for
    ///               _PSTR(1) + "=" + TOSTR(_PINT(2)) + "="
    ///       if @1549 != -1: @1548 = @1549
    ///   return @1548
    ///
    /// We reproduce the state writes and jump to the original RETURN at
    /// pc2959 (which still performs the GOSUB frame pop and return-value
    /// write). The two INT declarations must already exist (first call
    /// falls back so they are created by the interpreter).
    fn fast_skip_es_button_no_get(&mut self, st: &mut ExecState) -> Option<StepOutcome> {
        if st.frames.len() <= 1 {
            return None;
        }
        let (name, key) = {
            let frame = st.frames.last()?;
            let name = match frame.args.first() {
                Some(Some(Value::Str(bytes))) => bytes.clone(),
                Some(None) => Vec::new(),
                _ => return None,
            };
            let key = match frame.args.get(1) {
                Some(Some(Value::Int(v))) => *v,
                Some(None) => 0,
                _ => return None,
            };
            (name, key)
        };
        if !self.fast_scalar_writable(1548) || !self.fast_scalar_writable(1549) {
            return None;
        }
        if name.is_empty() {
            if !self.store.set_int_scalar(at(1548), 0)
                || !self.store.set_int_scalar(at(1549), 0)
            {
                return None;
            }
            st.pc = 2959;
            return Some(StepOutcome::Continue);
        }
        let (ty, dims) = self.store.shape(dollar(1236))?;
        if ty != ElemType::Str || dims.len() != 1 {
            return None;
        }
        let mut needle = Vec::with_capacity(name.len() + 24);
        needle.extend_from_slice(&name);
        needle.push(b'=');
        needle.extend_from_slice(key.to_string().as_bytes());
        needle.push(b'=');
        let found = self
            .store
            .search_1d(dollar(1236), 0, &Value::Str(needle), ElemType::Str);
        let (result, field) = match found {
            Some(index) => (index as i64, index as i64),
            None => (0i64, -1i64),
        };
        if !self.store.set_int_scalar(at(1548), result)
            || !self.store.set_int_scalar(at(1549), field)
        {
            return None;
        }
        st.pc = 2959;
        Some(StepOutcome::Continue)
    }
}

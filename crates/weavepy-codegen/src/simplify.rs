//! Cheap rewrites before code generation: identities become their
//! operands, constants move to the immediate side of commutative
//! operations, jumps through empty blocks go straight to their targets,
//! and instructions nothing uses go away.

use crate::ir::{Alu, Block, Function, Op, Value, ValueDef};
use crate::table::Table;

fn const_int(f: &Function, v: Value) -> Option<i64> {
    match f.dfg.values[v.index()].def {
        ValueDef::Result(inst, 0) => match f.dfg.insts[inst.index()].op {
            Op::Iconst(i) => Some(i),
            _ => None,
        },
        _ => None,
    }
}

/// Whether `x op imm` is `x` (all ones is `-1` in the canonical form).
fn identity(op: Alu, imm: i64) -> bool {
    match op {
        Alu::Add | Alu::Sub | Alu::Or | Alu::Xor | Alu::Shl | Alu::Ushr | Alu::Sshr => imm == 0,
        Alu::Mul => imm == 1,
        Alu::And => imm == -1,
    }
}

fn pure(op: &Op) -> bool {
    !matches!(
        op,
        Op::Store { .. }
            | Op::CallIndirect(_)
            | Op::Call(_)
            | Op::Jump(_)
            | Op::Brif(..)
            | Op::BrTable(_)
            | Op::Return
            // (Division by zero traps on some targets.)
            | Op::Div(_)
    )
}

#[inline(never)]
pub(crate) fn simplify(f: &mut Function) {
    let nv = f.dfg.values.len();
    let mut alias: Table<Value> = (0..nv as u32).map(Value).collect();
    let resolve = |alias: &Table<Value>, mut v: Value| {
        while alias[v.index()] != v {
            v = alias[v.index()];
        }
        v
    };
    let alus = crate::fold::fold(f, &mut alias);
    pass_through(f, &mut alias);
    // Identities, and constants to the right.
    for &inst in &alus {
        let d = &f.dfg.insts[inst.index()];
        let (a0, a1) = (d.args.0 as usize, d.args.1 as usize);
        match d.op {
            Op::AluImm(op, imm) if identity(op, imm) => {
                let res = f.dfg.pool[d.results.0 as usize];
                let x = resolve(&alias, f.dfg.pool[a0]);
                alias[res.index()] = x;
            }
            Op::Alu(op) if a1 - a0 == 2 => {
                let (x, y) = (f.dfg.pool[a0], f.dfg.pool[a0 + 1]);
                let commutes = matches!(op, Alu::Add | Alu::Mul | Alu::And | Alu::Or | Alu::Xor);
                if commutes && const_int(f, x).is_some() && const_int(f, y).is_none() {
                    f.dfg.pool.swap(a0, a0 + 1);
                }
                let (x, y) = (f.dfg.pool[a0], f.dfg.pool[a0 + 1]);
                if const_int(f, y).is_some_and(|i| identity(op, i)) {
                    let res = f.dfg.pool[d.results.0 as usize];
                    alias[res.index()] = resolve(&alias, x);
                }
            }
            _ => {}
        }
    }
    let sums = crate::addr::addresses(f, &mut alias, &alus);
    let nv = f.dfg.values.len();
    // Jumps through empty blocks (by the blocks' shapes alone).
    let nb = f.dfg.blocks.len();
    let entry = f.layout[0];
    let mut fwd: Table<Block> = (0..nb as u32).map(Block).collect();
    for &b in &f.layout {
        let bd = &f.dfg.blocks[b.index()];
        if b == entry || !bd.params.is_empty() || bd.insts.len() != 1 {
            continue;
        }
        if let Op::Jump(e) = &f.dfg.insts[bd.insts[0].index()].op {
            if e.args.0 == e.args.1 && e.block != b {
                fwd[b.index()] = e.block;
            }
        }
    }
    let target = |fwd: &Table<Block>, mut b: Block| {
        // (Bounded: a cycle of empty blocks keeps its first.)
        for _ in 0..8 {
            let n = fwd[b.index()];
            if n == b {
                break;
            }
            b = n;
        }
        b
    };
    // One pass: every operand and branch argument through the aliases,
    // branches past empty blocks, the uses counted, and the instructions
    // that might be unused noted.
    let mut uses = Table::of(0u32, nv);
    let mut work: Vec<crate::ir::Inst> = Vec::new();
    for_each_inst(f, |f, inst| {
        let d = &f.dfg.insts[inst.index()];
        let none = (0, 0);
        let ranges = match &d.op {
            Op::Jump(e) => [d.args, e.args, none],
            Op::Brif(t, e) => [d.args, t.args, e.args],
            _ => [d.args, none, none],
        };
        let candidate = pure(&d.op) && d.results.1 > d.results.0;
        // (An address that is a constant from another value: from that one.)
        let at = match d.op {
            Op::Load { .. } => d.args.0 as usize,
            Op::Store { .. } => d.args.0 as usize + 1,
            _ => usize::MAX,
        };
        if at != usize::MAX && !sums.is_empty() {
            let v = resolve(&alias, f.dfg.pool[at]);
            if let Some(Some((x, c))) = sums.get(v.index()).copied() {
                if let Op::Load { off, .. } | Op::Store { off, .. } =
                    &mut f.dfg.insts[inst.index()].op
                {
                    if let Some(o) = crate::addr::reached(i64::from(*off) + c) {
                        *off = o;
                        f.dfg.pool[at] = x;
                    }
                }
            }
        }
        for (s, e) in ranges {
            for slot in &mut f.dfg.pool[s as usize..e as usize] {
                let v = resolve(&alias, *slot);
                *slot = v;
                uses[v.index()] += 1;
            }
        }
        match &mut f.dfg.insts[inst.index()].op {
            Op::Jump(e) => e.block = target(&fwd, e.block),
            Op::Brif(t, e) => {
                t.block = target(&fwd, t.block);
                e.block = target(&fwd, e.block);
            }
            Op::BrTable(jt) => {
                let jt = *jt;
                let t = &mut f.dfg.tables[jt.index()];
                t.default.block = target(&fwd, t.default.block);
                for v in t.default.args.iter_mut() {
                    *v = resolve(&alias, *v);
                    uses[v.index()] += 1;
                }
                for c in &mut t.table {
                    c.block = target(&fwd, c.block);
                    for v in c.args.iter_mut() {
                        *v = resolve(&alias, *v);
                        uses[v.index()] += 1;
                    }
                }
            }
            _ => {}
        }
        if candidate {
            work.push(inst);
        }
    });
    // Instructions nothing uses.
    let mut dead = Table::of(false, f.dfg.insts.len());
    work.retain(|&i| {
        let d = &f.dfg.insts[i.index()];
        f.dfg.slice(d.results).iter().all(|r| uses[r.index()] == 0)
    });
    let work_found = !work.is_empty();
    while let Some(inst) = work.pop() {
        if dead[inst.index()] {
            continue;
        }
        dead[inst.index()] = true;
        let (s, e) = f.dfg.insts[inst.index()].args;
        for i in s as usize..e as usize {
            let v = f.dfg.pool[i];
            uses[v.index()] -= 1;
            if uses[v.index()] == 0 {
                if let ValueDef::Result(def, _) = f.dfg.values[v.index()].def {
                    let d = &f.dfg.insts[def.index()];
                    if !dead[def.index()]
                        && pure(&d.op)
                        && f.dfg.slice(d.results).iter().all(|r| uses[r.index()] == 0)
                    {
                        work.push(def);
                    }
                }
            }
        }
    }
    if work_found {
        for bi in 0..f.layout.len() {
            let b = f.layout[bi];
            f.dfg.blocks[b.index()].insts.retain(|i| !dead[i.index()]);
        }
    }
    crate::split::split(f, &uses);
}

/// The parameters of a block that one jump alone enters are what that jump
/// passes (what folding a branch away leaves behind).
#[inline(never)]
fn pass_through(f: &mut Function, alias: &mut Table<Value>) {
    let mut entered = Table::of(0u32, f.dfg.blocks.len());
    let mut any = false;
    for &b in &f.layout {
        if let Some(&last) = f.dfg.blocks[b.index()].insts.last() {
            crate::liveness::successors(f, last, |s| entered[s.index()] += 1);
            any |= matches!(&f.dfg.insts[last.index()].op, Op::Jump(e) if e.args.0 != e.args.1);
        }
    }
    if !any {
        return;
    }
    for bi in 0..f.layout.len() {
        let b = f.layout[bi];
        let Some(&last) = f.dfg.blocks[b.index()].insts.last() else {
            continue;
        };
        let Op::Jump(e) = f.dfg.insts[last.index()].op else {
            continue;
        };
        if e.args.0 == e.args.1 || entered[e.block.index()] != 1 || e.block == b {
            continue;
        }
        let params = std::mem::take(&mut f.dfg.blocks[e.block.index()].params);
        for (k, p) in params.into_iter().enumerate() {
            let mut v = f.dfg.pool[e.args.0 as usize + k];
            while alias[v.index()] != v {
                v = alias[v.index()];
            }
            // (A cycle of such blocks is unreachable.)
            if v != p {
                alias[p.index()] = v;
            }
        }
        if let Op::Jump(e) = &mut f.dfg.insts[last.index()].op {
            e.args = (0, 0);
        }
    }
}

/// Run `g` over every instruction of `f`'s layout, in order, with `f`
/// itself (the instruction lists stay as they are).
fn for_each_inst(f: &mut Function, mut g: impl FnMut(&mut Function, crate::ir::Inst)) {
    for bi in 0..f.layout.len() {
        let b = f.layout[bi];
        let mut ii = 0;
        while let Some(&inst) = f.dfg.blocks[b.index()].insts.get(ii) {
            g(f, inst);
            ii += 1;
        }
    }
}

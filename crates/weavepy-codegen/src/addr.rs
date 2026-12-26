//! Addresses: a load or store of `x + c` takes `x` and the constant itself.
//!
//! `x + c` as a value of its own takes an instruction and a register, and
//! most are read a few times in a row (a field's tag, then its word) and
//! passed to a helper somewhere cold. So every load and store through one
//! goes by `x`, and a cold block that wants the address itself computes its
//! own.

use crate::ir::{types, Alu, Function, Inst, InstData, Op, Value, ValueDef};

/// Whether every access takes `off` in one instruction.
fn reaches(off: i64) -> bool {
    if cfg!(target_arch = "aarch64") {
        (-256..4096).contains(&off)
    } else {
        i32::try_from(off).is_ok()
    }
}

pub(crate) fn addresses(f: &mut Function, alias: &mut Vec<Value>) {
    // What each value is a constant past: another value, and how far.
    let mut sums: Vec<Option<(Value, i64)>> = Vec::new();
    for bi in 0..f.layout.len() {
        let b = f.layout[bi];
        for &i in &f.dfg.blocks[b.index()].insts {
            let d = &f.dfg.insts[i.index()];
            let Op::AluImm(Alu::Add, c) = d.op else {
                continue;
            };
            if d.ty != types::I64 {
                continue;
            }
            let v = f.dfg.pool[d.results.0 as usize];
            let mut x = f.dfg.pool[d.args.0 as usize];
            while alias[x.index()] != x {
                x = alias[x.index()];
            }
            if sums.is_empty() {
                sums = vec![None; f.dfg.values.len()];
            }
            let (x, c) = match sums[x.index()] {
                Some((y, d)) if i32::try_from(d.wrapping_add(c)).is_ok() => (y, d + c),
                _ => (x, c),
            };
            if i32::try_from(c).is_ok() {
                sums[v.index()] = Some((x, c));
            }
        }
    }
    if sums.is_empty() {
        return;
    }
    // (A block's own copies, by the value each stands for.)
    let mut own: Vec<(Value, Value)> = Vec::new();
    for bi in 0..f.layout.len() {
        let b = f.layout[bi];
        let cold = f.dfg.blocks[b.index()].cold;
        own.clear();
        let mut made: Vec<(usize, Inst)> = Vec::new();
        for k in 0..f.dfg.blocks[b.index()].insts.len() {
            let i = f.dfg.blocks[b.index()].insts[k];
            let d = &f.dfg.insts[i.index()];
            let (s, e) = (d.args.0 as usize, d.args.1 as usize);
            let at = match d.op {
                Op::Load { .. } => Some(s),
                Op::Store { .. } => Some(s + 1),
                _ => None,
            };
            if let Some(at) = at {
                let mut v = f.dfg.pool[at];
                while alias[v.index()] != v {
                    v = alias[v.index()];
                }
                if let Some(Some((x, c))) = sums.get(v.index()).copied() {
                    let off = match &mut f.dfg.insts[i.index()].op {
                        Op::Load { off, .. } | Op::Store { off, .. } => off,
                        _ => unreachable!("a load or a store"),
                    };
                    let o = i64::from(*off) + c;
                    if reaches(o) {
                        *off = o as i32;
                        f.dfg.pool[at] = x;
                    }
                }
            }
            if !cold || !matches!(f.dfg.insts[i.index()].op, Op::CallIndirect(_) | Op::Call(_)) {
                continue;
            }
            for j in s..e {
                let mut v = f.dfg.pool[j];
                while alias[v.index()] != v {
                    v = alias[v.index()];
                }
                let Some(Some((x, c))) = sums.get(v.index()).copied() else {
                    continue;
                };
                // (One the block computes itself is there already.)
                if let ValueDef::Result(def, _) = f.dfg.values[v.index()].def {
                    if f.dfg.blocks[b.index()].insts[..k].contains(&def) {
                        continue;
                    }
                }
                let n = match own.iter().find(|o| o.0 == v) {
                    Some(o) => o.1,
                    None => {
                        let inst = Inst(f.dfg.insts.len() as u32);
                        let n = f.dfg.make_value(types::I64, ValueDef::Result(inst, 0));
                        let args = f.dfg.intern(&[x]);
                        let results = f.dfg.intern(&[n]);
                        f.dfg.insts.push(InstData {
                            op: Op::AluImm(Alu::Add, c),
                            args,
                            results,
                            ty: types::I64,
                        });
                        alias.push(n);
                        made.push((k, inst));
                        own.push((v, n));
                        n
                    }
                };
                f.dfg.pool[j] = n;
            }
        }
        for (k, inst) in made.into_iter().rev() {
            f.dfg.blocks[b.index()].insts.insert(k, inst);
        }
    }
}

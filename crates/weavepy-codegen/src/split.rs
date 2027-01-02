//! A branch on several conditions joined by `|` (a run of guards) or by `&`
//! (two operands' types) becomes a branch on each.
//!
//! `c1 | c2 | c3` as one value takes each comparison's flags into a register
//! and joins them, and loads everything they test first. A branch a
//! condition compares in place, often against memory: a compare and a jump
//! each, none of them taken. (Joined by `|`, only with one of the targets
//! laid out as cold: where either way is likely, one branch on the joined
//! conditions predicts better than several. Conditions joined by `&` go the
//! same way each time, or nearly.)

use crate::ir::{
    condcodes::IntCC, types, Alu, Block, BlockData, Edge, Function, Inst, InstData, Op, Value,
    ValueDef,
};
use crate::table::Table;
use smallvec::SmallVec;

/// The most conditions of one branch to split.
const MOST: usize = 12;

/// A list that is rarely longer.
type Few<T> = SmallVec<[T; 8]>;

struct Block1<'a> {
    f: &'a Function,
    uses: &'a Table<u32>,
    /// Each instruction of the block's position in it, with the block's
    /// stamp.
    pos: &'a Table<(u32, u32)>,
    stamp: u32,
    /// Instructions before this one don't move (a store or call follows).
    barrier: u32,
}

impl Block1<'_> {
    /// The instruction defining `v`, and its place, if it's in the block.
    fn def(&self, v: Value) -> Option<(Inst, u32)> {
        let ValueDef::Result(i, 0) = self.f.dfg.values[v.index()].def else {
            return None;
        };
        let (stamp, at) = *self.pos.get(i.index())?;
        (stamp == self.stamp).then_some((i, at))
    }

    /// `v`'s conditions, in `out`, and the instructions that only join them
    /// by `by`, in `joins`: `v` is nonzero when any of `out` is (`|`), or
    /// when all are (`&`, of zeros and ones only).
    fn conditions(
        &self,
        v: Value,
        by: Alu,
        joined: bool,
        out: &mut Few<Value>,
        joins: &mut Few<Inst>,
    ) {
        if self.uses[v.index()] == 1 && out.len() < MOST {
            if let Some((i, _)) = self.def(v) {
                let d = &self.f.dfg.insts[i.index()];
                let args = self.f.dfg.slice(d.args);
                match d.op {
                    Op::Alu(op) if op == by => {
                        joins.push(i);
                        self.conditions(args[0], by, true, out, joins);
                        self.conditions(args[1], by, true, out, joins);
                        return;
                    }
                    // (`(x | y) != 0` too, and `x != 0` as `x`.)
                    Op::IcmpImm(IntCC::NotEqual, 0)
                        if self.joins(args[0], by) || (joined && by == Alu::Or) =>
                    {
                        joins.push(i);
                        self.conditions(args[0], by, true, out, joins);
                        return;
                    }
                    _ => {}
                }
            }
        }
        out.push(v);
    }

    fn joins(&self, v: Value, by: Alu) -> bool {
        self.uses[v.index()] == 1
            && self.def(v).is_some_and(
                |(i, _)| matches!(self.f.dfg.insts[i.index()].op, Op::Alu(op) if op == by),
            )
    }

    /// Whether `v` is zero or one: a comparison's result.
    fn boolean(&self, v: Value) -> bool {
        let ValueDef::Result(i, 0) = self.f.dfg.values[v.index()].def else {
            return false;
        };
        matches!(
            self.f.dfg.insts[i.index()].op,
            Op::Icmp(_) | Op::IcmpImm(..) | Op::Fcmp(_)
        )
    }

    /// The instructions that compute `v` and nothing else, in `out`.
    fn own(&self, v: Value, out: &mut Few<(u32, Inst)>) {
        if self.uses[v.index()] != 1 {
            return;
        }
        let Some((i, at)) = self.def(v) else {
            return;
        };
        let d = &self.f.dfg.insts[i.index()];
        let moves = match d.op {
            Op::Load { .. } => at > self.barrier,
            Op::Iconst(_)
            | Op::Icmp(_)
            | Op::IcmpImm(..)
            | Op::Fcmp(_)
            | Op::Alu(_)
            | Op::AluImm(..)
            | Op::Uextend
            | Op::Sextend
            | Op::Ireduce => true,
            _ => false,
        };
        if !moves || out.len() >= 24 {
            return;
        }
        out.push((at, i));
        for &a in self.f.dfg.slice(d.args) {
            self.own(a, out);
        }
    }
}

/// Split `f`'s joined guards. `uses` counts each value's uses.
#[inline(never)]
pub(crate) fn split(f: &mut Function, uses: &Table<u32>) {
    let mut pos: Table<(u32, u32)> = Table::new();
    let mut stamp = 0;
    // The blocks made, each after which of the layout's.
    let mut made: Vec<(usize, Vec<Block>)> = Vec::new();
    for bi in 0..f.layout.len() {
        let b = f.layout[bi];
        let Some(&last) = f.dfg.blocks[b.index()].insts.last() else {
            continue;
        };
        let Op::Brif(t, e) = f.dfg.insts[last.index()].op else {
            continue;
        };
        let cond = f.dfg.slice(f.dfg.insts[last.index()].args)[0];
        if t.block == e.block || uses.get(cond.index()) != Some(&1) {
            continue;
        }
        let ValueDef::Result(ci, 0) = f.dfg.values[cond.index()].def else {
            continue;
        };
        // (`(x | y) != 0` and `(x & y) != 0` too.)
        let join = match f.dfg.insts[ci.index()].op {
            Op::IcmpImm(IntCC::NotEqual, 0) => {
                let x = f.dfg.slice(f.dfg.insts[ci.index()].args)[0];
                match f.dfg.values[x.index()].def {
                    ValueDef::Result(i, 0) => &f.dfg.insts[i.index()].op,
                    _ => continue,
                }
            }
            _ => &f.dfg.insts[ci.index()].op,
        };
        let by = match *join {
            Op::Alu(op @ (Alu::Or | Alu::And)) => op,
            _ => continue,
        };
        let cold = |b: Block| f.dfg.blocks[b.index()].cold;
        if by == Alu::Or && !cold(t.block) && !cold(e.block) {
            continue;
        }
        if pos.is_empty() {
            pos = Table::of((0, 0), f.dfg.insts.len());
        }
        stamp += 1;
        let mut barrier = 0;
        for (k, &i) in f.dfg.blocks[b.index()].insts.iter().enumerate() {
            // (From one, so that the barrier's zero is before them all.)
            let at = k as u32 + 1;
            pos[i.index()] = (stamp, at);
            if matches!(
                f.dfg.insts[i.index()].op,
                Op::Store { .. } | Op::CallIndirect(_) | Op::Call(_)
            ) {
                barrier = at;
            }
        }
        let cx = Block1 {
            f,
            uses,
            pos: &pos,
            stamp,
            barrier,
        };
        let (mut conds, mut joins) = (Few::new(), Few::new());
        cx.conditions(cond, by, false, &mut conds, &mut joins);
        if conds.len() < 2 || (by == Alu::And && !conds.iter().all(|&v| cx.boolean(v))) {
            continue;
        }
        // Each condition's own instructions, in order; the rest stay ahead
        // of the first branch.
        let mut steps: SmallVec<[(u32, Value, Few<(u32, Inst)>); 4]> = conds
            .into_iter()
            .map(|v| {
                let mut own = Few::new();
                cx.own(v, &mut own);
                own.sort_unstable();
                (cx.def(v).map_or(0, |d| d.1), v, own)
            })
            .collect();
        steps.sort_by_key(|s| s.0);
        // (A moved instruction's place is marked taken.)
        for (_, _, own) in &steps {
            for &(_, i) in own {
                pos[i.index()].0 = 0;
            }
        }
        for &i in &joins {
            pos[i.index()].0 = 0;
        }
        let cold = f.dfg.blocks[b.index()].cold;
        let mut insts = std::mem::take(&mut f.dfg.blocks[b.index()].insts);
        insts.pop();
        insts.retain(|i| pos[i.index()].0 == stamp);
        let n = steps.len();
        let mut blocks = Vec::with_capacity(n - 1);
        let mut at = b;
        for (k, (_, v, own)) in steps.into_iter().enumerate() {
            insts.extend(own.into_iter().map(|o| o.1));
            if k + 1 == n {
                let a = f.dfg.intern(&[v]);
                f.dfg.insts[last.index()].args = a;
                insts.push(last);
                f.dfg.blocks[at.index()].insts = insts;
                break;
            }
            let next = Block(f.dfg.blocks.len() as u32);
            f.dfg.blocks.push(BlockData {
                params: SmallVec::new(),
                insts: SmallVec::new(),
                cold,
                inserted: true,
            });
            let args = f.dfg.intern(&[v]);
            let br = Inst(f.dfg.insts.len() as u32);
            let on = Edge {
                block: next,
                args: (0, 0),
            };
            f.dfg.insts.push(InstData {
                op: if by == Alu::Or {
                    Op::Brif(t, on)
                } else {
                    Op::Brif(on, e)
                },
                args,
                results: (0, 0),
                ty: types::I64,
            });
            insts.push(br);
            f.dfg.blocks[at.index()].insts = std::mem::take(&mut insts);
            blocks.push(next);
            at = next;
        }
        pos.resize(f.dfg.insts.len(), (0, 0));
        made.push((bi, blocks));
    }
    if made.is_empty() {
        return;
    }
    let old = std::mem::take(&mut f.layout);
    let mut made = made.into_iter().peekable();
    f.layout.reserve(old.len());
    for (bi, b) in old.into_iter().enumerate() {
        f.layout.push(b);
        if let Some((_, blocks)) = made.next_if(|m| m.0 == bi) {
            f.layout.extend(blocks);
        }
    }
}

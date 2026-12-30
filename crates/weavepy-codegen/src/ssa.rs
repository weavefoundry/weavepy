//! Variables to SSA values, once every block is known (Braun et al.'s
//! construction, run over sealed blocks): a read before its block defines
//! the variable takes its predecessor's value, or, where edges merge, a
//! new block parameter that each edge passes its value to.

use crate::ir::{
    Block, Edge, Function, Inst, InstData, JumpTable, Op, Type, Value, ValueDef, Variable,
};
use crate::table::Table;

/// An edge into a block: a jump's or a `brif`'s (its `then` or `else`),
/// or a jump table's entry (`u32::MAX`: its default).
#[derive(Copy, Clone, Debug)]
enum EdgeRef {
    Inst(Inst, bool),
    Table(JumpTable, u32),
}

/// What stands for each value: itself, unless it was replaced.
struct Aliases(Vec<Value>);

impl Aliases {
    fn cover(&mut self, n: usize) {
        for i in self.0.len()..n {
            self.0.push(Value(i as u32));
        }
    }

    fn set(&mut self, v: Value, to: Value) {
        self.cover(v.index() + 1);
        self.0[v.index()] = to;
    }

    fn get(&mut self, v: Value) -> Value {
        let mut end = v;
        // (Bounded: two parameters that only pass each other around.)
        for _ in 0..64 {
            match self.0.get(end.index()) {
                Some(&n) if n != end => end = n,
                _ => break,
            }
        }
        // (The next look at any value passed takes one step.)
        let mut at = v;
        while at != end {
            let next = std::mem::replace(&mut self.0[at.index()], end);
            if next == at {
                break;
            }
            at = next;
        }
        end
    }
}

/// A variable's definitions: each block's last is the one that counts.
pub(crate) type Defs = Vec<(Block, Value)>;

const NONE: Value = Value(u32::MAX);

/// What a variable that's read holds in each block.
struct Held {
    /// At the end of a block that defines it ([`NONE`]: that doesn't).
    end: Table<Value>,
    /// At the start of a block, once that was asked.
    start: Table<Value>,
}

struct Ssa<'a> {
    f: &'a mut Function,
    tys: &'a [Type],
    /// By variable; those that are read alone.
    held: Vec<Option<Held>>,
    /// The edges into each block, flat:
    /// `preds[pred_at[b]..pred_at[b + 1]]`.
    preds: Table<(Block, EdgeRef)>,
    pred_at: Table<u32>,
    /// The block parameters made for merges, by block.
    phis: Vec<(Block, Value)>,
}

/// Every edge out of the blocks of `f`'s layout, in order.
fn each_edge(f: &Function, mut g: impl FnMut(Block, Block, EdgeRef)) {
    for &b in &f.layout {
        let Some(&last) = f.dfg.blocks[b.index()].insts.last() else {
            continue;
        };
        match &f.dfg.insts[last.index()].op {
            Op::Jump(e) => g(b, e.block, EdgeRef::Inst(last, true)),
            Op::Brif(t, e) => {
                g(b, t.block, EdgeRef::Inst(last, true));
                g(b, e.block, EdgeRef::Inst(last, false));
            }
            Op::BrTable(jt) => {
                let t = &f.dfg.tables[jt.index()];
                g(b, t.default.block, EdgeRef::Table(*jt, u32::MAX));
                for (i, c) in t.table.iter().enumerate() {
                    g(b, c.block, EdgeRef::Table(*jt, i as u32));
                }
            }
            _ => {}
        }
    }
}

#[inline(never)]
pub(crate) fn resolve(
    f: &mut Function,
    tys: &[Type],
    defs: &[Defs],
    reads: &[(Value, Block, Variable)],
) {
    if reads.is_empty() {
        return;
    }
    let nb = f.dfg.blocks.len();
    let mut pred_at = Table::of(0u32, nb + 1);
    each_edge(f, |_, to, _| pred_at[to.index()] += 1);
    let mut n = 0;
    for at in &mut pred_at {
        n += std::mem::replace(at, n);
    }
    let mut fill = pred_at.clone();
    let mut preds = Table::of((Block(0), EdgeRef::Inst(Inst(0), true)), n as usize);
    each_edge(f, |from, to, edge| {
        let at = &mut fill[to.index()];
        preds[*at as usize] = (from, edge);
        *at += 1;
    });
    let mut held: Vec<Option<Held>> = Vec::new();
    held.resize_with(tys.len(), || None);
    for &(_, _, var) in reads {
        held[var.index()].get_or_insert_with(|| {
            let mut end = Table::of(NONE, nb);
            for &(b, v) in &defs[var.index()] {
                end[b.index()] = v;
            }
            Held {
                end,
                start: Table::of(NONE, nb),
            }
        });
    }
    let mut s = Ssa {
        f,
        tys,
        held,
        preds,
        pred_at,
        phis: Vec::new(),
    };
    let mut alias = Aliases(Vec::new());
    for &(p, b, var) in reads {
        let v = s.read_entry(b, var);
        alias.set(p, v);
    }
    s.remove_trivial_phis(&mut alias);
    let f = s.f;
    alias.cover(f.dfg.values.len());
    let mut resolve = |v: Value| alias.get(v);
    for x in &mut f.dfg.pool {
        *x = resolve(*x);
    }
    for t in &mut f.dfg.tables {
        for x in t.default.args.iter_mut() {
            *x = resolve(*x);
        }
        for c in &mut t.table {
            for x in c.args.iter_mut() {
                *x = resolve(*x);
            }
        }
    }
}

impl Ssa<'_> {
    /// What `var`, which is read, holds.
    fn of(&mut self, var: Variable) -> &mut Held {
        self.held[var.index()]
            .as_mut()
            .expect("a variable that is read")
    }

    /// The edges into `b`, by index into `preds`.
    fn edges_into(&self, b: Block) -> std::ops::Range<usize> {
        self.pred_at[b.index()] as usize..self.pred_at[b.index() + 1] as usize
    }

    /// The variable's value at the end of `b`.
    fn read_end(&mut self, b: Block, var: Variable) -> Value {
        match self.of(var).end[b.index()] {
            NONE => self.read_entry(b, var),
            v => v,
        }
    }

    /// The variable's value at the start of `b`.
    fn read_entry(&mut self, b: Block, var: Variable) -> Value {
        let known = self.of(var).start[b.index()];
        if known != NONE {
            return known;
        }
        let preds = self.edges_into(b);
        let ty = self.tys[var.index()];
        if preds.is_empty() {
            // Read before any definition: zero, as Cranelift has it.
            let v = self.zero_at_entry(ty);
            self.of(var).start[b.index()] = v;
            return v;
        }
        if preds.len() == 1 && self.preds[preds.start].0 != b {
            let v = self.read_end(self.preds[preds.start].0, var);
            self.of(var).start[b.index()] = v;
            return v;
        }
        let n = self.f.dfg.blocks[b.index()].params.len() as u32;
        let phi = self.f.dfg.make_value(ty, ValueDef::Param(b, n));
        self.f.dfg.blocks[b.index()].params.push(phi);
        self.of(var).start[b.index()] = phi;
        self.phis.push((b, phi));
        for i in preds {
            let (pred, edge) = self.preds[i];
            let v = self.read_end(pred, var);
            self.append_arg(edge, v);
        }
        phi
    }

    /// Drop the merge parameters every edge passes the same value (or the
    /// parameter itself) to, the value taking their place, until none is
    /// left: a variable a loop never assigns has a parameter at the loop's
    /// head otherwise.
    fn remove_trivial_phis(&mut self, alias: &mut Aliases) {
        let mut live: Vec<(Block, Value)> = std::mem::take(&mut self.phis);
        loop {
            let mut changed = false;
            let mut i = 0;
            while i < live.len() {
                let (b, phi) = live[i];
                let Some(at) = self.f.dfg.blocks[b.index()]
                    .params
                    .iter()
                    .position(|&p| p == phi)
                else {
                    live.swap_remove(i);
                    continue;
                };
                let mut same: Option<Value> = None;
                let mut trivial = true;
                for i in self.edges_into(b) {
                    let edge = self.preds[i].1;
                    let arg = alias.get(self.edge_arg(edge, at));
                    if arg == phi || Some(arg) == same {
                        continue;
                    }
                    if same.is_some() {
                        trivial = false;
                        break;
                    }
                    same = Some(arg);
                }
                if !trivial {
                    i += 1;
                    continue;
                }
                let to = match same {
                    Some(v) => v,
                    None => self.zero_at_entry(self.f.dfg.value_type(phi)),
                };
                alias.set(phi, to);
                self.f.dfg.blocks[b.index()].params.remove(at);
                for i in self.edges_into(b) {
                    let edge = self.preds[i].1;
                    self.remove_arg(edge, at);
                }
                live.swap_remove(i);
                changed = true;
            }
            if !changed {
                break;
            }
        }
    }

    fn edge_arg(&self, edge: EdgeRef, at: usize) -> Value {
        let dfg = &self.f.dfg;
        match edge {
            EdgeRef::Inst(inst, first) => match &dfg.insts[inst.index()].op {
                Op::Jump(e) => dfg.slice(e.args)[at],
                Op::Brif(t, _) if first => dfg.slice(t.args)[at],
                Op::Brif(_, e) => dfg.slice(e.args)[at],
                _ => unreachable!("an edge of a branch"),
            },
            EdgeRef::Table(jt, i) => {
                let t = &dfg.tables[jt.index()];
                if i == u32::MAX {
                    t.default.args[at]
                } else {
                    t.table[i as usize].args[at]
                }
            }
        }
    }

    fn remove_arg(&mut self, edge: EdgeRef, at: usize) {
        let dfg = &mut self.f.dfg;
        match edge {
            EdgeRef::Inst(inst, first) => {
                let shrink = |dfg: &mut crate::ir::DataFlowGraph, e: Edge| -> Edge {
                    let start = dfg.pool.len() as u32;
                    let (s, end) = (e.args.0 as usize, e.args.1 as usize);
                    dfg.pool.extend_from_within(s..s + at);
                    dfg.pool.extend_from_within(s + at + 1..end);
                    Edge {
                        block: e.block,
                        args: (start, dfg.pool.len() as u32),
                    }
                };
                let op = dfg.insts[inst.index()].op.clone();
                let op = match op {
                    Op::Jump(e) => Op::Jump(shrink(dfg, e)),
                    Op::Brif(t, e) if first => Op::Brif(shrink(dfg, t), e),
                    Op::Brif(t, e) => Op::Brif(t, shrink(dfg, e)),
                    other => other,
                };
                dfg.insts[inst.index()].op = op;
            }
            EdgeRef::Table(jt, i) => {
                let t = &mut dfg.tables[jt.index()];
                if i == u32::MAX {
                    t.default.args.remove(at);
                } else {
                    t.table[i as usize].args.remove(at);
                }
            }
        }
    }

    fn append_arg(&mut self, edge: EdgeRef, v: Value) {
        let dfg = &mut self.f.dfg;
        match edge {
            EdgeRef::Inst(inst, first) => {
                let grow = |dfg: &mut crate::ir::DataFlowGraph, e: Edge| -> Edge {
                    let start = dfg.pool.len() as u32;
                    dfg.pool
                        .extend_from_within(e.args.0 as usize..e.args.1 as usize);
                    dfg.pool.push(v);
                    Edge {
                        block: e.block,
                        args: (start, dfg.pool.len() as u32),
                    }
                };
                let op = dfg.insts[inst.index()].op.clone();
                let op = match op {
                    Op::Jump(e) => Op::Jump(grow(dfg, e)),
                    Op::Brif(t, e) if first => Op::Brif(grow(dfg, t), e),
                    Op::Brif(t, e) => Op::Brif(t, grow(dfg, e)),
                    other => other,
                };
                dfg.insts[inst.index()].op = op;
            }
            EdgeRef::Table(jt, i) => {
                let t = &mut dfg.tables[jt.index()];
                if i == u32::MAX {
                    t.default.args.push(v);
                } else {
                    t.table[i as usize].args.push(v);
                }
            }
        }
    }

    fn zero_at_entry(&mut self, ty: Type) -> Value {
        let entry = self.f.layout[0];
        let dfg = &mut self.f.dfg;
        let inst = Inst(dfg.insts.len() as u32);
        let v = dfg.make_value(ty, ValueDef::Result(inst, 0));
        let results = dfg.intern(&[v]);
        let op = if ty.is_float() {
            Op::Fconst(0)
        } else {
            Op::Iconst(0)
        };
        dfg.insts.push(InstData {
            op,
            args: (0, 0),
            results,
            ty,
        });
        dfg.blocks[entry.index()].insts.insert(0, inst);
        v
    }
}

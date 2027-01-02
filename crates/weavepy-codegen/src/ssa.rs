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

/// What the variable being resolved holds in each block. (One at a time:
/// a table of every block for each variable is mostly empty, and a long
/// function's took longer to clear than to fill.)
struct Held {
    ty: Type,
    /// At the end of a block that defines it ([`NONE`]: that doesn't).
    end: Table<Value>,
    /// At the start of a block, once that was asked.
    start: Table<Value>,
    /// The blocks `start` has an answer for.
    asked: Vec<Block>,
}

struct Ssa<'a> {
    f: &'a mut Function,
    held: Held,
    /// The edges into each block, flat:
    /// `preds[pred_at[b]..pred_at[b + 1]]`.
    preds: Table<(Block, EdgeRef)>,
    pred_at: Table<u32>,
    /// The merges found, in order.
    phis: Vec<Phi>,
    /// What the edges into each merge's block pass it, in the order of
    /// [`Ssa::edges_into`]: a stretch per merge.
    phi_args: Vec<Value>,
}

/// A merge: a block parameter to be. (It and its arguments join the block
/// and the edges once the merges that aren't needed are gone: most of a
/// long function's are, and taking an argument out of an edge copies the
/// others.)
#[derive(Copy, Clone)]
struct Phi {
    block: Block,
    value: Value,
    /// Its stretch of `phi_args`.
    args: u32,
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
    let held = Held {
        ty: tys[0],
        end: Table::of(NONE, nb),
        start: Table::of(NONE, nb),
        asked: Vec::new(),
    };
    let mut s = Ssa {
        f,
        held,
        preds,
        pred_at,
        phis: Vec::new(),
        phi_args: Vec::new(),
    };
    let mut alias = Aliases(Vec::new());
    // The reads by variable, each one's in order.
    let mut read_at = vec![0u32; tys.len() + 1];
    for &(_, _, var) in reads {
        read_at[var.index() + 1] += 1;
    }
    for i in 1..read_at.len() {
        read_at[i] += read_at[i - 1];
    }
    let mut by_var = vec![0u32; reads.len()];
    let mut fill = read_at.clone();
    for (i, &(_, _, var)) in reads.iter().enumerate() {
        let at = &mut fill[var.index()];
        by_var[*at as usize] = i as u32;
        *at += 1;
    }
    for (var, span) in read_at.windows(2).enumerate() {
        if span[0] == span[1] {
            continue;
        }
        s.held.ty = tys[var];
        for &(b, v) in &defs[var] {
            s.held.end[b.index()] = v;
        }
        for &i in &by_var[span[0] as usize..span[1] as usize] {
            let (p, b, _) = reads[i as usize];
            let v = s.read_entry(b);
            alias.set(p, v);
        }
        for &(b, _) in &defs[var] {
            s.held.end[b.index()] = NONE;
        }
        while let Some(b) = s.held.asked.pop() {
            s.held.start[b.index()] = NONE;
        }
    }
    s.settle_phis(&mut alias);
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
    fn starts_with(&mut self, b: Block, v: Value) {
        self.held.start[b.index()] = v;
        self.held.asked.push(b);
    }

    /// The edges into `b`, by index into `preds`.
    fn edges_into(&self, b: Block) -> std::ops::Range<usize> {
        self.pred_at[b.index()] as usize..self.pred_at[b.index() + 1] as usize
    }

    /// The variable's value at the end of `b`.
    fn read_end(&mut self, b: Block) -> Value {
        match self.held.end[b.index()] {
            NONE => self.read_entry(b),
            v => v,
        }
    }

    /// The variable's value at the start of `b`.
    fn read_entry(&mut self, b: Block) -> Value {
        let known = self.held.start[b.index()];
        if known != NONE {
            return known;
        }
        let preds = self.edges_into(b);
        let ty = self.held.ty;
        if preds.is_empty() {
            // Read before any definition: zero, as Cranelift has it.
            let v = self.zero_at_entry(ty);
            self.starts_with(b, v);
            return v;
        }
        if preds.len() == 1 && self.preds[preds.start].0 != b {
            let v = self.read_end(self.preds[preds.start].0);
            self.starts_with(b, v);
            return v;
        }
        // (Its place among the parameters is `add_phis`'s to say.)
        let phi = self.f.dfg.make_value(ty, ValueDef::Param(b, u32::MAX));
        self.starts_with(b, phi);
        let args = self.phi_args.len();
        self.phis.push(Phi {
            block: b,
            value: phi,
            args: args as u32,
        });
        self.phi_args.resize(args + preds.len(), NONE);
        for (k, i) in preds.enumerate() {
            let v = self.read_end(self.preds[i].0);
            self.phi_args[args + k] = v;
        }
        phi
    }

    /// Drop the merges every edge passes the same value (or the merge
    /// itself) to, the value taking their place, until none is left: a
    /// variable a loop never assigns has one at the loop's head otherwise.
    /// The rest become parameters of their blocks.
    fn settle_phis(&mut self, alias: &mut Aliases) {
        let mut phis = std::mem::take(&mut self.phis);
        let mut live: Vec<u32> = (0..phis.len() as u32).collect();
        loop {
            let mut changed = false;
            let mut i = 0;
            while i < live.len() {
                let phi = phis[live[i] as usize];
                let mut same: Option<Value> = None;
                let mut trivial = true;
                let args = phi.args as usize;
                let args = args..args + self.edges_into(phi.block).len();
                for &arg in &self.phi_args[args] {
                    let arg = alias.get(arg);
                    if arg == phi.value || Some(arg) == same {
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
                    None => self.zero_at_entry(self.f.dfg.value_type(phi.value)),
                };
                alias.set(phi.value, to);
                live.swap_remove(i);
                changed = true;
            }
            if !changed {
                break;
            }
        }
        // By block, in the order they were found.
        live.sort_unstable_by_key(|&i| (phis[i as usize].block.index(), i));
        let kept: Vec<Phi> = live.iter().map(|&i| phis[i as usize]).collect();
        phis.clear();
        for of_block in kept.chunk_by(|a, b| a.block == b.block) {
            self.add_phis(of_block);
        }
    }

    /// Make `phis`, all of one block, its last parameters.
    fn add_phis(&mut self, phis: &[Phi]) {
        let b = phis[0].block;
        for phi in phis {
            let n = self.f.dfg.blocks[b.index()].params.len() as u32;
            self.f.dfg.values[phi.value.index()].def = ValueDef::Param(b, n);
            self.f.dfg.blocks[b.index()].params.push(phi.value);
        }
        let mut args = Vec::with_capacity(phis.len());
        for (k, i) in self.edges_into(b).enumerate() {
            args.clear();
            args.extend(phis.iter().map(|p| self.phi_args[p.args as usize + k]));
            self.append_args(self.preds[i].1, &args);
        }
    }

    fn append_args(&mut self, edge: EdgeRef, more: &[Value]) {
        let dfg = &mut self.f.dfg;
        match edge {
            EdgeRef::Inst(inst, first) => {
                let grow = |dfg: &mut crate::ir::DataFlowGraph, e: Edge| -> Edge {
                    let start = dfg.pool.len() as u32;
                    dfg.pool
                        .extend_from_within(e.args.0 as usize..e.args.1 as usize);
                    dfg.pool.extend_from_slice(more);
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
                    t.default.args.extend_from_slice(more);
                } else {
                    t.table[i as usize].args.extend_from_slice(more);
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

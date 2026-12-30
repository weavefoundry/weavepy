//! The order blocks are emitted in, which values live across blocks, and
//! where.

use crate::ir::{Alu, Block, Function, Inst, InstData, Op, Value, ValueDef};
use crate::table::Table;

/// No block.
pub(crate) const NO_BLOCK: u32 = u32::MAX;

/// What code generation needs to know about a function before it starts.
pub(crate) struct Analysis {
    /// The reachable blocks in emission order: the hot ones in layout
    /// order, then the cold ones.
    pub order: Vec<Block>,
    /// How many of them are hot.
    pub hot: usize,
    /// The block whose only edge enters each block, when a single-edge block
    /// takes its register state from it (see [`Analysis::inherits`]).
    pub single_pred: Table<u32>,
    /// Each value's uses, over the whole function.
    pub uses: Table<u32>,
    /// Each value's index among the values that live across blocks
    /// (`u32::MAX`: it lives in one block, or is rematerialized).
    pub gidx: Table<u32>,
    pub globals: Table<Value>,
    /// The values live into each block, a bitset over `globals`.
    pub live_in: Table<u64>,
    pub words: usize,
    /// Values rematerialized where they're used, rather than kept.
    pub remat: Table<bool>,
    /// Every reachable instruction's uses (see [`each_use_of`]), flat, block
    /// by block in emission order: an instruction's are
    /// `use_vals[use_span[inst]]`, a block's `use_vals[block_uses[b]]`.
    pub use_vals: Table<Value>,
    pub use_span: Table<(u32, u32)>,
    pub block_uses: Table<(u32, u32)>,
    /// How each block of the layout ends.
    pub ends: Table<End>,
    /// Each block's position in `order` (`u32::MAX`: not in it).
    pub pos: Table<u32>,
    /// The positions of the predecessors of the block at position `p`, one
    /// for each edge, in order: `preds[pred_at[p]..pred_at[p + 1]]`.
    pub pred_at: Table<u32>,
    pub preds: Table<u32>,
    /// How many results each block's instructions have.
    pub block_results: Table<u32>,
    /// The instructions that may be a pinned value, or the stack pointer,
    /// plus a constant, in emission order.
    pub leas: Vec<Inst>,
    /// The signatures of the calls, by index, each once: a function has a
    /// handful of signatures and can have hundreds of calls.
    pub sigs: Vec<usize>,
}

impl Analysis {
    /// The uses of `b`'s instructions, in order.
    #[inline]
    pub(crate) fn uses_in(&self, b: Block) -> &[Value] {
        let (s, e) = self.block_uses[b.index()];
        &self.use_vals[s as usize..e as usize]
    }

    pub(crate) fn live_in(&self, b: Block) -> &[u64] {
        let at = b.index() * self.words;
        &self.live_in[at..at + self.words]
    }

    /// Whether `b` starts from its only predecessor's register state.
    pub(crate) fn inherits(&self, b: Block) -> bool {
        self.single_pred[b.index()] != NO_BLOCK
    }
}

/// The blocks a terminator branches to.
#[inline(always)]
pub(crate) fn successors(func: &Function, inst: Inst, mut f: impl FnMut(Block)) {
    match &func.dfg.insts[inst.index()].op {
        Op::Jump(e) => f(e.block),
        Op::Brif(t, e) => {
            f(t.block);
            f(e.block);
        }
        Op::BrTable(jt) => {
            let t = &func.dfg.tables[jt.index()];
            f(t.default.block);
            for c in &t.table {
                f(c.block);
            }
        }
        _ => {}
    }
}

/// Every value the instruction `d` reads: its operands, then its branch
/// arguments.
#[inline(always)]
fn each_use_of(func: &Function, d: &InstData, mut f: impl FnMut(Value)) {
    for &v in func.dfg.slice(d.args) {
        f(v);
    }
    match &d.op {
        Op::Jump(e) => func.dfg.slice(e.args).iter().copied().for_each(&mut f),
        Op::Brif(t, e) => {
            func.dfg.slice(t.args).iter().copied().for_each(&mut f);
            func.dfg.slice(e.args).iter().copied().for_each(&mut f);
        }
        Op::BrTable(jt) => {
            let t = &func.dfg.tables[jt.index()];
            t.default.args.iter().copied().for_each(&mut f);
            for c in &t.table {
                c.args.iter().copied().for_each(&mut f);
            }
        }
        _ => {}
    }
}

/// Whether `v` is a value worth recomputing at each use rather than
/// keeping: a constant, or a constant offset from a pinned value (see
/// [`Analysis`]; decided after pinning).
fn is_const(func: &Function, v: Value) -> bool {
    match func.dfg.values[v.index()].def {
        ValueDef::Result(inst, 0) => matches!(
            func.dfg.insts[inst.index()].op,
            Op::Iconst(_) | Op::Fconst(_) | Op::StackAddr(..)
        ),
        _ => false,
    }
}

/// How a block ends, as the walks over a function's edges read it: from one
/// small table, and not each time from its last instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// Nothing follows it (it returns, or has no instructions).
    Out,
    Jump(Block),
    Brif(Block, Block),
    /// A branch through a table: that instruction.
    Table(Inst),
}

impl End {
    fn of(func: &Function, b: Block) -> Self {
        let Some(&last) = func.dfg.blocks[b.index()].insts.last() else {
            return End::Out;
        };
        match func.dfg.insts[last.index()].op {
            Op::Jump(e) => End::Jump(e.block),
            Op::Brif(t, e) => End::Brif(t.block, e.block),
            Op::BrTable(_) => End::Table(last),
            _ => End::Out,
        }
    }

    /// The blocks that follow (see [`successors`]).
    #[inline(always)]
    pub(crate) fn each(self, func: &Function, mut f: impl FnMut(Block)) {
        match self {
            End::Out => {}
            End::Jump(b) => f(b),
            End::Brif(t, e) => {
                f(t);
                f(e);
            }
            End::Table(i) => successors(func, i, f),
        }
    }
}

/// The edges into a block: how many, and what the last one found is.
#[derive(Clone, Copy, Default)]
struct Entered {
    n: u32,
    by_brif: bool,
    by_jump: bool,
}

#[allow(clippy::too_many_lines)]
#[inline(never)]
pub(crate) fn analyze(func: &Function) -> Analysis {
    let dfg = &func.dfg;
    let nblocks = dfg.blocks.len();
    let entry = func.layout[0];
    let mut ends = Table::of(End::Out, nblocks);
    let mut entered = Table::of(Entered::default(), nblocks);
    for &b in &func.layout {
        let end = End::of(func, b);
        ends[b.index()] = end;
        end.each(func, |s| {
            let e = &mut entered[s.index()];
            e.n += 1;
            e.by_brif = matches!(end, End::Brif(..));
            e.by_jump = matches!(end, End::Jump(_));
        });
    }

    // Reachability, from the entry.
    let mut reach = Table::of(false, nblocks);
    let mut work = vec![entry];
    reach[entry.index()] = true;
    while let Some(b) = work.pop() {
        ends[b.index()].each(func, |s| {
            if !reach[s.index()] {
                reach[s.index()] = true;
                work.push(s);
            }
        });
    }
    // Cold: what the builder marked, and exits: blocks that return, entered
    // only by one side of one conditional branch (a guard's deopt, an error
    // path), whose code would otherwise sit between a loop's hot blocks.
    let cold = |b: Block| {
        let bd = &dfg.blocks[b.index()];
        let e = entered[b.index()];
        b != entry
            // (A slow path that one block always goes on to is no colder than
            // that block: the branch that chose it folded away.)
            && ((bd.cold && !(e.n == 1 && e.by_jump))
                || (e.n == 1
                    && e.by_brif
                    && ends[b.index()] == End::Out
                    && bd.insts.len() > 1
                    && bd
                        .insts
                        .last()
                        .is_some_and(|l| matches!(dfg.insts[l.index()].op, Op::Return))))
    };
    // And what only cold blocks branch to (a slow path's own blocks).
    let mut is_cold: Table<bool> = (0..nblocks).map(|i| cold(Block(i as u32))).collect();
    let mut hot_preds = Table::of(0u32, nblocks);
    for &b in &func.layout {
        if reach[b.index()] && !is_cold[b.index()] {
            ends[b.index()].each(func, |s| hot_preds[s.index()] += 1);
        }
    }
    let mut work: Vec<Block> = func
        .layout
        .iter()
        .copied()
        .filter(|&b| {
            reach[b.index()] && b != entry && !is_cold[b.index()] && hot_preds[b.index()] == 0
        })
        .collect();
    while let Some(b) = work.pop() {
        if is_cold[b.index()] {
            continue;
        }
        is_cold[b.index()] = true;
        ends[b.index()].each(func, |s| {
            hot_preds[s.index()] -= 1;
            if hot_preds[s.index()] == 0 && s != entry && reach[s.index()] {
                work.push(s);
            }
        });
    }
    let mut order: Vec<Block> = Vec::with_capacity(func.layout.len());
    let mut last: Vec<Block> = Vec::new();
    for &b in &func.layout {
        if reach[b.index()] {
            if is_cold[b.index()] {
                last.push(b);
            } else {
                order.push(b);
            }
        }
    }
    let hot = order.len();
    order.append(&mut last);
    let mut pos = Table::of(NO_BLOCK, nblocks);
    for (i, b) in order.iter().enumerate() {
        pos[b.index()] = i as u32;
    }

    // One walk over the instructions: each one's uses (every later walk
    // reads them flat), how often each value is used, the constants, and
    // the values used outside the block that defines them, numbered in
    // order of first such use, with each block's upward-exposed uses of
    // them (flat, by block: `ue[ue_at[b]..ue_at[b + 1]]` for the block at
    // position `b` of `order`).
    let nv = dfg.values.len();
    let mut uses = Table::of(0u32, nv);
    let mut remat = Table::of(false, nv);
    // The block that defines each value, of those the walk has seen.
    let mut def_block = Table::of(NO_BLOCK, nv);
    let mut use_span = Table::of((0u32, 0u32), dfg.insts.len());
    let mut use_vals: Table<Value> = Vec::with_capacity(dfg.insts.len() * 2).into();
    let mut block_uses = Table::of((0u32, 0u32), nblocks);
    let mut gidx = Table::of(u32::MAX, nv);
    let mut globals = Table::new();
    // The last block each global was found exposed in.
    let mut seen: Table<u32> = Table::new();
    let mut ue: Table<u32> = Table::new();
    let mut ue_at: Table<u32> = Vec::with_capacity(order.len() + 1).into();
    let mut block_results = Table::of(0u32, nblocks);
    let mut leas = Vec::new();
    let mut sigs = Vec::new();
    let mut called = vec![false; dfg.sigs.len()];
    for &b in &order {
        let mut results = 0;
        ue_at.push(ue.len() as u32);
        let block_start = use_vals.len() as u32;
        let bd = &dfg.blocks[b.index()];
        for &p in &bd.params {
            def_block[p.index()] = b.0;
        }
        for &inst in &bd.insts {
            let d = &dfg.insts[inst.index()];
            let start = use_vals.len() as u32;
            each_use_of(func, d, |v| {
                use_vals.push(v);
                uses[v.index()] += 1;
                let db = def_block[v.index()];
                // (A value whose definition the walk hasn't met may still
                // be a constant.)
                if db != b.0 && !remat[v.index()] && (db != NO_BLOCK || !is_const(func, v)) {
                    let mut g = gidx[v.index()];
                    if g == u32::MAX {
                        g = globals.len() as u32;
                        gidx[v.index()] = g;
                        globals.push(v);
                        seen.push(NO_BLOCK);
                    }
                    if std::mem::replace(&mut seen[g as usize], b.0) != b.0 {
                        ue.push(g);
                    }
                }
            });
            use_span[inst.index()] = (start, use_vals.len() as u32);
            let mut constant = false;
            match d.op {
                Op::Iconst(_) | Op::Fconst(_) => constant = true,
                Op::StackAddr(..) => {
                    constant = true;
                    leas.push(inst);
                }
                Op::AluImm(Alu::Add, _) if d.ty.bits() == 64 => leas.push(inst),
                Op::CallIndirect(_) | Op::Call(_) => {
                    let sig = match d.op {
                        Op::Call(fr) => dfg.funcs[fr.index()].sig,
                        Op::CallIndirect(sig) => sig,
                        _ => unreachable!("a call"),
                    };
                    if !std::mem::replace(&mut called[sig.index()], true) {
                        sigs.push(sig.index());
                    }
                }
                _ => {}
            }
            results += d.results.1 - d.results.0;
            for &r in dfg.slice(d.results) {
                def_block[r.index()] = b.0;
                remat[r.index()] = constant;
            }
        }
        block_uses[b.index()] = (block_start, use_vals.len() as u32);
        block_results[b.index()] = results;
    }
    ue_at.push(ue.len() as u32);
    let words = globals.len().div_ceil(64).max(1);
    let mut live_in = Table::of(0u64, nblocks * words);
    // Each block's predecessors among the blocks of `order`, by position
    // (flat, as above).
    let mut pred_at = Table::of(0u32, order.len() + 1);
    for &b in &order {
        ends[b.index()].each(func, |s| pred_at[pos[s.index()] as usize] += 1);
    }
    let mut acc = 0u32;
    for at in &mut pred_at {
        acc += std::mem::replace(at, acc);
    }
    let mut preds = Table::of(0u32, acc as usize);
    let mut fill = pred_at.clone();
    for (p, &b) in order.iter().enumerate() {
        ends[b.index()].each(func, |s| {
            let at = &mut fill[pos[s.index()] as usize];
            preds[*at as usize] = p as u32;
            *at += 1;
        });
    }
    let mut single_pred = Table::of(NO_BLOCK, nblocks);
    for (q, &b) in order.iter().enumerate() {
        // (The function's entry is an edge of its own.)
        let (s, e) = (pred_at[q], pred_at[q + 1]);
        if e - s != 1 || b == entry || !dfg.blocks[b.index()].params.is_empty() {
            continue;
        }
        let p = preds[s as usize];
        let from = order[p as usize];
        if (p as usize) < q && !matches!(ends[from.index()], End::Table(_)) {
            single_pred[b.index()] = from.0;
        }
    }
    // Each upward-exposed use makes its value live into its block and,
    // walking back over predecessors, into every block on a path from the
    // definition, stopping at the defining block or at one already marked:
    // work in proportion to the live ranges, in one pass.
    let mut work: Vec<u32> = Vec::new();
    for (p, &b) in order.iter().enumerate() {
        for &g in &ue[ue_at[p] as usize..ue_at[p + 1] as usize] {
            let (w, m) = (g as usize / 64, 1u64 << (g % 64));
            let db = def_block[globals[g as usize].index()];
            let at = b.index() * words + w;
            if live_in[at] & m != 0 {
                continue;
            }
            live_in[at] |= m;
            work.clear();
            work.push(p as u32);
            while let Some(q) = work.pop() {
                let q = q as usize;
                for &r in &preds[pred_at[q] as usize..pred_at[q + 1] as usize] {
                    let rb = order[r as usize];
                    if rb.0 == db {
                        continue;
                    }
                    let at = rb.index() * words + w;
                    if live_in[at] & m == 0 {
                        live_in[at] |= m;
                        work.push(r);
                    }
                }
            }
        }
    }

    Analysis {
        order,
        hot,
        single_pred,
        uses,
        gidx,
        globals,
        live_in,
        words,
        remat,
        use_vals,
        use_span,
        block_uses,
        ends,
        pos,
        pred_at,
        preds,
        block_results,
        leas,
        sigs,
    }
}

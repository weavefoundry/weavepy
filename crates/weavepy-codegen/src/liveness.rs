//! The order blocks are emitted in, which values live across blocks, and
//! where.

use crate::ir::{Block, Function, Inst, Op, Value, ValueDef};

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
    pub single_pred: Vec<u32>,
    /// Each value's uses, over the whole function.
    pub uses: Vec<u32>,
    /// Each value's index among the values that live across blocks
    /// (`u32::MAX`: it lives in one block, or is rematerialized).
    pub gidx: Vec<u32>,
    pub globals: Vec<Value>,
    /// The values live into each block, a bitset over `globals`.
    pub live_in: Vec<u64>,
    pub words: usize,
    /// Values rematerialized where they're used, rather than kept.
    pub remat: Vec<bool>,
    /// Every reachable instruction's uses (see [`each_use`]), flat, block
    /// by block in emission order: an instruction's are
    /// `use_vals[use_span[inst]]`, a block's `use_vals[block_uses[b]]`.
    pub use_vals: Vec<Value>,
    pub use_span: Vec<(u32, u32)>,
    pub block_uses: Vec<(u32, u32)>,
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

/// Every value a branch passes to its targets.
#[inline(always)]
fn branch_args(func: &Function, inst: Inst, mut f: impl FnMut(Value)) {
    match &func.dfg.insts[inst.index()].op {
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

/// Every value `inst` reads: its operands, then its branch arguments.
#[inline(always)]
pub(crate) fn each_use(func: &Function, inst: Inst, mut f: impl FnMut(Value)) {
    let d = &func.dfg.insts[inst.index()];
    for &v in func.dfg.slice(d.args) {
        f(v);
    }
    if matches!(d.op, Op::Jump(_) | Op::Brif(..) | Op::BrTable(_)) {
        branch_args(func, inst, f);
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

pub(crate) fn analyze(func: &Function) -> Analysis {
    let dfg = &func.dfg;
    let nblocks = dfg.blocks.len();
    let entry = func.layout[0];

    // Reachability, from the entry.
    let mut reach = vec![false; nblocks];
    let mut work = vec![entry];
    reach[entry.index()] = true;
    while let Some(b) = work.pop() {
        if let Some(&last) = dfg.blocks[b.index()].insts.last() {
            successors(func, last, |s| {
                if !reach[s.index()] {
                    reach[s.index()] = true;
                    work.push(s);
                }
            });
        }
    }
    // Cold: what the builder marked, and exits: blocks that return, entered
    // only by one side of one conditional branch (a guard's deopt, an error
    // path), whose code would otherwise sit between a loop's hot blocks.
    let mut edges = vec![0u32; nblocks];
    let mut by_brif = vec![0u32; nblocks];
    let mut by_jump = vec![0u32; nblocks];
    for &b in &func.layout {
        if let Some(&last) = dfg.blocks[b.index()].insts.last() {
            let brif = matches!(dfg.insts[last.index()].op, Op::Brif(..));
            let jump = matches!(dfg.insts[last.index()].op, Op::Jump(..));
            successors(func, last, |s| {
                edges[s.index()] += 1;
                by_brif[s.index()] += u32::from(brif);
                by_jump[s.index()] += u32::from(jump);
            });
        }
    }
    let cold = |b: Block| {
        let bd = &dfg.blocks[b.index()];
        b != entry
            // (A slow path that one block always goes on to is no colder than
            // that block: the branch that chose it folded away.)
            && ((bd.cold && !(edges[b.index()] == 1 && by_jump[b.index()] == 1))
                || (edges[b.index()] == 1
                    && by_brif[b.index()] == 1
                    && bd.insts.len() > 1
                    && bd
                        .insts
                        .last()
                        .is_some_and(|l| matches!(dfg.insts[l.index()].op, Op::Return))))
    };
    // And what only cold blocks branch to (a slow path's own blocks).
    let mut is_cold: Vec<bool> = (0..nblocks).map(|i| cold(Block(i as u32))).collect();
    let mut hot_preds = vec![0u32; nblocks];
    for &b in &func.layout {
        if reach[b.index()] && !is_cold[b.index()] {
            if let Some(&last) = dfg.blocks[b.index()].insts.last() {
                successors(func, last, |s| hot_preds[s.index()] += 1);
            }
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
        if let Some(&last) = dfg.blocks[b.index()].insts.last() {
            successors(func, last, |s| {
                hot_preds[s.index()] -= 1;
                if hot_preds[s.index()] == 0 && s != entry && reach[s.index()] {
                    work.push(s);
                }
            });
        }
    }
    let mut order: Vec<Block> = func
        .layout
        .iter()
        .copied()
        .filter(|&b| reach[b.index()] && !is_cold[b.index()])
        .collect();
    let hot = order.len();
    order.extend(
        func.layout
            .iter()
            .copied()
            .filter(|&b| reach[b.index()] && is_cold[b.index()]),
    );
    let mut pos = vec![NO_BLOCK; nblocks];
    for (i, b) in order.iter().enumerate() {
        pos[b.index()] = i as u32;
    }

    let mut inst_block = vec![NO_BLOCK; dfg.insts.len()];
    let mut preds = vec![0u32; nblocks];
    let mut last_pred = vec![NO_BLOCK; nblocks];
    let mut table_target = vec![false; nblocks];
    let mut uses = vec![0u32; dfg.values.len()];
    // (Each instruction's uses, once: every later walk reads them flat.)
    let mut use_span = vec![(0u32, 0u32); dfg.insts.len()];
    let mut use_vals: Vec<Value> = Vec::with_capacity(dfg.insts.len() * 2);
    let mut block_uses = vec![(0u32, 0u32); nblocks];
    for &b in &order {
        let block_start = use_vals.len() as u32;
        for &inst in &dfg.blocks[b.index()].insts {
            inst_block[inst.index()] = b.0;
            let start = use_vals.len() as u32;
            each_use(func, inst, |v| use_vals.push(v));
            use_span[inst.index()] = (start, use_vals.len() as u32);
        }
        block_uses[b.index()] = (block_start, use_vals.len() as u32);
        if let Some(&last) = dfg.blocks[b.index()].insts.last() {
            let table = matches!(dfg.insts[last.index()].op, Op::BrTable(_));
            successors(func, last, |s| {
                preds[s.index()] += 1;
                last_pred[s.index()] = b.0;
                table_target[s.index()] |= table;
            });
        }
    }
    for &v in &use_vals {
        uses[v.index()] += 1;
    }
    // The function's entry is an edge of its own.
    preds[entry.index()] += 1;
    let single_pred: Vec<u32> = (0..nblocks)
        .map(|i| {
            let p = last_pred[i];
            let ok = preds[i] == 1
                && p != NO_BLOCK
                && !table_target[i]
                && dfg.blocks[i].params.is_empty()
                && pos[p as usize] < pos[i];
            if ok {
                p
            } else {
                NO_BLOCK
            }
        })
        .collect();

    let remat: Vec<bool> = (0..dfg.values.len())
        .map(|i| is_const(func, Value(i as u32)))
        .collect();

    // The values used outside the block that defines them.
    let def_block = |v: Value| match dfg.values[v.index()].def {
        ValueDef::Result(inst, _) => inst_block[inst.index()],
        ValueDef::Param(b, _) => b.0,
        ValueDef::Var => NO_BLOCK,
    };
    // The values used outside the block that defines them, numbered in
    // order of first such use, and each block's upward-exposed uses of
    // them (flat, by block: `ue[ue_at[b]..ue_at[b + 1]]` for the block at
    // position `b` of `order`).
    let mut gidx = vec![u32::MAX; dfg.values.len()];
    let mut globals = Vec::new();
    let mut ue: Vec<u32> = Vec::new();
    let mut ue_at: Vec<u32> = Vec::with_capacity(order.len() + 1);
    for &b in &order {
        let start = ue.len();
        ue_at.push(start as u32);
        let (s, e) = block_uses[b.index()];
        for &v in &use_vals[s as usize..e as usize] {
            if !remat[v.index()] && def_block(v) != b.0 {
                let mut g = gidx[v.index()];
                if g == u32::MAX {
                    g = globals.len() as u32;
                    gidx[v.index()] = g;
                    globals.push(v);
                }
                ue.push(g);
            }
        }
        let list = &mut ue[start..];
        list.sort_unstable();
        let mut n = 0;
        for i in 0..list.len() {
            if i == 0 || list[i] != list[n - 1] {
                list[n] = list[i];
                n += 1;
            }
        }
        ue.truncate(start + n);
    }
    ue_at.push(ue.len() as u32);
    let words = globals.len().div_ceil(64).max(1);
    let mut live_in = vec![0u64; nblocks * words];
    // Each block's predecessors among the blocks of `order`, by position
    // (flat, as above).
    let mut pred_count = vec![0u32; order.len() + 1];
    for &b in &order {
        if let Some(&last) = dfg.blocks[b.index()].insts.last() {
            successors(func, last, |s| {
                let q = pos[s.index()];
                if q != NO_BLOCK {
                    pred_count[q as usize] += 1;
                }
            });
        }
    }
    let mut pred_at = Vec::with_capacity(order.len() + 1);
    let mut acc = 0u32;
    for c in &pred_count {
        pred_at.push(acc);
        acc += c;
    }
    let mut preds = vec![0u32; acc as usize];
    let mut fill = pred_at.clone();
    for (p, &b) in order.iter().enumerate() {
        if let Some(&last) = dfg.blocks[b.index()].insts.last() {
            successors(func, last, |s| {
                let q = pos[s.index()];
                if q != NO_BLOCK {
                    preds[fill[q as usize] as usize] = p as u32;
                    fill[q as usize] += 1;
                }
            });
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
            let db = def_block(globals[g as usize]);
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
    }
}

//! The loops of a function, for register allocation: which values each one
//! uses, and how many registers its own code wants at once.
//!
//! Only the hot blocks count. A loop's cold paths (a guard's exit, a poll
//! that writes the whole frame out) read nearly every value, and would make
//! each look worth a register all the way round.
//!
//! Nor does passing a value along count. A loop that can be entered from
//! more than one place has every value live through it as a parameter of its
//! header, which each back edge hands back as it came.

use crate::ir::{Block, Function, Inst, Op, Value};
use crate::liveness::Analysis;
use crate::table::Table;

/// No loop.
const NONE: u32 = u32::MAX;

/// Loops past this many aren't looked at (a very large function's, where
/// the analysis would cost more than it saves).
const MAX_LOOPS: usize = 128;

#[derive(Default)]
pub(crate) struct Loops {
    /// Each block's innermost loop, by block (empty: the function has none).
    of: Table<u32>,
    /// The loop each block heads.
    heads: Table<u32>,
    list: Vec<Loop>,
    /// The values each loop's hot blocks take from outside the block that
    /// reads them, a bitset over `Analysis::globals` a loop.
    used: Table<u64>,
    words: usize,
    /// The header parameters that only pass through their loop, by value.
    through: Table<bool>,
}

struct Loop {
    parent: u32,
    /// The blocks that jump back to the header.
    latches: Vec<Block>,
    /// The most integer and float values the loop's own blocks (those of no
    /// loop inside it) want in registers at once, not counting the values
    /// that only live through the loop.
    pressure: [u32; 2],
    /// Whether the loop's own hot blocks make a call.
    calls: bool,
}

impl Loops {
    /// Find the loops of `f`, whose first `hot` blocks of `an.order` are the
    /// hot ones.
    #[inline(never)]
    pub(crate) fn find(f: &Function, an: &Analysis, hot: usize) -> Self {
        let nb = f.dfg.blocks.len();
        let hot = &an.order[..hot];
        let pos = &an.pos;
        // The back edges, by header.
        let mut heads: Vec<(Block, Vec<Block>)> = Vec::new();
        for (i, &b) in hot.iter().enumerate() {
            an.ends[b.index()].each(f, |s| {
                if pos[s.index()] <= i as u32 {
                    match heads.iter_mut().find(|h| h.0 == s) {
                        Some(h) => h.1.push(b),
                        None => heads.push((s, vec![b])),
                    }
                }
            });
        }
        if heads.is_empty() || heads.len() > MAX_LOOPS {
            return Self::default();
        }
        // Each loop's blocks: back from its back edges to its header.
        let mut bodies: Vec<(Block, Vec<Block>, Vec<u32>)> = Vec::new();
        let mut seen = Table::of(NONE, hot.len());
        for (k, (head, latches)) in heads.into_iter().enumerate() {
            let k = k as u32;
            let h = pos[head.index()];
            seen[h as usize] = k;
            let mut body = vec![h];
            for l in &latches {
                let p = pos[l.index()];
                if seen[p as usize] != k {
                    seen[p as usize] = k;
                    body.push(p);
                }
            }
            let mut at = 1;
            while let Some(&p) = body.get(at) {
                at += 1;
                let (s, e) = (an.pred_at[p as usize], an.pred_at[p as usize + 1]);
                for &q in &an.preds[s as usize..e as usize] {
                    // (Its hot blocks.)
                    if (q as usize) < hot.len() && seen[q as usize] != k {
                        seen[q as usize] = k;
                        body.push(q);
                    }
                }
            }
            bodies.push((head, latches, body));
        }
        // Outer loops first: the last to claim a block is its innermost.
        bodies.sort_by_key(|b| std::cmp::Reverse(b.2.len()));
        let words = an.words;
        let mut out = Self {
            of: Table::of(NONE, nb),
            heads: Table::of(NONE, nb),
            list: Vec::with_capacity(bodies.len()),
            used: Table::of(0, bodies.len() * words),
            words,
            through: Table::of(false, f.dfg.values.len()),
        };
        let idle = out.pass_through(f, an, hot, &bodies);
        for (k, (head, latches, body)) in bodies.into_iter().enumerate() {
            let parent = out.of[head.index()];
            for &p in &body {
                let b = hot[p as usize];
                out.of[b.index()] = k as u32;
                let (s, e) = an.block_uses[b.index()];
                let uses = s as usize..e as usize;
                for (v, &idle) in an.use_vals[uses.clone()].iter().zip(&idle[uses]) {
                    let g = an.gidx[v.index()];
                    if g != u32::MAX && !idle {
                        out.used[k * words + g as usize / 64] |= 1 << (g % 64);
                    }
                }
            }
            out.heads[head.index()] = k as u32;
            out.list.push(Loop {
                parent,
                latches,
                pressure: [0; 2],
                calls: false,
            });
        }
        out.measure(f, an, hot, &idle);
        out
    }

    /// Find the parameters that only pass through their loops, inner loops
    /// first (`bodies` has the outer ones first), and which of
    /// `an.use_vals` do nothing but pass one along.
    #[inline(never)]
    fn pass_through(
        &mut self,
        f: &Function,
        an: &Analysis,
        hot: &[Block],
        bodies: &[(Block, Vec<Block>, Vec<u32>)],
    ) -> Table<bool> {
        let mut idle = Table::of(false, an.use_vals.len());
        // What each such parameter is, outside its loop.
        let mut was: Table<Value> = (0..f.dfg.values.len() as u32).map(Value).collect();
        let mut uses = Table::of(0u32, f.dfg.values.len());
        // The loops each hot block is in, by position: a bit each.
        const _: () = assert!(MAX_LOOPS <= u128::BITS as usize);
        let mut within = vec![0u128; hot.len()];
        for (k, (_, _, body)) in bodies.iter().enumerate() {
            for &p in body {
                within[p as usize] |= 1 << k;
            }
        }
        for (k, (head, latches, body)) in bodies.iter().enumerate().rev() {
            let params = &f.dfg.blocks[head.index()].params;
            if params.is_empty() {
                continue;
            }
            let count = |uses: &mut Table<u32>, idle: &Table<bool>, by: u32| {
                for &p in body {
                    let (s, e) = an.block_uses[hot[p as usize].index()];
                    for j in s as usize..e as usize {
                        if !idle[j] {
                            let n = &mut uses[an.use_vals[j].index()];
                            *n = n.wrapping_add(by);
                        }
                    }
                }
            };
            count(&mut uses, &idle, 1);
            let into = |b: Block| {
                let last = f.dfg.blocks[b.index()].insts.last().copied();
                edges_to(f, an, last, *head)
            };
            let back: Vec<usize> = latches.iter().flat_map(|&l| into(l)).collect();
            let mut found = Vec::new();
            for (i, &p) in params.iter().enumerate() {
                let same = back.iter().all(|at| was[an.use_vals[at + i].index()] == p);
                // (A parameter handed back as another name of it, an inner
                // loop's, isn't used there itself.)
                let own = back.iter().filter(|&at| an.use_vals[at + i] == p);
                if same && !back.is_empty() && uses[p.index()] == own.count() as u32 {
                    found.push(i);
                }
            }
            count(&mut uses, &idle, u32::MAX);
            if found.is_empty() {
                continue;
            }
            for &i in &found {
                self.through[params[i].index()] = true;
                back.iter().for_each(|at| idle[at + i] = true);
            }
            // The edges in from the loop around it. (A block with two of them
            // is listed twice in a row.)
            let h = an.pos[head.index()] as usize;
            let mut before = NONE;
            for &p in &an.preds[an.pred_at[h] as usize..an.pred_at[h + 1] as usize] {
                let Some(&b) = hot.get(p as usize) else {
                    continue;
                };
                if std::mem::replace(&mut before, p) == p || latches.contains(&b) {
                    continue;
                }
                // Whether a loop holds both `b` and this one.
                let around = within[p as usize] & within[h] & !(1 << k) != 0;
                for at in into(b) {
                    for &i in &found {
                        idle[at + i] = true;
                        if around {
                            was[params[i].index()] = was[an.use_vals[at + i].index()];
                        }
                    }
                }
            }
        }
        idle
    }

    /// Each loop's register pressure, and whether it calls.
    #[inline(never)]
    fn measure(&mut self, f: &Function, an: &Analysis, hot: &[Block], idle: &Table<bool>) {
        let float = |v: Value| usize::from(f.dfg.value_type(v).is_float());
        // Live here, by value: the block that last said so.
        let mut live = Table::of(NONE, f.dfg.values.len());
        for &b in hot {
            let k = self.of[b.index()];
            if k == NONE {
                continue;
            }
            let insts = &f.dfg.blocks[b.index()].insts;
            let mut now = [0u32; 2];
            let mut most = [0u32; 2];
            an.ends[b.index()].each(f, |s| {
                for (w, &word) in an.live_in(s).iter().enumerate() {
                    let mut bits = word & self.used[k as usize * self.words + w];
                    while bits != 0 {
                        let v = an.globals[w * 64 + bits.trailing_zeros() as usize];
                        bits &= bits - 1;
                        if std::mem::replace(&mut live[v.index()], b.0) != b.0 {
                            now[float(v)] += 1;
                        }
                    }
                }
            });
            for &inst in insts.iter().rev() {
                for &r in f.dfg.results(inst) {
                    if live[r.index()] == b.0 {
                        live[r.index()] = NONE;
                        now[float(r)] -= 1;
                    }
                }
                let (s, e) = an.use_span[inst.index()];
                let uses = s as usize..e as usize;
                for (&v, &idle) in an.use_vals[uses.clone()].iter().zip(&idle[uses]) {
                    if !idle && !an.remat[v.index()] && live[v.index()] != b.0 {
                        live[v.index()] = b.0;
                        now[float(v)] += 1;
                    }
                }
                for c in 0..2 {
                    most[c] = most[c].max(now[c]);
                }
                if matches!(
                    f.dfg.insts[inst.index()].op,
                    Op::CallIndirect(_) | Op::Call(_)
                ) {
                    self.list[k as usize].calls = true;
                }
            }
            let p = &mut self.list[k as usize].pressure;
            for c in 0..2 {
                p[c] = p[c].max(most[c]);
            }
        }
    }

    /// How many loops out from `b`'s innermost the first that uses `v`'s
    /// value (number `g` of `Analysis::globals`) is: `0`, `b`'s own loop
    /// does, or `b` is in none.
    pub(crate) fn levels_out(&self, b: Block, g: u32) -> u32 {
        if g == u32::MAX {
            return 0;
        }
        let mut k = self.of.get(b.index()).copied().unwrap_or(NONE);
        let mut out = 0;
        while k != NONE && !self.uses(k, g) {
            out += 1;
            k = self.list[k as usize].parent;
        }
        out
    }

    /// Whether `b` is a hot block of some loop.
    pub(crate) fn holds(&self, b: Block) -> bool {
        self.of.get(b.index()).is_some_and(|&k| k != NONE)
    }

    fn uses(&self, k: u32, g: u32) -> bool {
        self.used[k as usize * self.words + g as usize / 64] & (1 << (g % 64)) != 0
    }

    /// The loop `b` heads.
    pub(crate) fn headed_by(&self, b: Block) -> Option<Header<'_>> {
        let k = self.heads.get(b.index()).copied().filter(|&k| k != NONE)?;
        Some(Header { loops: self, k })
    }
}

/// Where `an.use_vals` has the arguments of each edge from the instruction
/// `last` to `t`.
fn edges_to(f: &Function, an: &Analysis, last: Option<Inst>, t: Block) -> Vec<usize> {
    let Some(last) = last else { return Vec::new() };
    let at = an.use_span[last.index()].0 as usize;
    match &f.dfg.insts[last.index()].op {
        Op::Jump(e) if e.block == t => vec![at],
        Op::Brif(x, y) => {
            let then = at + 1;
            let other = then + f.dfg.slice(x.args).len();
            let mut out = Vec::new();
            if x.block == t {
                out.push(then);
            }
            if y.block == t {
                out.push(other);
            }
            out
        }
        _ => Vec::new(),
    }
}

/// A loop, at its header.
pub(crate) struct Header<'a> {
    loops: &'a Loops,
    k: u32,
}

impl Header<'_> {
    fn it(&self) -> &Loop {
        &self.loops.list[self.k as usize]
    }

    /// Whether the loop uses the value numbered `g`.
    pub(crate) fn uses(&self, g: u32) -> bool {
        g != u32::MAX && self.loops.uses(self.k, g)
    }

    /// How many of `pool` registers the values that only live through the
    /// loop may keep.
    pub(crate) fn spare(&self, float: bool, pool: usize) -> usize {
        if self.it().calls {
            // (A call empties a register of theirs, or has them keep one
            // the loop's own values need across it.)
            return 0;
        }
        pool.saturating_sub(self.it().pressure[usize::from(float)] as usize)
    }

    /// Whether the header's parameter `p` only passes through the loop.
    pub(crate) fn passes(&self, p: Value) -> bool {
        self.loops.through[p.index()]
    }

    pub(crate) fn calls(&self) -> bool {
        self.it().calls
    }

    pub(crate) fn latches(&self) -> &[Block] {
        &self.it().latches
    }
}

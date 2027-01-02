//! Functions saved as the frame JIT and tier 2 hand them to the code
//! generator, and compiled again: a benchmark of the generator over real
//! code, which also checks that a change meant only to make it faster
//! leaves the machine code it writes as it was.
//!
//! `WPCG_SAVE_DIR=dir weavepy prog.py` writes each function compiled to
//! `dir/<n>.ir`; `WPCG_REPLAY=dir cargo test --release -p weavepy-codegen
//! replay -- --nocapture` compiles them all (`WPCG_ROUNDS` times, three by
//! default), writes each one's code to `<n>.out` where there is none, and
//! reports any function whose code differs from its `<n>.out`.

#![cfg_attr(not(test), allow(dead_code))]

use crate::ir::condcodes::{FloatCC, IntCC};
use crate::ir::{
    AbiParam, Alu, BlockCall, BlockData, CallConv, DataFlowGraph, Div, Edge, Ext, ExtFuncData, Fop,
    FuncTarget, Function, InstData, JumpTableData, Op, Overflow, Signature, StackSlotData,
    StackSlotKind, Type, ValueData, ValueDef,
};
use crate::ir::{Block, FuncRef, Inst, JumpTable, SigRef, StackSlot, Value};

const INTCC: [IntCC; 10] = [
    IntCC::Equal,
    IntCC::NotEqual,
    IntCC::SignedLessThan,
    IntCC::SignedGreaterThanOrEqual,
    IntCC::SignedGreaterThan,
    IntCC::SignedLessThanOrEqual,
    IntCC::UnsignedLessThan,
    IntCC::UnsignedGreaterThanOrEqual,
    IntCC::UnsignedGreaterThan,
    IntCC::UnsignedLessThanOrEqual,
];

const FLOATCC: [FloatCC; 14] = [
    FloatCC::Ordered,
    FloatCC::Unordered,
    FloatCC::Equal,
    FloatCC::NotEqual,
    FloatCC::OrderedNotEqual,
    FloatCC::UnorderedOrEqual,
    FloatCC::LessThan,
    FloatCC::LessThanOrEqual,
    FloatCC::GreaterThan,
    FloatCC::GreaterThanOrEqual,
    FloatCC::UnorderedOrLessThan,
    FloatCC::UnorderedOrLessThanOrEqual,
    FloatCC::UnorderedOrGreaterThan,
    FloatCC::UnorderedOrGreaterThanOrEqual,
];

const ALU: [Alu; 9] = [
    Alu::Add,
    Alu::Sub,
    Alu::Mul,
    Alu::And,
    Alu::Or,
    Alu::Xor,
    Alu::Shl,
    Alu::Ushr,
    Alu::Sshr,
];
const DIV: [Div; 4] = [Div::Udiv, Div::Urem, Div::Sdiv, Div::Srem];
const FOP: [Fop; 4] = [Fop::Add, Fop::Sub, Fop::Mul, Fop::Div];
const OVERFLOW: [Overflow; 3] = [Overflow::Add, Overflow::Sub, Overflow::Mul];
const EXT: [Ext; 3] = [Ext::None, Ext::Zero, Ext::Sign];
const CONV: [CallConv; 4] = [
    CallConv::SystemV,
    CallConv::WindowsFastcall,
    CallConv::AppleAarch64,
    CallConv::Aapcs64,
];

fn index_of<T: PartialEq>(all: &[T], x: &T) -> u8 {
    all.iter().position(|y| y == x).unwrap_or(0) as u8
}

#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn len(&mut self, n: usize) {
        self.u32(n as u32);
    }
    fn vals(&mut self, vs: &[Value]) {
        self.len(vs.len());
        for v in vs {
            self.u32(v.0);
        }
    }
    fn sig(&mut self, s: &Signature) {
        self.len(s.params.len());
        for p in &s.params {
            self.u8(p.value_type.0);
        }
        self.len(s.returns.len());
        for p in &s.returns {
            self.u8(p.value_type.0);
        }
        self.u8(index_of(&CONV, &s.call_conv));
    }
    fn call(&mut self, c: &BlockCall) {
        self.u32(c.block.0);
        self.vals(&c.args);
    }
    fn edge(&mut self, e: Edge) {
        self.u32(e.block.0);
        self.u32(e.args.0);
        self.u32(e.args.1);
    }
    fn op(&mut self, op: &Op) {
        match *op {
            Op::Iconst(c) => {
                self.u8(0);
                self.u64(c as u64);
            }
            Op::Fconst(c) => {
                self.u8(1);
                self.u64(c);
            }
            Op::Load { bytes, ext, off } => {
                self.u8(2);
                self.u8(bytes);
                self.u8(index_of(&EXT, &ext));
                self.u32(off as u32);
            }
            Op::Store { bytes, off } => {
                self.u8(3);
                self.u8(bytes);
                self.u32(off as u32);
            }
            Op::Icmp(cc) => {
                self.u8(4);
                self.u8(index_of(&INTCC, &cc));
            }
            Op::IcmpImm(cc, c) => {
                self.u8(5);
                self.u8(index_of(&INTCC, &cc));
                self.u64(c as u64);
            }
            Op::Fcmp(cc) => {
                self.u8(6);
                self.u8(index_of(&FLOATCC, &cc));
            }
            Op::Alu(a) => {
                self.u8(7);
                self.u8(index_of(&ALU, &a));
            }
            Op::AluImm(a, c) => {
                self.u8(8);
                self.u8(index_of(&ALU, &a));
                self.u64(c as u64);
            }
            Op::Div(d) => {
                self.u8(9);
                self.u8(index_of(&DIV, &d));
            }
            Op::Bnot => self.u8(10),
            Op::Ineg => self.u8(11),
            Op::Smulhi => self.u8(12),
            Op::Select => self.u8(13),
            Op::Ireduce => self.u8(14),
            Op::Uextend => self.u8(15),
            Op::Sextend => self.u8(16),
            Op::Overflow(o) => {
                self.u8(17);
                self.u8(index_of(&OVERFLOW, &o));
            }
            Op::Bitcast => self.u8(18),
            Op::Fop(f) => {
                self.u8(19);
                self.u8(index_of(&FOP, &f));
            }
            Op::Fneg => self.u8(20),
            Op::Fabs => self.u8(21),
            Op::Sqrt => self.u8(22),
            Op::FcvtFromSint => self.u8(23),
            Op::FcvtToSint => self.u8(31),
            Op::CallIndirect(s) => {
                self.u8(24);
                self.u32(s.0);
            }
            Op::Call(f) => {
                self.u8(25);
                self.u32(f.0);
            }
            Op::StackAddr(s, off) => {
                self.u8(26);
                self.u32(s.0);
                self.u32(off as u32);
            }
            Op::Jump(e) => {
                self.u8(27);
                self.edge(e);
            }
            Op::Brif(t, e) => {
                self.u8(28);
                self.edge(t);
                self.edge(e);
            }
            Op::BrTable(t) => {
                self.u8(29);
                self.u32(t.0);
            }
            Op::Return => self.u8(30),
        }
    }
}

/// `f` as [`load`] reads it.
pub(crate) fn save(f: &Function) -> Vec<u8> {
    let mut w = W::default();
    w.0.extend_from_slice(b"WPIR1");
    w.sig(&f.signature);
    let d = &f.dfg;
    w.len(d.values.len());
    for v in &d.values {
        w.u8(v.ty.0);
        match v.def {
            ValueDef::Result(i, j) => {
                w.u8(0);
                w.u32(i.0);
                w.u32(j);
            }
            ValueDef::Param(b, j) => {
                w.u8(1);
                w.u32(b.0);
                w.u32(j);
            }
            ValueDef::Var => w.u8(2),
        }
    }
    w.len(d.insts.len());
    for i in &d.insts {
        w.op(&i.op);
        w.u32(i.args.0);
        w.u32(i.args.1);
        w.u32(i.results.0);
        w.u32(i.results.1);
        w.u8(i.ty.0);
    }
    w.len(d.blocks.len());
    for b in &d.blocks {
        w.vals(&b.params);
        w.len(b.insts.len());
        for i in &b.insts {
            w.u32(i.0);
        }
        w.u8(u8::from(b.cold) | (u8::from(b.inserted) << 1));
    }
    w.len(d.sigs.len());
    for s in &d.sigs {
        w.sig(s);
    }
    w.len(d.tables.len());
    for t in &d.tables {
        w.call(&t.default);
        w.len(t.table.len());
        for c in &t.table {
            w.call(c);
        }
    }
    w.vals(&d.pool);
    w.len(d.stack_slots.len());
    for s in &d.stack_slots {
        w.u32(s.size);
        w.u8(s.align_shift);
    }
    w.len(d.funcs.len());
    for e in &d.funcs {
        match e.target {
            FuncTarget::Addr(a) => {
                w.u8(0);
                w.u64(a as u64);
            }
            FuncTarget::SelfFn => w.u8(1),
        }
        w.u32(e.sig.0);
    }
    w.len(f.layout.len());
    for b in &f.layout {
        w.u32(b.0);
    }
    w.0
}

struct R<'a>(&'a [u8]);

impl R<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn len(&mut self) -> Option<usize> {
        Some(self.u32()? as usize)
    }
    fn vals(&mut self) -> Option<Vec<Value>> {
        let n = self.len()?;
        (0..n).map(|_| Some(Value(self.u32()?))).collect()
    }
    fn pick<T: Copy>(&mut self, all: &[T]) -> Option<T> {
        all.get(self.u8()? as usize).copied()
    }
    fn sig(&mut self) -> Option<Signature> {
        let np = self.len()?;
        let params = (0..np)
            .map(|_| Some(AbiParam::new(Type(self.u8()?))))
            .collect::<Option<_>>()?;
        let nr = self.len()?;
        let returns = (0..nr)
            .map(|_| Some(AbiParam::new(Type(self.u8()?))))
            .collect::<Option<_>>()?;
        Some(Signature {
            params,
            returns,
            call_conv: self.pick(&CONV)?,
        })
    }
    fn call(&mut self) -> Option<BlockCall> {
        Some(BlockCall {
            block: Block(self.u32()?),
            args: self.vals()?,
        })
    }
    fn edge(&mut self) -> Option<Edge> {
        Some(Edge {
            block: Block(self.u32()?),
            args: (self.u32()?, self.u32()?),
        })
    }
    fn op(&mut self) -> Option<Op> {
        Some(match self.u8()? {
            0 => Op::Iconst(self.u64()? as i64),
            1 => Op::Fconst(self.u64()?),
            2 => Op::Load {
                bytes: self.u8()?,
                ext: self.pick(&EXT)?,
                off: self.u32()? as i32,
            },
            3 => Op::Store {
                bytes: self.u8()?,
                off: self.u32()? as i32,
            },
            4 => Op::Icmp(self.pick(&INTCC)?),
            5 => Op::IcmpImm(self.pick(&INTCC)?, self.u64()? as i64),
            6 => Op::Fcmp(self.pick(&FLOATCC)?),
            7 => Op::Alu(self.pick(&ALU)?),
            8 => Op::AluImm(self.pick(&ALU)?, self.u64()? as i64),
            9 => Op::Div(self.pick(&DIV)?),
            10 => Op::Bnot,
            11 => Op::Ineg,
            12 => Op::Smulhi,
            13 => Op::Select,
            14 => Op::Ireduce,
            15 => Op::Uextend,
            16 => Op::Sextend,
            17 => Op::Overflow(self.pick(&OVERFLOW)?),
            18 => Op::Bitcast,
            19 => Op::Fop(self.pick(&FOP)?),
            20 => Op::Fneg,
            21 => Op::Fabs,
            22 => Op::Sqrt,
            23 => Op::FcvtFromSint,
            24 => Op::CallIndirect(SigRef(self.u32()?)),
            25 => Op::Call(FuncRef(self.u32()?)),
            26 => Op::StackAddr(StackSlot(self.u32()?), self.u32()? as i32),
            27 => Op::Jump(self.edge()?),
            28 => Op::Brif(self.edge()?, self.edge()?),
            29 => Op::BrTable(JumpTable(self.u32()?)),
            30 => Op::Return,
            31 => Op::FcvtToSint,
            _ => return None,
        })
    }
}

/// The function [`save`] wrote to `bytes`.
pub(crate) fn load(bytes: &[u8]) -> Option<Function> {
    let mut r = R(bytes.strip_prefix(b"WPIR1")?);
    let signature = r.sig()?;
    let mut d = DataFlowGraph::default();
    for _ in 0..r.len()? {
        let ty = Type(r.u8()?);
        let def = match r.u8()? {
            0 => ValueDef::Result(Inst(r.u32()?), r.u32()?),
            1 => ValueDef::Param(Block(r.u32()?), r.u32()?),
            _ => ValueDef::Var,
        };
        d.values.push(ValueData { ty, def });
    }
    for _ in 0..r.len()? {
        let op = r.op()?;
        let args = (r.u32()?, r.u32()?);
        let results = (r.u32()?, r.u32()?);
        let ty = Type(r.u8()?);
        d.insts.push(InstData {
            op,
            args,
            results,
            ty,
        });
    }
    for _ in 0..r.len()? {
        let params = r.vals()?;
        let n = r.len()?;
        let insts = (0..n)
            .map(|_| Some(Inst(r.u32()?)))
            .collect::<Option<_>>()?;
        let flags = r.u8()?;
        d.blocks.push(BlockData {
            params: params.into(),
            insts,
            cold: flags & 1 != 0,
            inserted: flags & 2 != 0,
        });
    }
    for _ in 0..r.len()? {
        d.sigs.push(r.sig()?);
    }
    for _ in 0..r.len()? {
        let default = r.call()?;
        let n = r.len()?;
        let table = (0..n).map(|_| r.call()).collect::<Option<_>>()?;
        d.tables.push(JumpTableData { default, table });
    }
    d.pool = r.vals()?.into();
    for _ in 0..r.len()? {
        let size = r.u32()?;
        let align_shift = r.u8()?;
        d.stack_slots.push(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            size,
            align_shift,
        ));
    }
    for _ in 0..r.len()? {
        let target = match r.u8()? {
            0 => FuncTarget::Addr(r.u64()? as usize),
            _ => FuncTarget::SelfFn,
        };
        d.funcs.push(ExtFuncData {
            target,
            sig: SigRef(r.u32()?),
        });
    }
    let n = r.len()?;
    let layout = (0..n)
        .map(|_| Some(Block(r.u32()?)))
        .collect::<Option<_>>()?;
    Some(Function {
        signature,
        dfg: d,
        layout,
        vars: None,
    })
}

/// Save `f` to `$WPCG_SAVE_DIR/<n>.ir`, when set.
pub(crate) fn save_if_asked(f: &Function) {
    static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if let Some(dir) = DIR.get_or_init(|| std::env::var_os("WPCG_SAVE_DIR").map(Into::into)) {
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = std::fs::write(dir.join(format!("{}-{n}.ir", std::process::id())), save(f));
    }
}

#[cfg(test)]
mod tests {
    /// See the module's documentation.
    #[test]
    fn replay() {
        let Some(dir) = std::env::var_os("WPCG_REPLAY") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let mut paths: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "ir"))
            .collect();
        paths.sort();
        let funcs: Vec<(std::path::PathBuf, super::Function)> = paths
            .into_iter()
            .map(|p| {
                let f = super::load(&std::fs::read(&p).unwrap()).expect("a saved function");
                (p, f)
            })
            .collect();
        let insts: usize = funcs.iter().map(|(_, f)| f.dfg.num_insts()).sum();
        if std::env::var_os("WPCG_HIST").is_some() {
            let mut h = std::collections::BTreeMap::<String, usize>::new();
            let (mut blocks, mut cold, mut in_layout, mut cold_insts) = (0, 0, 0, 0);
            for (_, f) in &funcs {
                for &b in &f.layout {
                    let bd = &f.dfg.blocks[b.index()];
                    blocks += 1;
                    in_layout += bd.insts.len();
                    if bd.cold {
                        cold += 1;
                        cold_insts += bd.insts.len();
                    }
                    for &i in &bd.insts {
                        let d = &f.dfg.insts[i.index()];
                        let k = match &d.op {
                            super::Op::Load { bytes, .. } => format!("Load{bytes}"),
                            super::Op::Store { bytes, .. } => format!("Store{bytes}"),
                            super::Op::AluImm(a, c) if (*c == 1 || *c == -1) => {
                                format!("AluImm{a:?}{c}")
                            }
                            super::Op::AluImm(a, _) => format!("AluImm{a:?}"),
                            super::Op::Alu(a) => format!("Alu{a:?}"),
                            super::Op::IcmpImm(cc, _) => format!("IcmpImm{cc:?}"),
                            o => format!("{o:?}")
                                .split(['(', ' ', '{'])
                                .next()
                                .unwrap_or("")
                                .to_string(),
                        };
                        *h.entry(k).or_default() += 1;
                    }
                }
            }
            let mut v: Vec<_> = h.into_iter().collect();
            v.sort_by_key(|e| std::cmp::Reverse(e.1));
            eprintln!("layout insts {in_layout} blocks {blocks} cold blocks {cold} cold insts {cold_insts}");
            let (mut live, mut globals, mut words, mut lblocks) = (0u64, 0usize, 0usize, 0usize);
            let mut hist = [0usize; 8];
            for (_, f) in &funcs {
                let an = crate::liveness::analyze(f);
                globals += an.globals.len();
                words += an.words * an.order.len();
                for &b in &an.order {
                    let n: u32 = an.live_in(b).iter().map(|w| w.count_ones()).sum();
                    live += u64::from(n);
                    lblocks += 1;
                    hist[(n as usize).min(127).next_power_of_two().trailing_zeros() as usize] += 1;
                }
            }
            let (mut mergeable, mut jumps, mut next_in_layout) = (0usize, 0usize, 0usize);
            for (_, f) in &funcs {
                let mut preds = vec![0u32; f.dfg.blocks.len()];
                for &b in &f.layout {
                    if let Some(&l) = f.dfg.blocks[b.index()].insts.last() {
                        crate::liveness::successors(f, l, |s| preds[s.index()] += 1);
                    }
                }
                for (i, &b) in f.layout.iter().enumerate() {
                    if let Some(&l) = f.dfg.blocks[b.index()].insts.last() {
                        if let super::Op::Jump(e) = &f.dfg.insts[l.index()].op {
                            jumps += 1;
                            if preds[e.block.index()] == 1 && e.block != f.layout[0] {
                                mergeable += 1;
                                if f.layout.get(i + 1) == Some(&e.block) {
                                    next_in_layout += 1;
                                }
                            }
                        }
                    }
                }
            }
            eprintln!("jumps {jumps}, to a block with one predecessor {mergeable}, of those next in layout {next_in_layout}");
            eprintln!("live-in per block {:.1}, globals {globals}, bitset words walked per block {:.1}, by log2 {hist:?}", live as f64 / lblocks as f64, words as f64 / lblocks as f64);
            for (k, n) in v.iter().take(30) {
                eprintln!("{n:8} {:5.1}% {k}", 100.0 * *n as f64 / in_layout as f64);
            }
        }
        let mut differ = 0;
        let (mut size_old, mut size_new) = (0usize, 0usize);
        for (p, f) in &funcs {
            assert_eq!(
                super::save(f),
                std::fs::read(p).unwrap(),
                "{p:?} round trip"
            );
            let code = crate::compile(&mut f.clone());
            let bytes = match &code {
                Ok(c) => {
                    let mut b = c.bytes.clone();
                    for &(off, target) in &c.relocs {
                        b.extend_from_slice(&off.to_le_bytes());
                        b.extend_from_slice(&target.to_le_bytes());
                    }
                    b
                }
                Err(e) => format!("{e}").into_bytes(),
            };
            let out = p.with_extension("out");
            match std::fs::read(&out) {
                Ok(old) if old != bytes => {
                    differ += 1;
                    size_old += old.len();
                    size_new += bytes.len();
                    eprintln!("{} differs", p.display());
                }
                Ok(_) => {}
                Err(_) => std::fs::write(&out, &bytes).unwrap(),
            }
        }
        if differ > 0 {
            eprintln!("differing functions' bytes {size_old} before, {size_new} now");
        }
        if std::env::var_os("WPCG_PERFN").is_some() {
            for (p, f) in &funcs {
                let mut best = u128::MAX;
                for _ in 0..7 {
                    let mut g = f.clone();
                    let t = std::time::Instant::now();
                    let _ = crate::compile(&mut g);
                    best = best.min(t.elapsed().as_nanos());
                }
                let nb = f.layout.len();
                let ni: usize = f
                    .layout
                    .iter()
                    .map(|b| f.dfg.blocks[b.index()].insts.len())
                    .sum();
                eprintln!(
                    "PERFN {} {ni} {nb} {} {best}",
                    p.display(),
                    f.dfg.values.len()
                );
            }
        }
        let rounds: usize = std::env::var("WPCG_ROUNDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3);
        for round in 0..rounds {
            let mut copies: Vec<super::Function> = funcs.iter().map(|(_, f)| f.clone()).collect();
            for f in &mut copies {
                // (The room the builder's tables have: a copy has none.)
                let n = f.dfg.values.len();
                f.dfg.values.reserve_exact(n / 4);
                let n = f.dfg.insts.len();
                f.dfg.insts.reserve_exact(n / 4);
                let n = f.dfg.pool.len();
                f.dfg.pool.reserve_exact(n / 4);
                let n = f.dfg.blocks.len();
                f.dfg.blocks.reserve_exact(n / 4);
            }
            let t = std::time::Instant::now();
            for f in &mut copies {
                let _ = crate::compile(f);
            }
            let e = t.elapsed();
            eprintln!(
                "round {round}: {} functions, {insts} insts in {e:?}: {:.0} ns/inst",
                funcs.len(),
                e.as_nanos() as f64 / insts as f64
            );
        }
        assert_eq!(differ, 0, "functions whose code changed");
    }
}

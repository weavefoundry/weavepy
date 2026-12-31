//! Building a [`Function`], with Cranelift's `FunctionBuilder` names.

use crate::fxhash::{FxHashMap as HashMap, FxHashSet as HashSet};

use crate::ir::{
    condcodes::{FloatCC, IntCC},
    types, Alu, Block, BlockArg, BlockData, Div, Edge, Ext, ExtFuncData, Fop, FuncRef, Function,
    Inst, InstData, JumpTable, JumpTableData, MemFlags, Op, Overflow, SigRef, Signature, StackSlot,
    StackSlotData, Type, Value, ValueDef, Variable,
};

/// The entries of [`FunctionBuilder`]'s `recent`.
const RECENT: usize = 64;

/// Builds a function's blocks and instructions.
#[derive(Debug)]
pub struct FunctionBuilder<'a> {
    pub func: &'a mut Function,
    cur: Option<Block>,
    /// Variables: their types, the definitions of each by block, and
    /// the reads made before a definition in their block (resolved when
    /// the blocks are sealed).
    var_types: Vec<Type>,
    defs: Vec<crate::ssa::Defs>,
    reads: Vec<(Value, Block, Variable)>,
    /// Whether definitions in the current block may stand anywhere in a
    /// variable's list: the block was left and taken up again, or got one
    /// while another was current. Only the last can be the block's
    /// otherwise.
    scattered: bool,
    /// The blocks that got a definition while another was current.
    defined_early: HashSet<Block>,
    /// The integer constants made so far, by type and value: one
    /// definition serves every use (code generation rematerializes a
    /// constant where it's used, whatever block defines it).
    consts: HashMap<(Type, i64), Value>,
    /// The last constant that each value's low bits led to, looked at
    /// before `consts`: most are the same few tags and offsets.
    recent: [(Type, i64, Value); RECENT],
    /// How many call instructions have been built (see
    /// [`Self::calls_emitted`]).
    calls: u32,
}

impl<'a> FunctionBuilder<'a> {
    pub fn new(func: &'a mut Function) -> Self {
        FunctionBuilder {
            func,
            cur: None,
            var_types: Vec::new(),
            defs: Vec::new(),
            reads: Vec::new(),
            scattered: false,
            defined_early: HashSet::default(),
            consts: HashMap::default(),
            // (A type that no integer constant has.)
            recent: [(types::F64, 0, Value(0)); RECENT],
            calls: 0,
        }
    }

    pub fn declare_var(&mut self, ty: Type) -> Variable {
        self.var_types.push(ty);
        self.defs.push(Vec::new());
        Variable(self.var_types.len() as u32 - 1)
    }

    pub fn def_var(&mut self, var: Variable, v: Value) {
        let b = self.cur.expect("a definition outside a block");
        self.def_var_in(b, var, v);
    }

    /// [`Self::def_var`] at the end of `b`, which `var` was declared after.
    pub fn def_var_in(&mut self, b: Block, var: Variable, v: Value) {
        if self.cur != Some(b) {
            self.scattered = true;
            self.defined_early.insert(b);
        }
        let defs = &mut self.defs[var.index()];
        match defs.last_mut() {
            Some(last) if last.0 == b => last.1 = v,
            _ => defs.push((b, v)),
        }
    }

    pub fn use_var(&mut self, var: Variable) -> Value {
        let b = self.cur.expect("a read outside a block");
        let defs = &self.defs[var.index()];
        let near = if self.scattered { defs.len() } else { 1 };
        if let Some(&(_, v)) = defs.iter().rev().take(near).find(|d| d.0 == b) {
            return v;
        }
        let ty = self.var_types[var.index()];
        let v = self.func.dfg.make_value(ty, ValueDef::Var);
        self.defs[var.index()].push((b, v));
        self.reads.push((v, b, var));
        v
    }

    pub fn create_sized_stack_slot(&mut self, data: StackSlotData) -> StackSlot {
        self.func.dfg.stack_slots.push(data);
        StackSlot(self.func.dfg.stack_slots.len() as u32 - 1)
    }

    pub fn import_function(&mut self, data: ExtFuncData) -> FuncRef {
        self.func.dfg.funcs.push(data);
        FuncRef(self.func.dfg.funcs.len() as u32 - 1)
    }

    /// The number of call instructions built so far: a front end that
    /// keeps facts only until the next call compares two readings.
    pub fn calls_emitted(&self) -> u32 {
        self.calls
    }

    pub fn create_block(&mut self) -> Block {
        let b = Block(self.func.dfg.blocks.len() as u32);
        self.func.dfg.blocks.push(BlockData::default());
        b
    }

    pub fn switch_to_block(&mut self, block: Block) {
        let data = &mut self.func.dfg.blocks[block.index()];
        self.scattered = data.inserted
            || (!self.defined_early.is_empty() && self.defined_early.contains(&block));
        if !data.inserted {
            data.inserted = true;
            self.func.layout.push(block);
        }
        self.cur = Some(block);
    }

    pub fn current_block(&self) -> Option<Block> {
        self.cur
    }

    pub fn set_cold_block(&mut self, block: Block) {
        self.func.dfg.blocks[block.index()].cold = true;
    }

    pub fn append_block_param(&mut self, block: Block, ty: Type) -> Value {
        let n = self.func.dfg.blocks[block.index()].params.len() as u32;
        let v = self.func.dfg.make_value(ty, ValueDef::Param(block, n));
        self.func.dfg.blocks[block.index()].params.push(v);
        v
    }

    pub fn append_block_params_for_function_params(&mut self, block: Block) {
        let tys: Vec<Type> = self
            .func
            .signature
            .params
            .iter()
            .map(|p| p.value_type)
            .collect();
        for ty in tys {
            self.append_block_param(block, ty);
        }
    }

    pub fn block_params(&self, block: Block) -> &[Value] {
        &self.func.dfg.blocks[block.index()].params
    }

    pub fn seal_block(&mut self, _block: Block) {}

    /// Resolve the variables' reads: every block's blocks are final.
    pub fn seal_all_blocks(&mut self) {
        if self.reads.is_empty() {
            return;
        }
        crate::ssa::resolve(self.func, &self.var_types, &self.defs, &self.reads);
        self.reads.clear();
    }

    pub fn finalize(mut self) {
        self.seal_all_blocks();
    }

    /// [`Self::finalize`], but the reads of variables are resolved only as
    /// the function's code is generated (see
    /// [`Function::resolve_variables`]), which may be on another thread: a
    /// third of what building a function costs.
    pub fn finish_later(self) {
        if !self.reads.is_empty() {
            self.func.vars = Some(Box::new(crate::ir::Variables {
                types: self.var_types,
                defs: self.defs,
                reads: self.reads,
            }));
        }
    }

    pub fn import_signature(&mut self, sig: Signature) -> SigRef {
        if let Some(i) = self.func.dfg.sigs.iter().position(|s| *s == sig) {
            return SigRef(i as u32);
        }
        self.func.dfg.sigs.push(sig);
        SigRef(self.func.dfg.sigs.len() as u32 - 1)
    }

    pub fn create_jump_table(&mut self, data: JumpTableData) -> JumpTable {
        self.func.dfg.tables.push(data);
        JumpTable(self.func.dfg.tables.len() as u32 - 1)
    }

    pub fn inst_results(&self, inst: Inst) -> &[Value] {
        self.func.dfg.results(inst)
    }

    pub fn ins<'s>(&'s mut self) -> FuncInstBuilder<'s, 'a> {
        FuncInstBuilder { b: self }
    }

    fn push(&mut self, op: Op, args: &[Value], results: &[Type]) -> Inst {
        let block = self.cur.expect("an instruction outside a block");
        let dfg = &mut self.func.dfg;
        let inst = Inst(dfg.insts.len() as u32);
        let args = dfg.intern(args);
        let start = dfg.pool.len() as u32;
        for (i, &ty) in results.iter().enumerate() {
            let v = dfg.make_value(ty, ValueDef::Result(inst, i as u32));
            dfg.pool.push(v);
        }
        dfg.insts.push(InstData {
            op,
            args,
            results: (start, dfg.pool.len() as u32),
            ty: results.first().copied().unwrap_or(types::I64),
        });
        let insts = &mut dfg.blocks[block.index()].insts;
        insts.push(inst);
        inst
    }

    /// [`Self::push`] for an instruction with at most one result, the
    /// form nearly every one takes: in line at each of the methods below,
    /// so a fixed argument count copies without a loop or a call, and
    /// the result comes back without a lookup. (The tables come out as
    /// [`Self::push`] leaves them.)
    #[inline(always)]
    fn push_one(&mut self, op: Op, args: &[Value], ty: Option<Type>) -> (Inst, Value) {
        let block = self.cur.expect("an instruction outside a block");
        let dfg = &mut self.func.dfg;
        let inst = Inst(dfg.insts.len() as u32);
        let start = dfg.pool.len() as u32;
        dfg.pool.reserve(args.len() + 1);
        for &a in args {
            dfg.pool.push(a);
        }
        let end = start + args.len() as u32;
        let (v, results) = match ty {
            Some(ty) => {
                let v = Value(dfg.values.len() as u32);
                dfg.values.push(crate::ir::ValueData {
                    ty,
                    def: ValueDef::Result(inst, 0),
                });
                dfg.pool.push(v);
                (v, (end, end + 1))
            }
            None => (Value(u32::MAX), (end, end)),
        };
        dfg.insts.push(InstData {
            op,
            args: (start, end),
            results,
            ty: ty.unwrap_or(types::I64),
        });
        let insts = &mut dfg.blocks[block.index()].insts;
        insts.push(inst);
        (inst, v)
    }

    #[inline(always)]
    fn push1(&mut self, op: Op, args: &[Value], ty: Type) -> Value {
        self.push_one(op, args, Some(ty)).1
    }

    #[inline(always)]
    fn push0(&mut self, op: Op, args: &[Value]) -> Inst {
        self.push_one(op, args, None).0
    }

    fn edge(&mut self, block: Block, args: &[BlockArg]) -> Edge {
        let start = self.func.dfg.pool.len() as u32;
        self.func.dfg.pool.extend(args.iter().map(|a| a.0));
        Edge {
            block,
            args: (start, self.func.dfg.pool.len() as u32),
        }
    }

    fn ty(&self, v: Value) -> Type {
        self.func.dfg.value_type(v)
    }
}

/// An immediate in a type's own width, sign-extended (the form every
/// consumer of it expects).
pub(crate) fn canon_imm(ty: Type, imm: i64) -> i64 {
    match ty.bits() {
        8 => i64::from(imm as i8),
        16 => i64::from(imm as i16),
        32 => i64::from(imm as i32),
        _ => imm,
    }
}

/// Inserts instructions at the end of the current block.
#[derive(Debug)]
pub struct FuncInstBuilder<'s, 'a> {
    b: &'s mut FunctionBuilder<'a>,
}

macro_rules! binary {
    ($($name:ident => $op:expr),* $(,)?) => {
        $(pub fn $name(self, x: Value, y: Value) -> Value {
            let ty = self.b.ty(x);
            self.b.push1($op, &[x, y], ty)
        })*
    };
}

macro_rules! binary_imm {
    ($($name:ident => $alu:expr),* $(,)?) => {
        $(pub fn $name(self, x: Value, imm: i64) -> Value {
            let ty = self.b.ty(x);
            let imm = canon_imm(ty, imm);
            self.b.push1(Op::AluImm($alu, imm), &[x], ty)
        })*
    };
}

macro_rules! load_ext {
    ($($name:ident => ($bytes:expr, $ext:expr)),* $(,)?) => {
        $(pub fn $name(self, ty: Type, _flags: MemFlags, p: Value, off: impl Into<i32>) -> Value {
            self.b.push1(Op::Load { bytes: $bytes, ext: $ext, off: off.into() }, &[p], ty)
        })*
    };
}

macro_rules! store_narrow {
    ($($name:ident => $bytes:expr),* $(,)?) => {
        $(pub fn $name(self, _flags: MemFlags, x: Value, p: Value, off: impl Into<i32>) -> Inst {
            self.b.push0(Op::Store { bytes: $bytes, off: off.into() }, &[x, p])
        })*
    };
}

impl FuncInstBuilder<'_, '_> {
    pub fn iconst(self, ty: Type, imm: i64) -> Value {
        let imm = canon_imm(ty, imm);
        // (Offsets are multiples of eight, addresses of sixteen.)
        let at = (imm ^ (imm >> 4)) as usize % RECENT;
        let (t, i, v) = self.b.recent[at];
        if t == ty && i == imm {
            return v;
        }
        let v = match self.b.consts.get(&(ty, imm)) {
            Some(&v) => v,
            None => {
                let v = self.b.push1(Op::Iconst(imm), &[], ty);
                self.b.consts.insert((ty, imm), v);
                v
            }
        };
        self.b.recent[at] = (ty, imm, v);
        v
    }

    pub fn f64const(self, x: f64) -> Value {
        self.b.push1(Op::Fconst(x.to_bits()), &[], types::F64)
    }

    pub fn load(self, ty: Type, _flags: MemFlags, p: Value, off: impl Into<i32>) -> Value {
        self.b.push1(
            Op::Load {
                bytes: ty.bytes() as u8,
                ext: Ext::None,
                off: off.into(),
            },
            &[p],
            ty,
        )
    }

    load_ext! {
        uload8 => (1, Ext::Zero),
        sload8 => (1, Ext::Sign),
        uload16 => (2, Ext::Zero),
        sload16 => (2, Ext::Sign),
    }

    pub fn uload32(self, _flags: MemFlags, p: Value, off: impl Into<i32>) -> Value {
        self.b.push1(
            Op::Load {
                bytes: 4,
                ext: Ext::Zero,
                off: off.into(),
            },
            &[p],
            types::I64,
        )
    }

    pub fn sload32(self, _flags: MemFlags, p: Value, off: impl Into<i32>) -> Value {
        self.b.push1(
            Op::Load {
                bytes: 4,
                ext: Ext::Sign,
                off: off.into(),
            },
            &[p],
            types::I64,
        )
    }

    pub fn store(self, _flags: MemFlags, x: Value, p: Value, off: impl Into<i32>) -> Inst {
        let bytes = self.b.ty(x).bytes() as u8;
        self.b.push0(
            Op::Store {
                bytes,
                off: off.into(),
            },
            &[x, p],
        )
    }

    store_narrow! {
        istore8 => 1,
        istore16 => 2,
        istore32 => 4,
    }

    pub fn icmp(self, cc: IntCC, x: Value, y: Value) -> Value {
        self.b.push1(Op::Icmp(cc), &[x, y], types::I8)
    }

    pub fn icmp_imm(self, cc: IntCC, x: Value, imm: i64) -> Value {
        let imm = canon_imm(self.b.ty(x), imm);
        self.b.push1(Op::IcmpImm(cc, imm), &[x], types::I8)
    }

    pub fn fcmp(self, cc: FloatCC, x: Value, y: Value) -> Value {
        self.b.push1(Op::Fcmp(cc), &[x, y], types::I8)
    }

    binary! {
        iadd => Op::Alu(Alu::Add),
        isub => Op::Alu(Alu::Sub),
        imul => Op::Alu(Alu::Mul),
        band => Op::Alu(Alu::And),
        bor => Op::Alu(Alu::Or),
        bxor => Op::Alu(Alu::Xor),
        ishl => Op::Alu(Alu::Shl),
        ushr => Op::Alu(Alu::Ushr),
        sshr => Op::Alu(Alu::Sshr),
        udiv => Op::Div(Div::Udiv),
        urem => Op::Div(Div::Urem),
        sdiv => Op::Div(Div::Sdiv),
        srem => Op::Div(Div::Srem),
        smulhi => Op::Smulhi,
        fadd => Op::Fop(Fop::Add),
        fsub => Op::Fop(Fop::Sub),
        fmul => Op::Fop(Fop::Mul),
        fdiv => Op::Fop(Fop::Div),
    }

    binary_imm! {
        iadd_imm => Alu::Add,
        imul_imm => Alu::Mul,
        band_imm => Alu::And,
        bor_imm => Alu::Or,
        bxor_imm => Alu::Xor,
        ishl_imm => Alu::Shl,
        ushr_imm => Alu::Ushr,
        sshr_imm => Alu::Sshr,
    }

    pub fn isub_imm(self, x: Value, imm: i64) -> Value {
        self.iadd_imm(x, imm.wrapping_neg())
    }

    pub fn bnot(self, x: Value) -> Value {
        let ty = self.b.ty(x);
        self.b.push1(Op::Bnot, &[x], ty)
    }

    pub fn ineg(self, x: Value) -> Value {
        let ty = self.b.ty(x);
        self.b.push1(Op::Ineg, &[x], ty)
    }

    pub fn fneg(self, x: Value) -> Value {
        let ty = self.b.ty(x);
        self.b.push1(Op::Fneg, &[x], ty)
    }

    pub fn fabs(self, x: Value) -> Value {
        let ty = self.b.ty(x);
        self.b.push1(Op::Fabs, &[x], ty)
    }

    pub fn sqrt(self, x: Value) -> Value {
        let ty = self.b.ty(x);
        self.b.push1(Op::Sqrt, &[x], ty)
    }

    pub fn select(self, c: Value, x: Value, y: Value) -> Value {
        let ty = self.b.ty(x);
        self.b.push1(Op::Select, &[c, x, y], ty)
    }

    pub fn ireduce(self, ty: Type, x: Value) -> Value {
        self.b.push1(Op::Ireduce, &[x], ty)
    }

    pub fn uextend(self, ty: Type, x: Value) -> Value {
        self.b.push1(Op::Uextend, &[x], ty)
    }

    pub fn sextend(self, ty: Type, x: Value) -> Value {
        self.b.push1(Op::Sextend, &[x], ty)
    }

    fn overflow(self, op: Overflow, x: Value, y: Value) -> (Value, Value) {
        let ty = self.b.ty(x);
        let inst = self.b.push(Op::Overflow(op), &[x, y], &[ty, types::I8]);
        let r = self.b.func.dfg.results(inst);
        (r[0], r[1])
    }

    pub fn sadd_overflow(self, x: Value, y: Value) -> (Value, Value) {
        self.overflow(Overflow::Add, x, y)
    }

    pub fn ssub_overflow(self, x: Value, y: Value) -> (Value, Value) {
        self.overflow(Overflow::Sub, x, y)
    }

    pub fn smul_overflow(self, x: Value, y: Value) -> (Value, Value) {
        self.overflow(Overflow::Mul, x, y)
    }

    pub fn bitcast(self, ty: Type, _flags: MemFlags, x: Value) -> Value {
        self.b.push1(Op::Bitcast, &[x], ty)
    }

    pub fn fcvt_from_sint(self, ty: Type, x: Value) -> Value {
        self.b.push1(Op::FcvtFromSint, &[x], ty)
    }

    /// The `f64` `x`, in range, toward zero to an `i64`.
    pub fn fcvt_to_sint(self, x: Value) -> Value {
        self.b.push1(Op::FcvtToSint, &[x], types::I64)
    }

    pub fn call(self, f: FuncRef, args: &[Value]) -> Inst {
        let sig = self.b.func.dfg.funcs[f.index()].sig;
        let rets: Vec<Type> = self.b.func.dfg.sigs[sig.index()]
            .returns
            .iter()
            .map(|r| r.value_type)
            .collect();
        self.b.calls += 1;
        self.b.push(Op::Call(f), args, &rets)
    }

    pub fn stack_addr(self, ty: Type, slot: StackSlot, off: i32) -> Value {
        self.b.push1(Op::StackAddr(slot, off), &[], ty)
    }

    pub fn stack_store(self, x: Value, slot: StackSlot, off: i32) -> Inst {
        let at = self.b.push1(Op::StackAddr(slot, 0), &[], types::I64);
        let bytes = self.b.ty(x).bytes() as u8;
        self.b.push0(Op::Store { bytes, off }, &[x, at])
    }

    pub fn stack_load(self, ty: Type, slot: StackSlot, off: i32) -> Value {
        let at = self.b.push1(Op::StackAddr(slot, 0), &[], types::I64);
        self.b.push1(
            Op::Load {
                bytes: ty.bytes() as u8,
                ext: Ext::None,
                off,
            },
            &[at],
            ty,
        )
    }

    pub fn call_indirect(self, sig: SigRef, callee: Value, args: &[Value]) -> Inst {
        // (The common shape, at most one result and a few arguments,
        // without the two vectors the general one builds.)
        let returns = &self.b.func.dfg.sigs[sig.index()].returns;
        if returns.len() <= 1 && args.len() < 12 {
            let ty = returns.first().map(|r| r.value_type);
            let mut all = [Value(0); 12];
            all[0] = callee;
            all[1..=args.len()].copy_from_slice(args);
            self.b.calls += 1;
            return self
                .b
                .push_one(Op::CallIndirect(sig), &all[..=args.len()], ty)
                .0;
        }
        let rets: Vec<Type> = self.b.func.dfg.sigs[sig.index()]
            .returns
            .iter()
            .map(|r| r.value_type)
            .collect();
        let mut all = Vec::with_capacity(args.len() + 1);
        all.push(callee);
        all.extend_from_slice(args);
        self.b.calls += 1;
        self.b.push(Op::CallIndirect(sig), &all, &rets)
    }

    pub fn jump(self, block: Block, args: &[BlockArg]) -> Inst {
        let e = self.b.edge(block, args);
        self.b.push0(Op::Jump(e), &[])
    }

    pub fn brif(
        self,
        c: Value,
        then_block: Block,
        then_args: &[BlockArg],
        else_block: Block,
        else_args: &[BlockArg],
    ) -> Inst {
        let t = self.b.edge(then_block, then_args);
        let e = self.b.edge(else_block, else_args);
        self.b.push0(Op::Brif(t, e), &[c])
    }

    pub fn br_table(self, x: Value, jt: JumpTable) -> Inst {
        self.b.push0(Op::BrTable(jt), &[x])
    }

    pub fn return_(self, rets: &[Value]) -> Inst {
        self.b.push(Op::Return, rets, &[])
    }
}
